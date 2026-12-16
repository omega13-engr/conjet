package gateway

import (
	"archive/tar"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/distribution/reference"
	"google.golang.org/grpc"
	"google.golang.org/grpc/backoff"
	"google.golang.org/grpc/credentials/insecure"
)

const maxImageArchive = 4 << 30

type EndpointOptions struct {
	Docker, DockerConfig, NativeSocket, Worker, ArchiveRoot string
}

func (o EndpointOptions) validate() error {
	if !validateWorkerName(o.Worker) {
		return errors.New("expected a profile-owned pinned BuildKit worker name")
	}
	for _, path := range []string{o.Docker, o.DockerConfig, o.NativeSocket, o.ArchiveRoot} {
		if !filepath.IsAbs(path) || filepath.Clean(path) != path {
			return errors.New("default BuildKit paths must be absolute and canonical")
		}
	}
	info, err := os.Lstat(o.NativeSocket)
	if err != nil || info.Mode()&os.ModeSocket == 0 {
		return errors.New("expected the profile's private native Docker socket")
	}
	info, err = os.Lstat(o.ArchiveRoot)
	if err != nil || !info.IsDir() || info.Mode().Perm()&0077 != 0 {
		return errors.New("expected a private temporary export directory")
	}
	info, err = os.Stat(o.Docker)
	if err != nil || !info.Mode().IsRegular() || info.Mode().Perm()&0111 == 0 {
		return errors.New("expected a verified local Docker CLI")
	}
	return nil
}

// A newly launched local worker may close the first dial-stdio preface.
// Reconnect promptly on this private transport and back off on repeated
// failures. Discovery retains its deadline and Solve is never replayed.
func workerConnectParams() grpc.ConnectParams {
	retry := backoff.DefaultConfig
	retry.BaseDelay = 100 * time.Millisecond
	retry.Multiplier = 2
	return grpc.ConnectParams{Backoff: retry, MinConnectTimeout: 20 * time.Second}
}

func RunEndpoint(ctx context.Context, listener net.Listener, opts EndpointOptions) error {
	if listener.Addr().Network() != "unix" {
		return errors.New("the default BuildKit endpoint requires a private Unix listener")
	}
	if err := opts.validate(); err != nil {
		return err
	}
	profile, cancel := context.WithCancel(ctx)
	defer cancel()
	w := workerConfig{docker: opts.Docker, config: opts.DockerConfig, socket: opts.NativeSocket, name: opts.Worker}
	peer, err := grpc.NewClient("passthrough:///owned-buildkit-worker",
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithContextDialer(func(context.Context, string) (net.Conn, error) { return w.dial(profile) }),
		grpc.WithIdleTimeout(10*time.Second),
		grpc.WithConnectParams(workerConnectParams()),
		grpc.WithDefaultCallOptions(grpc.MaxCallRecvMsgSize(grpcLimit), grpc.MaxCallSendMsgSize(grpcLimit)))
	if err != nil {
		return err
	}
	defer peer.Close()
	transport := &http.Transport{DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
		return (&net.Dialer{}).DialContext(ctx, "unix", opts.NativeSocket)
	}}
	defer transport.CloseIdleConnections()
	native := &http.Client{Transport: transport, Timeout: 120 * time.Second}
	bridge := &controlBridge{peer: peer, archiveRoot: opts.ArchiveRoot,
		archiveLimit: maxImageArchive, importArchive: importNative(native)}
	handler, err := bridge.handler()
	if err != nil {
		return err
	}

	server := &http.Server{
		BaseContext:       func(net.Listener) context.Context { return profile },
		ReadHeaderTimeout: 5 * time.Second,
		MaxHeaderBytes:    16 << 10,
		Handler:           handler,
	}
	stop := context.AfterFunc(profile, func() { _ = server.Close() })
	defer stop()
	err = server.Serve(listener)
	if errors.Is(err, http.ErrServerClosed) {
		return nil
	}
	return err
}

func importNative(native *http.Client) func(context.Context, io.Reader, string) error {
	return func(ctx context.Context, source io.Reader, expected string) error {
		file, ok := source.(*os.File)
		if !ok {
			return errors.New("default BuildKit archive is not a regular temporary file")
		}
		if err := verifyExportTags(file, expected); err != nil {
			return err
		}
		stat, err := file.Stat()
		if err != nil {
			return err
		}
		request, err := http.NewRequestWithContext(ctx, "POST", "http://conjet-native/v1.44/images/load?quiet=1", file)
		if err != nil {
			return err
		}
		request.ContentLength = stat.Size()
		request.Header.Set("Content-Type", "application/x-tar")
		response, err := native.Do(request)
		if err != nil {
			return err
		}
		defer response.Body.Close()
		if response.StatusCode != http.StatusOK {
			diagnostic, _ := io.ReadAll(io.LimitReader(response.Body, 1024))
			return fmt.Errorf("native archive import returned %s: %s", response.Status, diagnostic)
		}
		const resultLimit = 16 << 10
		result, err := io.ReadAll(io.LimitReader(response.Body, resultLimit+1))
		if err != nil {
			return err
		}
		if len(result) == 0 || len(result) > resultLimit {
			return errors.New("invalid native archive import response size")
		}
		for item := range strings.SplitSeq(strings.TrimSpace(string(result)), "\n") {
			var record struct {
				Error       string          `json:"error"`
				ErrorDetail json.RawMessage `json:"errorDetail"`
			}
			if err := json.Unmarshal([]byte(item), &record); err != nil {
				return fmt.Errorf("decode native archive importer response: %w", err)
			}
			if record.Error != "" || len(record.ErrorDetail) != 0 && string(record.ErrorDetail) != "null" {
				return errors.New("native archive importer rejected the Docker image")
			}
		}
		return nil
	}
}

func verifyExportTags(file *os.File, expected string) error {
	archive := tar.NewReader(file)
	var found bool
	for members := 0; members < 4096; members++ {
		member, err := archive.Next()
		if errors.Is(err, io.EOF) {
			if !found {
				return errors.New("missing Docker archive manifest")
			}
			_, err = file.Seek(0, io.SeekStart)
			return err
		}
		if err != nil {
			return err
		}
		if strings.TrimPrefix(member.Name, "./") != "manifest.json" {
			continue
		}
		if found || (member.Typeflag != tar.TypeReg && member.Typeflag != tar.TypeRegA) ||
			member.Size < 1 || member.Size > 1<<20 {
			return errors.New("invalid Docker archive manifest")
		}
		found = true
		var records []struct{ RepoTags []string }
		metadata, err := io.ReadAll(archive)
		if err != nil {
			return err
		}
		if err := json.Unmarshal(metadata, &records); err != nil || len(records) != 1 {
			return errors.New("default BuildKit archive must contain one image")
		}
		actual := make([]string, 0, len(records[0].RepoTags))
		for _, tag := range records[0].RepoTags {
			parsed, err := reference.ParseNormalizedNamed(tag)
			if err != nil {
				return errors.New("invalid image tag in Docker archive")
			}
			actual = append(actual, reference.TagNameOnly(parsed).String())
		}
		tags := strings.Split(expected, ",")
		slices.Sort(tags)
		slices.Sort(actual)
		if !slices.Equal(tags, actual) {
			return errors.New("Docker archive tags differ from the requested default build tags")
		}
	}
	return errors.New("too many Docker archive members")
}
