package gateway

import (
	"context"
	"fmt"
	control "github.com/moby/buildkit/api/services/control"
	"google.golang.org/grpc"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/test/bufconn"
	"io"
	"net"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestSolveCanWaitForAConcurrentOwnedSession(t *testing.T) {
	var bridge controlBridge
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	id := strings.Repeat("r", 25)
	type result struct {
		session *reverseSession
		err     error
	}
	resultCh := make(chan result, 1)
	go func() {
		session, err := bridge.waitForSession(ctx, id)
		resultCh <- result{session, err}
	}()
	for {
		bridge.mu.Lock()
		waiting := bridge.changed != nil
		bridge.mu.Unlock()
		if waiting {
			break
		}
		select {
		case <-ctx.Done():
			t.Fatal("Solve did not start waiting for its session")
		case <-time.After(time.Millisecond):
		}
	}
	expected := &reverseSession{}
	slot := &sessionSlot{ready: make(chan struct{})}
	bridge.mu.Lock()
	bridge.sessions = map[string]*sessionSlot{id: slot}
	close(bridge.changed)
	bridge.changed = nil
	bridge.mu.Unlock()
	slot.session = expected
	close(slot.ready)
	if result := <-resultCh; result.err != nil || result.session != expected {
		t.Fatalf("Solve did not acquire its session: %v", result.err)
	}
}

type pendingStatusWorker struct {
	control.UnimplementedControlServer
	entered chan struct{}
	solved  chan struct{}
	once    sync.Once
}

func (w *pendingStatusWorker) Status(_ *control.StatusRequest, stream control.Control_StatusServer) error {
	w.entered <- struct{}{}
	select {
	case <-w.solved:
		return nil
	case <-stream.Context().Done():
		return stream.Context().Err()
	}
}
func (w *pendingStatusWorker) Solve(context.Context, *control.SolveRequest) (*control.SolveResponse, error) {
	w.once.Do(func() { close(w.solved) })
	return &control.SolveResponse{}, nil
}
func TestSeventeenStatusStreamsLeaveCapacityForSolve(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	listener := bufconn.Listen(1 << 20)
	upstream := grpc.NewServer()
	pending := &pendingStatusWorker{entered: make(chan struct{}, 17), solved: make(chan struct{})}
	control.RegisterControlServer(upstream, pending)
	done := make(chan struct{})
	go func() { defer close(done); _ = upstream.Serve(listener) }()
	defer func() { upstream.Stop(); listener.Close(); <-done }()
	dial := func(listener *bufconn.Listener) *grpc.ClientConn {
		client, err := grpc.NewClient("passthrough:///status-capacity", grpc.WithTransportCredentials(insecure.NewCredentials()),
			grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) { return listener.DialContext(ctx) }))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { client.Close() })
		return client
	}
	bridge := &controlBridge{peer: dial(listener)}
	front := bufconn.Listen(1 << 20)
	server := bridge.server()
	stopped := make(chan struct{})
	go func() { defer close(stopped); _ = server.Serve(front) }()
	defer func() { server.Stop(); front.Close(); <-stopped }()
	client := control.NewControlClient(dial(front))
	var statuses []control.Control_StatusClient
	for i := 0; i < 17; i++ {
		stream, err := client.Status(ctx, &control.StatusRequest{Ref: fmt.Sprint(i)})
		if err != nil {
			t.Fatal(err)
		}
		statuses = append(statuses, stream)
	}
	for range statuses {
		select {
		case <-pending.entered:
		case <-ctx.Done():
			t.Fatal("status transports exhausted capacity before Solve could register jobs")
		}
	}
	if _, err := client.Solve(ctx, &control.SolveRequest{}); err != nil {
		t.Fatal(err)
	}
	for _, stream := range statuses {
		if _, err := stream.Recv(); err != io.EOF {
			t.Fatalf("status did not finish after Solve: %v", err)
		}
	}
}
