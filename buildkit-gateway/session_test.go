package gateway

import (
	"archive/tar"
	"bytes"
	"context"
	"io"
	"net"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/moby/buildkit/session"
	"github.com/moby/buildkit/session/filesync"
	"github.com/tonistiigi/fsutil"
)

func TestReverseSessionTransfersContextAndDockerArchive(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	var workers sync.WaitGroup
	defer func() {
		cancel()
		workers.Wait()
	}()

	sourceRoot := t.TempDir()
	const proof = "conjet default driver fixture\n"
	for name, content := range map[string]string{"proof": proof, "excluded": "private fixture"} {
		if err := os.WriteFile(filepath.Join(sourceRoot, name), []byte(content), 0600); err != nil {
			t.Fatal(err)
		}
	}
	source, err := fsutil.NewFS(sourceRoot)
	if err != nil {
		t.Fatal(err)
	}
	start := func(client *session.Session, manager *session.Manager) {
		workers.Go(func() {
			if err := client.Run(ctx, func(ctx context.Context, _ string, meta map[string][]string) (net.Conn, error) {
				local, remote := net.Pipe()
				workers.Go(func() {
					defer remote.Close()
					if err := manager.HandleConn(ctx, remote, meta); err != nil {
						t.Errorf("serve BuildKit reverse session: %v", err)
					}
				})
				return local, nil
			}); err != nil {
				t.Errorf("dial BuildKit reverse session: %v", err)
			}
		})
	}

	clientManager, err := session.NewManager()
	if err != nil {
		t.Fatal(err)
	}
	cli, err := session.NewSession(ctx, "")
	if err != nil {
		t.Fatal(err)
	}
	localOutput := t.TempDir()
	cli.Allow(filesync.NewFSSyncTarget(filesync.WithFSSyncDir(0, localOutput)))
	cli.Allow(filesync.NewFSSyncProvider(filesync.StaticDirSource{"context": source}))
	start(cli, clientManager)
	original, err := clientManager.Get(ctx, cli.ID(), false)
	if err != nil {
		t.Fatal(err)
	}

	workerManager, err := session.NewManager()
	if err != nil {
		t.Fatal(err)
	}
	worker, err := session.NewSession(ctx, "")
	if err != nil {
		t.Fatal(err)
	}
	bridge := &reverseSession{original: original}
	bridge.attach(worker)
	start(worker, workerManager)
	receiver, err := workerManager.Get(ctx, worker.ID(), false)
	if err != nil {
		t.Fatal(err)
	}
	received := t.TempDir()
	if err := filesync.FSSync(ctx, receiver, filesync.FSSendRequestOpt{
		Name: "context", DestDir: received, ExcludePatterns: []string{"excluded"},
	}); err != nil {
		t.Fatalf("transfer actual BuildKit context: %v", err)
	}
	if data, err := os.ReadFile(filepath.Join(received, "proof")); err != nil || string(data) != proof {
		t.Fatalf("context marker changed: %q, %v", data, err)
	}
	if _, err := os.Stat(filepath.Join(received, "excluded")); !os.IsNotExist(err) {
		t.Fatalf("context exclusion was lost: %v", err)
	}

	if err := bridge.beginLocalExport(); err != nil {
		t.Fatal(err)
	}
	if err := filesync.CopyToCaller(ctx, source, 0, receiver, nil); err != nil {
		t.Fatal(err)
	}
	bridge.endLocalExport()
	if data, err := os.ReadFile(filepath.Join(localOutput, "proof")); err != nil || string(data) != proof {
		t.Fatalf("local output marker changed: %q, %v", data, err)
	}

	target := &archive{root: t.TempDir(), remaining: 1 << 20}
	if err := bridge.beginExport(target); err != nil {
		t.Fatal(err)
	}
	defer bridge.endExport(target)
	defer target.remove()
	var expected bytes.Buffer
	writer := tar.NewWriter(&expected)
	if err := writer.WriteHeader(&tar.Header{Name: "fixture", Mode: 0600, Size: int64(len(proof))}); err != nil {
		t.Fatal(err)
	}
	if _, err := io.WriteString(writer, proof); err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	out, err := filesync.CopyFileWriter(ctx, nil, 0, receiver)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := out.Write(expected.Bytes()); err != nil {
		t.Fatal(err)
	}
	if err := out.Close(); err != nil {
		t.Fatalf("transfer actual BuildKit exporter bytes: %v", err)
	}
	err = target.importVerified(ctx, "fixture:latest", func(_ context.Context, archive io.Reader, tags string) error {
		data, err := io.ReadAll(archive)
		if !bytes.Equal(data, expected.Bytes()) || tags != "fixture:latest" {
			t.Fatal("reverse exporter output changed")
		}
		return err
	})
	if err != nil {
		t.Fatal(err)
	}
}
