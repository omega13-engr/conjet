package gateway

import (
	"context"
	"io"
	"net"
	"net/http"
	"path/filepath"
	"testing"
	"time"

	control "github.com/moby/buildkit/api/services/control"
	"golang.org/x/net/http2"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

func TestBuildBatch(t *testing.T) {
	var batch buildBatch
	send := func(ref string, kind control.BuildHistoryEventType, failure bool, want string) {
		t.Helper()
		record := &control.BuildHistoryRecord{Ref: ref}
		if failure {
			record.Error = status.New(codes.Canceled, "cancelled").Proto()
		}
		if got := batch.observe(&control.BuildHistoryEvent{Type: kind, Record: record}); got != want {
			t.Fatalf("%s %v: got %q, want %q", ref, kind, got, want)
		}
	}
	send("replay", control.BuildHistoryEventType_COMPLETE, true, "")
	send("", control.BuildHistoryEventType_STARTED, false, "")
	send("a", control.BuildHistoryEventType_STARTED, false, "+")
	send("a", control.BuildHistoryEventType_STARTED, false, "")
	send("b", control.BuildHistoryEventType_STARTED, false, "")
	send("b", control.BuildHistoryEventType_COMPLETE, true, "")
	send("a", control.BuildHistoryEventType_COMPLETE, false, "!")
	send("a", control.BuildHistoryEventType_COMPLETE, true, "")
	send("c", control.BuildHistoryEventType_STARTED, false, "+")
	send("c", control.BuildHistoryEventType_COMPLETE, false, "-")
	send("d", control.BuildHistoryEventType_STARTED, false, "+")
	send("d", control.BuildHistoryEventType_DELETED, false, "!")
}

type historyServer struct {
	control.UnimplementedControlServer
}

func (historyServer) ListenBuildHistory(req *control.BuildHistoryRequest, stream grpc.ServerStreamingServer[control.BuildHistoryEvent]) error {
	if !req.ActiveOnly || req.EarlyExit {
		return status.Error(codes.Unimplemented, "expected a live subscription without historical records")
	}
	record := &control.BuildHistoryRecord{Ref: "test"}
	if err := stream.Send(&control.BuildHistoryEvent{Type: control.BuildHistoryEventType_STARTED, Record: record}); err != nil {
		return err
	}
	record = &control.BuildHistoryRecord{Ref: "test", Error: status.New(codes.Unknown, "client disappeared").Proto()}
	if err := stream.Send(&control.BuildHistoryEvent{Type: control.BuildHistoryEventType_COMPLETE, Record: record}); err != nil {
		return err
	}
	<-stream.Context().Done()
	return stream.Context().Err()
}

func TestWatchBuildExitsOverDockerSocket(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 4*time.Second)
	defer cancel()
	path := filepath.Join(t.TempDir(), "docker.sock")
	listener, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	peer := grpc.NewServer()
	defer peer.Stop()
	control.RegisterControlServer(peer, historyServer{})
	server := http.Server{Handler: http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.Method != http.MethodPost || req.URL.Path != "/grpc" || req.Header.Get("Upgrade") != "h2c" {
			http.Error(w, "invalid endpoint", http.StatusBadRequest)
			return
		}
		conn, err := upgrade(w)
		if err != nil {
			t.Error(err)
			return
		}
		defer conn.Close()
		(&http2.Server{}).ServeConn(conn, &http2.ServeConnOpts{Handler: peer, Context: ctx})
	})}
	defer server.Close()
	go server.Serve(listener)
	reader, writer := io.Pipe()
	defer reader.Close()
	done := make(chan error, 1)
	go func() {
		err := WatchBuildExits(ctx, path, writer)
		writer.CloseWithError(err)
		done <- err
	}()
	var notices [2]byte
	if _, err := io.ReadFull(reader, notices[:]); err != nil || string(notices[:]) != "+!" {
		t.Fatalf("notifications: %q, %v", notices, err)
	}
	cancel()
	select {
	case <-time.After(time.Second):
		t.Fatal("watcher did not stop")
	case err := <-done:
		if err != nil {
			t.Fatal(err)
		}
	}
}
