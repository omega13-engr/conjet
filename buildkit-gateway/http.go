package gateway

import (
	"bufio"
	"context"
	"errors"
	"net"
	"net/http"
	"slices"
	"strings"
	"time"

	control "github.com/moby/buildkit/api/services/control"
	"github.com/moby/buildkit/session"
	"github.com/moby/buildkit/session/filesync"
	"github.com/moby/buildkit/session/grpchijack"
	"golang.org/x/net/http2"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"
)

const (
	sessionUUID       = "X-Docker-Expose-Session-Uuid"
	sessionSharedKey  = "X-Docker-Expose-Session-Sharedkey"
	sessionEncodedKey = "X-Docker-Expose-Session-Sharedkey-Encoded"
	sessionMethod     = "X-Docker-Expose-Session-Grpc-Method"
	// Each admitted target needs a control transport and a reverse session.
	// Keep pending transports bounded independently of active Solve work.
	maxConcurrentTargets = 17
	maxClientConnections = 2 * maxConcurrentTargets
	// Status and a shared source can stay open throughout a Solve.
	// Reserve space for the frontend control RPCs that let each Solve finish.
	maxControlStreams = 4 * maxConcurrentTargets
)

type sessionSlot struct {
	sourceOnly bool
	ready      chan struct{}
	session    *reverseSession
}

// Both transports share a single ID namespace. A shared local input can
// never be acquired as a Solve's exporter, even while it is opening.
func (b *controlBridge) reserveSession(id string, sourceOnly bool) (*sessionSlot, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.sessions[id] != nil {
		return nil, status.Error(codes.AlreadyExists, "BuildKit session is already open")
	}
	slot := &sessionSlot{sourceOnly: sourceOnly}
	if sourceOnly {
		if b.sourceCount >= maxConcurrentTargets {
			return nil, status.Error(codes.ResourceExhausted, "all shared BuildKit sources are in use")
		}
		b.sourceCount++
	} else {
		slot.ready = make(chan struct{})
	}
	if b.sessions == nil {
		b.sessions = make(map[string]*sessionSlot)
	}
	b.sessions[id] = slot
	if b.changed != nil {
		close(b.changed)
		b.changed = nil
	}
	return slot, nil
}

func (b *controlBridge) releaseSession(id string, slot *sessionSlot) {
	b.mu.Lock()
	defer b.mu.Unlock()
	delete(b.sessions, id)
	if slot.sourceOnly {
		b.sourceCount--
	} else if slot.session == nil {
		close(slot.ready)
	}
}

func (b *controlBridge) handler() (http.Handler, error) {
	original, err := session.NewManager()
	if err != nil {
		return nil, err
	}
	grpcServer := b.server()
	h2 := &http2.Server{MaxConcurrentStreams: maxControlStreams}
	connections := make(chan struct{}, maxClientConnections)
	return http.HandlerFunc(func(response http.ResponseWriter, request *http.Request) {
		route := strings.TrimPrefix(request.URL.Path, "/v1.44")
		if request.Method != http.MethodPost || (route != "/grpc" && route != "/session") {
			http.NotFound(response, request)
			return
		}
		if request.URL.RawQuery != "" || request.ContentLength != 0 || len(request.TransferEncoding) != 0 ||
			!hasHeaderToken(request.Header.Values("Connection"), "upgrade") ||
			!strings.EqualFold(request.Header.Get("Upgrade"), "h2c") {
			http.Error(response, "expected a bodyless BuildKit h2c upgrade", http.StatusBadRequest)
			return
		}
		select {
		case connections <- struct{}{}:
			defer func() { <-connections }()
		default:
			http.Error(response, "all native BuildKit connections are in use", http.StatusServiceUnavailable)
			return
		}
		if route == "/grpc" {
			connection, err := upgrade(response)
			if err == nil {
				defer connection.Close()
				stop := context.AfterFunc(request.Context(), func() { connection.Close() })
				defer stop()
				h2.ServeConn(connection, &http2.ServeConnOpts{Context: request.Context(), Handler: grpcServer})
			}
			return
		}

		incoming := sessionHeaders(request.Header.Values)
		id := incoming.Get(sessionUUID)
		if !validSessionHeaders(incoming) {
			http.Error(response, "invalid BuildKit session headers", http.StatusBadRequest)
			return
		}
		slot, err := b.reserveSession(id, false)
		if err != nil {
			http.Error(response, "BuildKit session is already open", http.StatusConflict)
			return
		}
		defer b.releaseSession(id, slot)
		connection, err := upgrade(response)
		if err != nil {
			return
		}
		defer connection.Close()
		_ = b.serveSession(request.Context(), original, connection, incoming, slot)
	}), nil
}

func sessionHeaders(values func(string) []string) http.Header {
	incoming := http.Header{}
	for _, name := range []string{sessionUUID, sessionSharedKey, sessionEncodedKey, sessionMethod} {
		incoming[name] = values(name)
	}
	return incoming
}

func validSessionHeaders(h http.Header) bool {
	return len(h.Values(sessionUUID)) == 1 && validSessionID(h.Get(sessionUUID)) &&
		len(h.Values(sessionSharedKey)) <= 1 && len(h.Get(sessionSharedKey)) <= 256 &&
		len(h.Values(sessionEncodedKey)) <= 1 && len(h.Get(sessionEncodedKey)) <= 5 &&
		len(h.Values(sessionMethod)) <= 64
}

// Compose and Bake can name a separate Control.Session in local-sessionid:*.
// Register it under the original ID before BuildKit falls back to the per-Solve
// session. Only forward local inputs, never the client's other capabilities.
func (b *controlBridge) sharedSource(stream grpc.ServerStream) error {
	md, _ := metadata.FromIncomingContext(stream.Context())
	incoming := sessionHeaders(md.Get)
	if !validSessionHeaders(incoming) {
		return status.Error(codes.InvalidArgument, "invalid shared BuildKit session headers")
	}
	if !slices.ContainsFunc(incoming.Values(sessionMethod), func(method string) bool {
		return strings.EqualFold(method, filesync.FileSync_DiffCopy_FullMethodName)
	}) {
		return status.Error(codes.Unimplemented, "shared BuildKit session requires a local diff source")
	}
	id := incoming.Get(sessionUUID)
	slot, err := b.reserveSession(id, true)
	if err != nil {
		return err
	}
	defer b.releaseSession(id, slot)
	original, err := session.NewManager()
	if err != nil {
		return err
	}
	conn, _, _ := grpchijack.Hijack(&grpc.GenericServerStream[control.BytesMessage, control.BytesMessage]{ServerStream: stream})
	ctx, cancel := context.WithCancel(stream.Context())
	defer cancel()
	return b.serveSession(ctx, original, &sourceConn{Conn: conn, cancel: cancel}, incoming, slot)
}

// The handler owns the incoming gRPC stream. On a client half-close, end
// both session directions promptly. grpchijack.Close would drain the stream
// until EOF, blocking handler return when the worker disconnects first.
type sourceConn struct {
	net.Conn
	cancel context.CancelFunc
}

func (c *sourceConn) Read(p []byte) (int, error) {
	n, err := c.Conn.Read(p)
	if err != nil {
		c.cancel()
	}
	return n, err
}

func (c *sourceConn) Close() error {
	c.cancel()
	return nil
}

func (b *controlBridge) serveSession(parent context.Context, original *session.Manager, connection net.Conn, incoming http.Header, slot *sessionSlot) error {
	id := incoming.Get(sessionUUID)
	ctx, cancel := context.WithCancel(parent)
	done := make(chan struct{})
	go func() {
		defer close(done)
		defer cancel()
		_ = original.HandleConn(ctx, connection, incoming)
	}()
	defer func() {
		cancel()
		connection.Close()
		<-done
	}()

	wait, stop := context.WithTimeout(ctx, 5*time.Second)
	caller, err := original.Get(wait, id, false)
	stop()
	if err != nil {
		return err
	}
	workerCtx := caller.Context(ctx)
	worker, err := session.NewSession(workerCtx, caller.SharedKey())
	if err != nil {
		return err
	}
	reverse := &reverseSession{original: caller}
	if !slot.sourceOnly {
		reverse.attach(worker)
	} else {
		worker.Allow(&contextSource{original: caller})
	}
	dial := grpchijack.Dialer(control.NewControlClient(b.peer))
	return worker.Run(workerCtx, func(ctx context.Context, protocol string, headers map[string][]string) (net.Conn, error) {
		// Solve and its local inputs refer to these exact client IDs.
		headers[sessionUUID] = []string{id}
		connection, err := dial(ctx, protocol, headers)
		if err == nil && !slot.sourceOnly {
			slot.session = reverse
			close(slot.ready)
		}
		return connection, err
	})
}

func hasHeaderToken(headers []string, expected string) bool {
	for _, line := range headers {
		for token := range strings.SplitSeq(line, ",") {
			if strings.EqualFold(strings.TrimSpace(token), expected) {
				return true
			}
		}
	}
	return false
}

func validSessionID(value string) bool {
	if len(value) < 12 || len(value) > 128 {
		return false
	}
	for _, c := range []byte(value) {
		if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' ||
			c >= '0' && c <= '9' || c == '_' || c == '-') {
			return false
		}
	}
	return true
}

type bufferedConn struct {
	net.Conn
	reader *bufio.Reader
}

func (c *bufferedConn) Read(p []byte) (int, error) { return c.reader.Read(p) }

func upgrade(response http.ResponseWriter) (net.Conn, error) {
	connection, buffer, err := http.NewResponseController(response).Hijack()
	if err != nil {
		http.Error(response, "BuildKit connection cannot be upgraded", http.StatusInternalServerError)
		return nil, err
	}
	// Clear HTTP header deadlines before passing the connection to HTTP/2.
	if err := connection.SetDeadline(time.Time{}); err != nil {
		connection.Close()
		return nil, err
	}
	_, wrote := buffer.WriteString("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n")
	if err := errors.Join(wrote, buffer.Flush()); err != nil {
		connection.Close()
		return nil, err
	}
	return &bufferedConn{Conn: connection, reader: buffer.Reader}, nil
}
