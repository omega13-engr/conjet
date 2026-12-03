package gateway

import (
	"context"
	"net"
	"sync/atomic"
	"testing"
	"time"

	control "github.com/moby/buildkit/api/services/control"
	"google.golang.org/grpc"
	"google.golang.org/grpc/backoff"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/status"
	"google.golang.org/grpc/test/bufconn"
)

func discoveryClient(t *testing.T, alwaysEOF bool) (control.ControlClient, *atomic.Int32) {
	t.Helper()
	listener := bufconn.Listen(1 << 20)
	upstream := grpc.NewServer()
	control.RegisterControlServer(upstream, &testWorker{})
	done := make(chan struct{})
	go func() { defer close(done); _ = upstream.Serve(listener) }()
	t.Cleanup(func() { upstream.Stop(); listener.Close(); <-done })
	attempts := new(atomic.Int32)
	peer, err := grpc.NewClient("passthrough:///worker", grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithConnectParams(grpc.ConnectParams{Backoff: backoff.Config{BaseDelay: time.Millisecond, Multiplier: 1.2, MaxDelay: 10 * time.Millisecond}, MinConnectTimeout: 20 * time.Millisecond}),
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			if attempts.Add(1) == 1 || alwaysEOF {
				client, server := net.Pipe()
				server.Close()
				return client, nil
			}
			return listener.DialContext(ctx)
		}))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { peer.Close() })
	bridge := &controlBridge{peer: peer}
	front := bufconn.Listen(1 << 20)
	server := bridge.server()
	stopped := make(chan struct{})
	go func() { defer close(stopped); _ = server.Serve(front) }()
	t.Cleanup(func() { server.Stop(); front.Close(); <-stopped })
	client, err := grpc.NewClient("passthrough:///bridge", grpc.WithTransportCredentials(insecure.NewCredentials()), grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) { return front.DialContext(ctx) }))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { client.Close() })
	return control.NewControlClient(client), attempts
}

func TestListWorkersRecoversFromStartupPrefaceEOF(t *testing.T) {
	client, attempts := discoveryClient(t, false)
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	result, err := client.ListWorkers(ctx, &control.ListWorkersRequest{})
	if err != nil || len(result.GetRecord()) != 1 {
		t.Fatalf("discovery failed after transient worker preface EOF: %v", err)
	}
	if attempts.Load() < 2 {
		t.Fatal("fixture did not reconnect after EOF")
	}
}

func TestInfoRecoversFromStartupPrefaceEOF(t *testing.T) {
	client, attempts := discoveryClient(t, false)
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	_, err := client.Info(ctx, &control.InfoRequest{})
	if err != nil {
		t.Fatalf("Info failed after transient worker preface EOF: %v", err)
	}
	if attempts.Load() < 2 {
		t.Fatal("fixture did not reconnect after EOF")
	}
}

func TestDiscoveryUnreadyWorkerRespectsCallerDeadline(t *testing.T) {
	client, _ := discoveryClient(t, true)
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	_, err := client.ListWorkers(ctx, &control.ListWorkersRequest{})
	if status.Code(err) != codes.DeadlineExceeded {
		t.Fatalf("expected bounded readiness wait, got %v", err)
	}
}
