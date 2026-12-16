package gateway

import (
	"bufio"
	"context"
	"crypto/sha256"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	control "github.com/moby/buildkit/api/services/control"
	types "github.com/moby/buildkit/api/types"
	frontend "github.com/moby/buildkit/frontend/gateway/pb"
	"github.com/moby/buildkit/session"
	"github.com/moby/buildkit/session/filesync"
	"github.com/moby/buildkit/session/grpchijack"
	"github.com/moby/buildkit/solver/pb"
	"github.com/tonistiigi/fsutil"
	fstypes "github.com/tonistiigi/fsutil/types"
	"golang.org/x/net/http2"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
	"google.golang.org/grpc/test/bufconn"
)

type testFrontend struct {
	frontend.UnimplementedLLBBridgeServer
}

func (testFrontend) Ping(context.Context, *frontend.PingRequest) (*frontend.PongResponse, error) {
	return &frontend.PongResponse{FrontendAPICaps: frontend.Caps.All(), LLBCaps: pb.Caps.All()}, nil
}

func (testFrontend) Solve(context.Context, *frontend.SolveRequest) (*frontend.SolveResponse, error) {
	return &frontend.SolveResponse{Result: &frontend.Result{}}, nil
}
func (testFrontend) Return(context.Context, *frontend.ReturnRequest) (*frontend.ReturnResponse, error) {
	return &frontend.ReturnResponse{}, nil
}

const fixtureArchive = "bounded exporter bytes from a test upstream"
const fixtureProof = "owned file in the BuildKit context"

type testWorker struct {
	control.UnimplementedControlServer
	manager *session.Manager
	root    string
}

func (w *testWorker) Info(context.Context, *control.InfoRequest) (*control.InfoResponse, error) {
	return &control.InfoResponse{
		BuildkitVersion: &types.BuildkitVersion{Version: "v0.35.1"},
	}, nil
}

func (w *testWorker) ListWorkers(context.Context, *control.ListWorkersRequest) (*control.ListWorkersResponse, error) {
	return &control.ListWorkersResponse{Record: []*types.WorkerRecord{{
		ID: "owned-protocol-fixture",
		Labels: map[string]string{"org.mobyproject.buildkit.worker.snapshotter": "overlayfs",
			"org.mobyproject.buildkit.worker.executor": "oci"},
		Platforms:       []*pb.Platform{{OS: "linux", Architecture: "arm64"}},
		BuildkitVersion: &types.BuildkitVersion{Version: "v0.35.1"},
	}}}, nil
}

func (w *testWorker) Status(_ *control.StatusRequest, stream control.Control_StatusServer) error {
	return stream.Send(&control.StatusResponse{})
}

func (w *testWorker) Session(stream control.Control_SessionServer) error {
	conn, _, headers := grpchijack.Hijack(stream)
	return w.manager.HandleConn(stream.Context(), conn, headers)
}

func (w *testWorker) Solve(ctx context.Context, request *control.SolveRequest) (*control.SolveResponse, error) {
	result := &control.SolveResponse{ExporterResponse: map[string]string{"fixture": "complete"}}
	if len(request.GetExporters()) == 0 {
		if request.GetExporterDeprecated() != "" {
			return nil, status.Errorf(codes.InvalidArgument, "unexpected unhandled legacy exporter %q", request.GetExporterDeprecated())
		}
		return &control.SolveResponse{}, nil
	}
	export := request.GetExporters()[0]
	if export.GetType() != "docker" || export.GetAttrs()["tar"] != "true" {
		return nil, status.Error(codes.InvalidArgument, "worker received the wrong exporter")
	}
	session, err := w.manager.Get(ctx, request.GetSession(), false)
	if err != nil {
		return nil, err
	}
	err = filesync.FSSync(ctx, session, filesync.FSSendRequestOpt{Name: "context", DestDir: w.root,
		Filter: func(_ string, stat *fstypes.Stat) bool {
			stat.Uid, stat.Gid = uint32(os.Geteuid()), uint32(os.Getegid())
			return true
		},
	})
	if err != nil {
		return nil, err
	}
	contents, err := os.ReadFile(filepath.Join(w.root, "proof"))
	if err != nil || string(contents) != fixtureProof {
		return nil, status.Errorf(codes.Internal, "context proof missing: %v", err)
	}
	output, err := filesync.CopyFileWriter(ctx, nil, 0, session)
	if err != nil {
		return nil, err
	}
	if _, err := io.WriteString(output, fixtureArchive); err != nil {
		output.Close()
		return nil, err
	}
	if err := output.Close(); err != nil {
		return nil, err
	}
	return result, nil
}

func TestSharedSourcesBoundedIndependentlyOfExporter(t *testing.T) {
	var bridge controlBridge
	for i := range maxConcurrentTargets {
		id := fmt.Sprintf("shared-source-%02d", i)
		slot, err := bridge.reserveSession(id, true)
		if err != nil {
			t.Fatal(err)
		}
		defer bridge.releaseSession(id, slot)
	}
	if _, err := bridge.reserveSession("overflow-source", true); status.Code(err) != codes.ResourceExhausted {
		t.Fatalf("source limit not enforced: %v", err)
	}
	slot, err := bridge.reserveSession("export-session", false)
	if err != nil {
		t.Fatal(err)
	}
	bridge.releaseSession("export-session", slot)
}

func TestHTTPUpgradeDefaultExportImportsBeforeAcknowledgment(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	manager, err := session.NewManager()
	if err != nil {
		t.Fatal(err)
	}
	workerListener := bufconn.Listen(1 << 20)
	upstream := grpc.NewServer()
	control.RegisterControlServer(upstream, &testWorker{manager: manager, root: t.TempDir()})
	var workers sync.WaitGroup
	workers.Go(func() { _ = upstream.Serve(workerListener) })
	defer func() {
		upstream.Stop()
		workerListener.Close()
		workers.Wait()
	}()
	worker, err := grpc.NewClient("passthrough:///fixture-worker",
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return workerListener.DialContext(ctx)
		}))
	if err != nil {
		t.Fatal(err)
	}
	defer worker.Close()

	imported := make(chan string, 1)
	root := t.TempDir()
	bridge := &controlBridge{peer: worker, archiveRoot: root, archiveLimit: 1 << 20,
		importArchive: func(_ context.Context, input io.Reader, tags string) error {
			data, err := io.ReadAll(input)
			if err != nil || string(data) != fixtureArchive {
				return fmt.Errorf("archive bytes differ: %v", err)
			}
			imported <- tags
			return nil
		},
	}
	handler, err := bridge.handler()
	if err != nil {
		t.Fatal(err)
	}
	server := httptest.NewUnstartedServer(handler)
	server.Config.BaseContext = func(net.Listener) context.Context { return ctx }
	server.Start()
	defer func() {
		cancel()
		server.Close()
	}()
	dial := func(ctx context.Context, route string, meta map[string][]string) (net.Conn, error) {
		connection, err := (&net.Dialer{}).DialContext(ctx, "tcp", server.Listener.Addr().String())
		if err != nil {
			return nil, err
		}
		request := &http.Request{
			Method: http.MethodPost,
			URL:    &url.URL{Path: route},
			Header: http.Header(meta).Clone(),
			Host:   "localhost",
		}
		if request.Header == nil {
			request.Header = make(http.Header)
		}
		request.Header.Set("Connection", "Upgrade")
		request.Header.Set("Upgrade", "h2c")
		if err := request.Write(connection); err != nil {
			connection.Close()
			return nil, err
		}
		buffer := bufio.NewReader(connection)
		response, err := http.ReadResponse(buffer, request)
		if err != nil {
			connection.Close()
			return nil, err
		}
		if response.StatusCode != http.StatusSwitchingProtocols {
			connection.Close()
			return nil, fmt.Errorf("HTTP upgrade rejected: %s", response.Status)
		}
		return &bufferedConn{Conn: connection, reader: buffer}, nil
	}
	front, err := grpc.NewClient("passthrough:///default-driver",
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return dial(ctx, "/grpc", nil)
		}))
	if err != nil {
		t.Fatal(err)
	}
	defer front.Close()
	controlClient := control.NewControlClient(front)
	info, err := controlClient.Info(ctx, &control.InfoRequest{})
	if err != nil || info.GetBuildkitVersion().GetVersion() != "v0.35.1" {
		t.Fatalf("upgraded Info RPC failed: %v, %v", info, err)
	}

	record, err := controlClient.ListWorkers(ctx, &control.ListWorkersRequest{})
	if err != nil || len(record.GetRecord()) != 1 {
		t.Fatalf("actual worker record missing: %v, %v", record, err)
	}
	labels := record.Record[0].GetLabels()
	if labels["org.mobyproject.buildkit.worker.snapshotter"] != "" ||
		labels["org.mobyproject.buildkit.worker.executor"] != "oci" {
		t.Fatalf("wrong native worker capabilities: %v", labels)
	}
	source := t.TempDir()
	if err := os.WriteFile(filepath.Join(source, "proof"), []byte(fixtureProof), 0600); err != nil {
		t.Fatal(err)
	}
	fs, err := fsutil.NewFS(source)
	if err != nil {
		t.Fatal(err)
	}
	build, err := session.NewSession(ctx, "")
	if err != nil {
		t.Fatal(err)
	}
	build.Allow(filesync.NewFSSyncProvider(filesync.StaticDirSource{"context": fs}))
	started := make(chan struct{})
	finished := make(chan error, 1)
	go func() {
		finished <- build.Run(ctx, func(ctx context.Context, _ string, meta map[string][]string) (net.Conn, error) {
			connection, err := dial(ctx, "/session", meta)
			close(started)
			return connection, err
		})
	}()
	defer func() {
		cancel()
		build.Close()
		if err := <-finished; err != nil {
			t.Errorf("BuildKit client session: %v", err)
		}
	}()
	<-started
	// Compose keeps its exporter on /session but can reference a separate
	// Control.Session for the Dockerfile and other shared local inputs.
	t.Run("shared Dockerfile source", func(t *testing.T) {
		shared, err := session.NewSession(ctx, "compose-shared")
		if err != nil {
			t.Fatal(err)
		}
		shared.Allow(filesync.NewFSSyncProvider(filesync.StaticDirSource{"dockerfile": fs}))
		shared.Allow(filesync.NewFSSyncTarget(filesync.WithFSSyncDir(0, t.TempDir())))
		wait, stop := context.WithTimeout(ctx, 2*time.Second)
		done := make(chan error, 1)
		go func() { done <- shared.Run(wait, grpchijack.Dialer(controlClient)) }()
		defer func() {
			stop()
			if err := <-done; err != nil {
				t.Errorf("shared session: %v", err)
			}
		}()
		caller, err := manager.Get(wait, shared.ID(), false)
		if err != nil {
			t.Fatal("worker did not receive the shared local source", err)
		}
		if caller.SharedKey() != "compose-shared" || caller.Supports(filesync.FileSend_DiffCopy_FullMethodName) {
			t.Fatal("shared source lost its key or exposed an exporter")
		}
		if _, err := bridge.waitForSession(wait, shared.ID()); status.Code(err) != codes.FailedPrecondition {
			t.Fatalf("shared source was eligible to export: %v", err)
		}
		for _, reject := range []struct {
			name, id, method string
			want             codes.Code
		}{
			{"duplicate HTTP session", build.ID(), filesync.FileSync_DiffCopy_FullMethodName, codes.AlreadyExists},
			{"duplicate source", shared.ID(), filesync.FileSync_DiffCopy_FullMethodName, codes.AlreadyExists},
			{"invalid ID", "bad", filesync.FileSync_DiffCopy_FullMethodName, codes.InvalidArgument},
			{"export only", "another-source", filesync.FileSend_DiffCopy_FullMethodName, codes.Unimplemented},
			{"combined methods", "another-source", filesync.FileSync_DiffCopy_FullMethodName + ",other", codes.Unimplemented},
		} {
			out := metadata.Pairs(sessionUUID, reject.id, sessionMethod, reject.method)
			stream, err := controlClient.Session(metadata.NewOutgoingContext(wait, out))
			if err != nil {
				t.Fatal(err)
			}
			if _, err := stream.Recv(); status.Code(err) != reject.want {
				t.Errorf("%s: got %v, want %v", reject.name, err, reject.want)
			}
		}
		if conn, err := dial(wait, "/session", http.Header{sessionUUID: {shared.ID()}}); err == nil {
			conn.Close()
			t.Fatal("HTTP session took over an active shared source")
		}
		dir := t.TempDir()
		if err := filesync.FSSync(wait, caller, filesync.FSSendRequestOpt{
			Name: "dockerfile", DestDir: dir, FollowPaths: []string{"proof"},
		}); err != nil {
			t.Fatal(err)
		}
		data, err := os.ReadFile(filepath.Join(dir, "proof"))
		if err != nil || string(data) != fixtureProof {
			t.Fatalf("shared source content differs: %q, %v", data, err)
		}
		// Close the send side while the parent stream is still live. A
		// gateway waiting on its health timer would stall Compose on exit.
		if err := shared.Close(); err != nil || wait.Err() != nil {
			t.Fatalf("shared close did not complete before cancellation: %v, %v", err, wait.Err())
		}
		// Client Close can finish before the server's deferred releaseSession.
		// Both the ID and its source capacity must be free by the same deadline.
		for {
			bridge.mu.Lock()
			_, active := bridge.sessions[shared.ID()]
			count := bridge.sourceCount
			bridge.mu.Unlock()
			if !active && count == 0 && wait.Err() == nil {
				return
			}
			select {
			case <-wait.Done():
				t.Fatalf("shared session cleanup missed deadline: registered=%t, source count=%d", active, count)
			case <-time.After(time.Millisecond):
			}
		}
	})
	response, err := controlClient.Solve(ctx, &control.SolveRequest{
		Session: build.ID(), Ref: "started-with-real-session",
		Exporters: []*control.Exporter{{Type: "moby", Attrs: map[string]string{"name": "fixture:latest"}}},
	})
	if err != nil || response.GetExporterResponse()["fixture"] != "complete" {
		t.Fatalf("default Solve failed: %v, %v", response, err)
	}
	select {
	case tags := <-imported:
		if tags != "docker.io/library/fixture:latest" {
			t.Fatalf("wrong image tags received: %q", tags)
		}
	default:
		t.Fatal("Solve reported success before the image import")
	}
	archives, err := os.ReadDir(root)
	if err != nil || len(archives) != 0 {
		t.Fatalf("session archive remains: %v, %v", archives, err)
	}
	_, err = controlClient.Solve(ctx, &control.SolveRequest{
		Session: strings.Repeat("a", 25), ExporterDeprecated: "moby",
		ExporterAttrsDeprecated: map[string]string{"name": "fixture:latest"},
	})
	if status.Code(err) != codes.FailedPrecondition {
		t.Fatalf("default load accepted a missing session: %v", err)
	}
	t.Run("worker ends before shared source", func(t *testing.T) {
		wait, stop := context.WithTimeout(ctx, 2*time.Second)
		defer stop()
		const id = "shared-worker-close"
		out := metadata.Pairs(sessionUUID, id, sessionMethod, filesync.FileSync_DiffCopy_FullMethodName)
		stream, err := controlClient.Session(metadata.NewOutgoingContext(wait, out))
		if err != nil {
			t.Fatal(err)
		}
		if _, err := manager.Get(wait, id, false); err != nil {
			t.Fatal(err)
		}
		// Leave the client send direction open to verify handler teardown
		// never depends on draining an incoming stream to EOF.
		if err := worker.Close(); err != nil {
			t.Fatal(err)
		}
		for {
			if _, err := stream.Recv(); err != nil {
				break
			}
		}
		if wait.Err() != nil {
			t.Fatal("shared source stalled after worker shutdown")
		}
	})

}

// This checks the installed client handshake. The deliberate test backend can
// only serve Info and ListWorkers, so this is never a compatibility fixture.
func TestPinnedBuildxInspectsDefaultDriverOverUnixUpgrade(t *testing.T) {
	docker := os.Getenv("CONJET_DC063_DOCKER")
	buildx := os.Getenv("CONJET_DC063_BUILDX")
	if docker == "" || buildx == "" {
		t.Skip("set the pinned Docker CLI and Buildx binary paths")
	}
	for path, expected := range map[string]string{
		docker: "cb59cf76741a247388e6a84f8defa5054c12dcd5e05d84a3ed8638dac2f34077",
		buildx: "32208f721e053f3cf56741e16c585019f9281e4a1cda9bbbeaee35a32fb0d28f",
	} {
		file, err := os.Open(path)
		if err != nil {
			t.Fatal(err)
		}
		hash := sha256.New()
		_, err = io.Copy(hash, file)
		file.Close()
		if err != nil || fmt.Sprintf("%x", hash.Sum(nil)) != expected {
			t.Fatalf("pinned executable changed: %s, %v", path, err)
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	workerListener := bufconn.Listen(1 << 20)
	upstream := grpc.NewServer()
	manager, err := session.NewManager()
	if err != nil {
		t.Fatal(err)
	}
	control.RegisterControlServer(upstream, &testWorker{manager: manager, root: t.TempDir()})
	frontend.RegisterLLBBridgeServer(upstream, testFrontend{})
	var workers sync.WaitGroup
	workers.Go(func() { _ = upstream.Serve(workerListener) })
	defer func() {
		upstream.Stop()
		workerListener.Close()
		workers.Wait()
	}()
	worker, err := grpc.NewClient("passthrough:///buildx-inspect-fixture",
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return workerListener.DialContext(ctx)
		}))
	if err != nil {
		t.Fatal(err)
	}
	defer worker.Close()
	actualImport := make(chan string, 1)
	bridge := &controlBridge{peer: worker, archiveRoot: t.TempDir(), archiveLimit: 1 << 20,
		importArchive: func(_ context.Context, input io.Reader, tags string) error {
			data, err := io.ReadAll(input)
			if err != nil || string(data) != fixtureArchive {
				return fmt.Errorf("pinned Buildx archive bytes differ: %v", err)
			}
			actualImport <- tags
			return nil
		},
	}
	handler, err := bridge.handler()
	if err != nil {
		t.Fatal(err)
	}
	// Keep the socket name short enough for Darwin's sockaddr_un path.
	scratch, err := os.MkdirTemp(os.Getenv("CONJET_DC063_SOCKET_ROOT"), "bx")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(scratch)
	listener, err := net.Listen("unix", filepath.Join(scratch, "s"))
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	server := &http.Server{
		BaseContext:       func(net.Listener) context.Context { return ctx },
		ReadHeaderTimeout: time.Second,
		Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			switch {
			case r.URL.Path == "/_ping":
				w.Header().Set("API-Version", "1.44")
				w.Header().Set("OSType", "linux")
				w.Header().Set("Docker-Experimental", "false")
				if r.Method == "GET" {
					fmt.Fprint(w, "OK")
				}
			case strings.HasSuffix(r.URL.Path, "/version"):
				w.Header().Set("Content-Type", "application/json")
				fmt.Fprint(w, `{"Version":"29.10.1","ApiVersion":"1.44","MinAPIVersion":"1.44","Os":"linux","Arch":"arm64"}`)
			default:
				handler.ServeHTTP(w, r)
			}
		}),
	}
	serverDone := make(chan struct{})
	go func() {
		defer close(serverDone)
		_ = server.Serve(listener)
	}()
	defer func() {
		cancel()
		server.Close()
		<-serverDone
	}()
	config := filepath.Join(t.TempDir(), "config")
	dir := filepath.Join(config, "cli-plugins")
	if err := os.MkdirAll(dir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(buildx, filepath.Join(dir, "docker-buildx")); err != nil {
		t.Fatal(err)
	}
	command := exec.CommandContext(ctx, docker, "--host", "unix://"+listener.Addr().String(), "buildx", "inspect", "--bootstrap")
	command.Env = []string{"HOME=" + filepath.Dir(config), "PATH=/usr/bin:/bin", "DOCKER_CONFIG=" + config}
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("Buildx default-driver inspect failed: %v\n%s", err, output)
	}
	for _, expected := range []string{"Driver:", "docker", "Status:", "running", "v0.35.1", "linux/arm64"} {
		if !strings.Contains(string(output), expected) {
			t.Fatalf("Buildx omitted capability %q:\n%s", expected, output)
		}
	}
	t.Logf("pinned client response:\n%s", output)
	root := t.TempDir()
	for file, contents := range map[string]string{"Dockerfile": "FROM scratch\nCOPY proof /proof\n", "proof": fixtureProof} {
		if err := os.WriteFile(filepath.Join(root, file), []byte(contents), 0600); err != nil {
			t.Fatal(err)
		}
	}
	build := exec.CommandContext(ctx, docker, "--host", "unix://"+listener.Addr().String(),
		"buildx", "build", "--platform", "linux/arm64", "--network", "none",
		"--progress", "plain", "--tag", "conjet-fixture:verified", root)
	build.Dir = root
	build.Env = command.Env
	output, err = build.CombinedOutput()
	if err != nil {
		t.Fatalf("pinned Buildx build protocol failed: %v\n%s", err, output)
	}
	select {
	case tags := <-actualImport:
		if tags != "docker.io/library/conjet-fixture:verified" {
			t.Fatalf("image tag changed: %s", tags)
		}
	default:
		t.Fatal("pinned Buildx returned without contacting the import boundary")
	}
}

// Long-lived control transports must remain independent, while admission stays
// bounded. No worker or registry is needed to exercise transport ownership.
func TestTargetTransportCapacityAndIndependentClose(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	handler, err := (&controlBridge{}).handler()
	if err != nil {
		t.Fatal(err)
	}
	server := httptest.NewUnstartedServer(handler)
	server.Config.BaseContext = func(net.Listener) context.Context { return ctx }
	server.Start()
	var opened []net.Conn
	defer func() {
		for _, conn := range opened {
			conn.Close()
		}
		cancel()
		server.Close()
	}()
	dial := func() (net.Conn, int) {
		conn, err := (&net.Dialer{}).DialContext(ctx, "tcp", server.Listener.Addr().String())
		if err != nil {
			t.Fatal(err)
		}
		opened = append(opened, conn)
		if err := conn.SetDeadline(time.Now().Add(time.Second)); err != nil {
			t.Fatal(err)
		}
		request, _ := http.NewRequest(http.MethodPost, "http://localhost/grpc", nil)
		request.Header.Set("Connection", "Upgrade")
		request.Header.Set("Upgrade", "h2c")
		if err := request.Write(conn); err != nil {
			t.Fatal(err)
		}
		reader := bufio.NewReader(conn)
		response, err := http.ReadResponse(reader, request)
		if err != nil {
			t.Fatal(err)
		}
		return &bufferedConn{Conn: conn, reader: reader}, response.StatusCode
	}
	var peers []net.Conn
	for range 2 * 17 {
		conn, code := dial()
		if code != http.StatusSwitchingProtocols {
			t.Fatalf("17 target/session pairs rejected: %d", code)
		}
		peers = append(peers, conn)
	}
	rejected, code := dial()
	rejected.Close()
	if code != http.StatusServiceUnavailable {
		t.Fatalf("unbounded admission: %d", code)
	}
	peers[0].Close()
	for {
		conn, code := dial()
		if code == http.StatusSwitchingProtocols {
			peers[0] = conn
			break
		}
		conn.Close()
		if ctx.Err() != nil {
			t.Fatal("closed transport did not release its own slot")
		}
		time.Sleep(time.Millisecond)
	}
	for _, conn := range peers {
		if err := conn.SetDeadline(time.Now().Add(time.Second)); err != nil {
			t.Fatal(err)
		}
		if _, err := io.WriteString(conn, http2.ClientPreface); err != nil {
			t.Fatal(err)
		}
		framer := http2.NewFramer(conn, conn)
		if err := framer.WriteSettings(); err != nil {
			t.Fatal(err)
		}
		if _, err := framer.ReadFrame(); err != nil {
			t.Fatalf("another target closed this transport: %v", err)
		}
	}
}
