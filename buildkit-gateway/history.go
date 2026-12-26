package gateway

import (
	"bufio"
	"context"
	"errors"
	"io"
	"net"
	"net/http"
	"time"

	control "github.com/moby/buildkit/api/services/control"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/status"
)

// Docker's embedded BuildKit does not publish executor exits on /events.
// Subscribe out of band. Neither build traffic nor build metadata crosses
// the notification pipe to conjetd.
func WatchBuildExits(ctx context.Context, socket string, out io.Writer) error {
	conn, err := grpc.NewClient("passthrough:///docker",
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return dialHistory(ctx, socket)
		}))
	if err != nil {
		return err
	}
	defer conn.Close()
	client := control.NewControlClient(conn)
	for ctx.Err() == nil {
		// ActiveOnly takes a snapshot of running solves and then streams
		// transitions. Never replay errors from earlier boots or reconnects.
		stream, err := client.ListenBuildHistory(ctx, &control.BuildHistoryRequest{ActiveOnly: true},
			grpc.WaitForReady(true), grpc.MaxCallRecvMsgSize(grpcLimit))
		var batch buildBatch
		for err == nil {
			var event *control.BuildHistoryEvent
			event, err = stream.Recv()
			if err == nil {
				if notice := batch.observe(event); notice != "" {
					if _, writeErr := io.WriteString(out, notice); writeErr != nil {
						return writeErr
					}
				}
			}
		}
		if status.Code(err) == codes.Unimplemented {
			return err
		}
		select {
		case <-ctx.Done():
		case <-time.After(time.Second):
		}
	}
	return nil
}

// A Compose invocation can run multiple solves concurrently. A failed solve
// must not cause reclaim while its siblings are still working.
type buildBatch struct {
	active map[string]bool
	failed bool
}

func (b *buildBatch) observe(event *control.BuildHistoryEvent) string {
	record := event.GetRecord()
	ref := record.GetRef()
	if ref == "" {
		return ""
	}
	switch event.Type {
	case control.BuildHistoryEventType_STARTED:
		if len(b.active) == 0 {
			b.active = map[string]bool{ref: true}
			b.failed = false
			return "+"
		}
		b.active[ref] = true
	case control.BuildHistoryEventType_COMPLETE, control.BuildHistoryEventType_DELETED:
		if !b.active[ref] {
			return ""
		}
		delete(b.active, ref)
		b.failed = b.failed || record.Error != nil || event.Type == control.BuildHistoryEventType_DELETED
		if len(b.active) == 0 {
			if b.failed {
				return "!"
			}
			return "-"
		}
	}
	return ""
}

func dialHistory(ctx context.Context, socket string) (net.Conn, error) {
	conn, err := (&net.Dialer{}).DialContext(ctx, "unix", socket)
	if err != nil {
		return nil, err
	}
	defer func() {
		if err != nil {
			conn.Close()
		}
	}()
	if err = conn.SetDeadline(time.Now().Add(5 * time.Second)); err != nil {
		return nil, err
	}
	if _, err = io.WriteString(conn, "POST /grpc HTTP/1.1\r\nHost: docker\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nContent-Length: 0\r\n\r\n"); err != nil {
		return nil, err
	}
	limited := &io.LimitedReader{R: conn, N: 16 << 10}
	reader := bufio.NewReader(limited)
	response, err := http.ReadResponse(reader, &http.Request{Method: http.MethodPost})
	if err != nil {
		return nil, err
	}
	if response.StatusCode != http.StatusSwitchingProtocols || !hasHeaderToken(response.Header.Values("Upgrade"), "h2c") {
		err = errors.New("Docker did not upgrade the BuildKit history stream")
		return nil, err
	}
	if err = conn.SetDeadline(time.Time{}); err != nil {
		return nil, err
	}
	limited.N = 1<<63 - 1
	return &bufferedConn{Conn: conn, reader: reader}, nil
}
