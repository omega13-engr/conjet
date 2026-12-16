package gateway

import (
	"context"
	"errors"
	"fmt"
	"io"
	"sync"
	"time"

	control "github.com/moby/buildkit/api/services/control"
	gateway "github.com/moby/buildkit/frontend/gateway/pb"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/proto"
)

const grpcLimit = 16 << 20

// Discovery may arrive while the lazily started worker is still opening its
// control socket. Wait for a ready transport only for these read-only RPCs;
// never replay Solve or extend the caller's earlier cancellation/deadline.
const discoveryTimeout = 5 * time.Second

type frame []byte

type wireCodec struct{}

func (wireCodec) Name() string { return "proto" }

func (wireCodec) Marshal(value any) ([]byte, error) {
	switch value := value.(type) {
	case *frame:
		return []byte(*value), nil
	case proto.Message:
		return proto.Marshal(value)
	default:
		return nil, fmt.Errorf("unsupported gRPC message type %T", value)
	}
}

func (wireCodec) Unmarshal(data []byte, value any) error {
	switch value := value.(type) {
	case *frame:
		*value = append((*value)[:0], data...)
		return nil
	case proto.Message:
		return proto.Unmarshal(data, value)
	default:
		return fmt.Errorf("unsupported gRPC message type %T", value)
	}
}

type controlBridge struct {
	peer          grpc.ClientConnInterface
	archiveRoot   string
	archiveLimit  int64
	importArchive func(context.Context, io.Reader, string) error

	mu          sync.Mutex
	sessions    map[string]*sessionSlot
	sourceCount int
	changed     chan struct{}
}

func (b *controlBridge) server() *grpc.Server {
	return grpc.NewServer(
		grpc.ForceServerCodec(wireCodec{}),
		grpc.MaxRecvMsgSize(grpcLimit),
		grpc.MaxSendMsgSize(grpcLimit),
		grpc.MaxConcurrentStreams(maxControlStreams),
		grpc.UnknownServiceHandler(b.dispatch),
	)
}

func (b *controlBridge) dispatch(_ any, stream grpc.ServerStream) error {
	method, ok := grpc.MethodFromServerStream(stream)
	if !ok {
		return status.Error(codes.Internal, "missing BuildKit RPC method")
	}
	switch method {
	case control.Control_Session_FullMethodName:
		return b.sharedSource(stream)
	case control.Control_Solve_FullMethodName:
		request := new(control.SolveRequest)
		if err := stream.RecvMsg(request); err != nil {
			return err
		}
		response, err := b.solve(stream.Context(), request)
		if err != nil {
			return err
		}
		return stream.SendMsg(response)
	case control.Control_Info_FullMethodName:
		request := new(control.InfoRequest)
		if err := stream.RecvMsg(request); err != nil {
			return err
		}
		ctx, cancel := context.WithTimeout(forwardMetadata(stream.Context()), discoveryTimeout)
		defer cancel()
		info, err := control.NewControlClient(b.peer).Info(ctx, request, grpc.WaitForReady(true))
		if err != nil {
			return err
		}
		return stream.SendMsg(info)
	case control.Control_ListWorkers_FullMethodName:
		request := new(control.ListWorkersRequest)
		if err := stream.RecvMsg(request); err != nil {
			return err
		}
		ctx, cancel := context.WithTimeout(forwardMetadata(stream.Context()), discoveryTimeout)
		defer cancel()
		workers, err := control.NewControlClient(b.peer).ListWorkers(ctx, request, grpc.WaitForReady(true))
		if err != nil {
			return err
		}
		// The Docker driver interprets this label as support for the
		// daemon's containerd image store. This worker runs OCI builds
		// behind the native archive importer, which has its own limits.
		view := proto.CloneOf(workers)
		for _, item := range view.GetRecord() {
			delete(item.Labels, "org.mobyproject.buildkit.worker.snapshotter")
		}
		return stream.SendMsg(view)
	// Buildx reads provenance blobs from the worker's read-only content service.
	case "/containerd.services.content.v1.Content/Info", "/containerd.services.content.v1.Content/Read",
		control.Control_Status_FullMethodName, control.Control_ListenBuildHistory_FullMethodName,
		control.Control_DiskUsage_FullMethodName, control.Control_Prune_FullMethodName,
		gateway.LLBBridge_Ping_FullMethodName, gateway.LLBBridge_Inputs_FullMethodName,
		gateway.LLBBridge_Return_FullMethodName, gateway.LLBBridge_Solve_FullMethodName,
		gateway.LLBBridge_ReadFile_FullMethodName, gateway.LLBBridge_ReadDir_FullMethodName,
		gateway.LLBBridge_StatFile_FullMethodName, gateway.LLBBridge_Evaluate_FullMethodName,
		gateway.LLBBridge_ResolveImageConfig_FullMethodName, gateway.LLBBridge_ResolveSourceMeta_FullMethodName,
		gateway.LLBBridge_Warn_FullMethodName:
		return b.forward(stream, method)
	default:
		return status.Error(codes.Unimplemented, "RPC is outside native default BuildKit scope")
	}
}

func (b *controlBridge) forward(client grpc.ServerStream, method string) error {
	var request frame
	if err := client.RecvMsg(&request); err != nil {
		return err
	}
	ctx := forwardMetadata(client.Context())
	peer, err := b.peer.NewStream(ctx, &grpc.StreamDesc{ServerStreams: true}, method,
		grpc.ForceCodec(wireCodec{}), grpc.MaxCallSendMsgSize(grpcLimit), grpc.MaxCallRecvMsgSize(grpcLimit))
	if err != nil {
		return err
	}
	if err := peer.SendMsg(&request); err != nil && !errors.Is(err, io.EOF) {
		return err
	}
	if err := peer.CloseSend(); err != nil && !errors.Is(err, io.EOF) {
		return err
	}
	header, err := peer.Header()
	if err != nil {
		client.SetTrailer(peer.Trailer())
		return err
	}
	if len(header) > 0 {
		if err := client.SendHeader(header); err != nil {
			return err
		}
	}
	for {
		var response frame
		err := peer.RecvMsg(&response)
		if err != nil {
			client.SetTrailer(peer.Trailer())
			if errors.Is(err, io.EOF) {
				return nil
			}
			return err
		}
		if err := client.SendMsg(&response); err != nil {
			return err
		}
	}
}

func forwardMetadata(ctx context.Context) context.Context {
	incoming, _ := metadata.FromIncomingContext(ctx)
	forward := metadata.MD{}
	for _, key := range []string{"buildkit-controlapi-buildid", "traceparent", "tracestate"} {
		if values := incoming.Get(key); len(values) != 0 {
			forward.Set(key, values...)
		}
	}
	return metadata.NewOutgoingContext(ctx, forward)
}

func (b *controlBridge) solve(ctx context.Context, request *control.SolveRequest) (*control.SolveResponse, error) {
	forward, capture, err := planDefaultExport(request)
	if err != nil {
		return nil, err
	}
	peer := control.NewControlClient(b.peer)
	if !capture {
		if exporters := forward.GetExporters(); len(exporters) == 1 && exporters[0].GetType() == "local" {
			session, err := b.waitForSession(ctx, forward.GetSession())
			if err != nil {
				return nil, err
			}
			if err := session.beginLocalExport(); err != nil {
				return nil, err
			}
			defer session.endLocalExport()
		}
		return peer.Solve(forwardMetadata(ctx), forward)
	}
	session, err := b.waitForSession(ctx, forward.GetSession())
	if err != nil {
		return nil, err
	}
	target := &archive{root: b.archiveRoot, remaining: b.archiveLimit}
	if err := session.beginExport(target); err != nil {
		return nil, err
	}
	defer func() {
		session.endExport(target)
		_ = target.remove()
	}()
	result, err := peer.Solve(forwardMetadata(ctx), forward)
	if err != nil {
		return nil, err
	}
	tags := forward.GetExporters()[0].GetAttrs()["name"]
	if err := target.importVerified(ctx, tags, b.importArchive); err != nil {
		return nil, status.Errorf(codes.FailedPrecondition, "import default BuildKit image: %v", err)
	}
	return result, nil
}

func (b *controlBridge) waitForSession(ctx context.Context, id string) (*reverseSession, error) {
	if !validSessionID(id) {
		return nil, status.Error(codes.InvalidArgument, "default image export has an invalid BuildKit session ID")
	}
	wait, cancel := context.WithTimeout(ctx, 4*time.Second)
	defer cancel()
	for {
		b.mu.Lock()
		slot := b.sessions[id]
		if slot != nil && slot.sourceOnly {
			b.mu.Unlock()
			return nil, status.Error(codes.FailedPrecondition, "shared BuildKit sources cannot export images")
		}
		if b.changed == nil {
			b.changed = make(chan struct{})
		}
		changed := b.changed
		b.mu.Unlock()
		if slot != nil {
			select {
			case <-wait.Done():
				return nil, status.Error(codes.Unavailable, "owned BuildKit session did not open")
			case <-slot.ready:
			}
			if slot.session == nil {
				return nil, status.Error(codes.Unavailable, "owned BuildKit session ended before opening")
			}
			return slot.session, nil
		}
		select {
		case <-wait.Done():
			return nil, status.Error(codes.FailedPrecondition, "default image export has no owned BuildKit session")
		case <-changed:
		}
	}
}
