package gateway

import (
	"context"
	"errors"
	"io"
	"sync"

	"github.com/moby/buildkit/session"
	"github.com/moby/buildkit/session/filesync"
	fstypes "github.com/tonistiigi/fsutil/types"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
)

type reverseSession struct {
	original session.Caller

	mu     sync.Mutex
	target *archive
}

func (s *reverseSession) attach(worker *session.Session) {
	if s.original.Supports(filesync.FileSync_DiffCopy_FullMethodName) ||
		s.original.Supports(filesync.FileSync_TarStream_FullMethodName) {
		worker.Allow(&contextSource{original: s.original})
	}
	worker.Allow(filesync.NewFSSyncTarget(filesync.WithFSSync(0, s.openExport)))
}

func (s *reverseSession) beginExport(target *archive) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.target != nil {
		return status.Error(codes.ResourceExhausted, "default image load already in progress for this session")
	}
	s.target = target
	return nil
}

func (s *reverseSession) endExport(target *archive) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.target == target {
		s.target = nil
	}
}

func (s *reverseSession) openExport(meta map[string]string) (io.WriteCloser, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.target == nil {
		return nil, status.Error(codes.FailedPrecondition, "no active default image load for this session")
	}
	return s.target.open(meta)
}

type contextSource struct {
	filesync.UnimplementedFileSyncServer
	original session.Caller
}

func (s *contextSource) Register(server *grpc.Server) {
	filesync.RegisterFileSyncServer(server, s)
}

func (s *contextSource) DiffCopy(worker filesync.FileSync_DiffCopyServer) error {
	if !s.original.Supports(filesync.FileSync_DiffCopy_FullMethodName) {
		return status.Error(codes.Unimplemented, "client did not advertise context diff copy")
	}
	client := filesync.NewFileSyncClient(s.original.Conn())
	return s.forward(worker, client.DiffCopy)
}

func (s *contextSource) TarStream(worker filesync.FileSync_TarStreamServer) error {
	if !s.original.Supports(filesync.FileSync_TarStream_FullMethodName) {
		return status.Error(codes.Unimplemented, "client did not advertise a context tar stream")
	}
	client := filesync.NewFileSyncClient(s.original.Conn())
	return s.forward(worker, client.TarStream)
}

func (s *contextSource) forward(
	worker grpc.BidiStreamingServer[fstypes.Packet, fstypes.Packet],
	open func(context.Context, ...grpc.CallOption) (grpc.BidiStreamingClient[fstypes.Packet, fstypes.Packet], error),
) error {
	ctx, cancel := context.WithCancel(s.original.Context(worker.Context()))
	defer cancel()
	client, err := open(metadata.NewOutgoingContext(ctx, contextMetadata(worker.Context())))
	if err != nil {
		return err
	}
	input := make(chan error, 1)
	go func() {
		for {
			packet, err := worker.Recv()
			if errors.Is(err, io.EOF) {
				input <- client.CloseSend()
				return
			}
			if err == nil {
				err = client.Send(packet)
			}
			if err != nil {
				// A remote gRPC status is read by the receive side.
				if errors.Is(err, io.EOF) {
					err = nil
				}
				input <- err
				if err != nil {
					cancel()
				}
				return
			}
		}
	}()
	for {
		packet, err := client.Recv()
		if errors.Is(err, io.EOF) {
			return nil
		}
		if err != nil {
			select {
			case uploadError := <-input:
				if uploadError != nil {
					return uploadError
				}
			default:
			}
			return err
		}
		if err := worker.Send(packet); err != nil {
			return err
		}
	}
}

func contextMetadata(ctx context.Context) metadata.MD {
	incoming, _ := metadata.FromIncomingContext(ctx)
	out := metadata.MD{}
	for _, key := range []string{"dir-name", "include-patterns", "exclude-patterns", "followpaths"} {
		for _, field := range []string{key, key + "-encoded"} {
			if values := incoming.Get(field); len(values) != 0 {
				out.Set(field, values...)
			}
		}
	}
	return out
}
