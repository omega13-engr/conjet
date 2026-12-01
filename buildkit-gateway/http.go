package gateway

import (
	"bufio"
	"context"
	"errors"
	"net"
	"net/http"
	"strings"
	"time"

	control "github.com/moby/buildkit/api/services/control"
	"github.com/moby/buildkit/session"
	"github.com/moby/buildkit/session/grpchijack"
	"golang.org/x/net/http2"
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
	// Status streams wait for jobs registered by Solve; frontend control may
	// also remain open. Do not let waiting status streams starve registration.
	maxControlStreams = 3 * maxConcurrentTargets
)

type sessionSlot struct {
	ready   chan struct{}
	session *reverseSession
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

		id := request.Header.Get(sessionUUID)
		if !validSessionID(id) || len(request.Header.Values(sessionUUID)) != 1 ||
			len(request.Header.Get(sessionSharedKey)) > 256 || len(request.Header.Values(sessionMethod)) > 64 {
			http.Error(response, "invalid BuildKit session headers", http.StatusBadRequest)
			return
		}
		slot := &sessionSlot{ready: make(chan struct{})}
		b.mu.Lock()
		duplicate := b.sessions[id] != nil
		if !duplicate {
			if b.sessions == nil {
				b.sessions = make(map[string]*sessionSlot)
			}
			b.sessions[id] = slot
			if b.changed != nil {
				close(b.changed)
				b.changed = nil
			}
		}
		b.mu.Unlock()
		if duplicate {
			http.Error(response, "BuildKit session is already open", http.StatusConflict)
			return
		}
		defer func() {
			b.mu.Lock()
			delete(b.sessions, id)
			b.mu.Unlock()
			if slot.session == nil {
				close(slot.ready)
			}
		}()
		connection, err := upgrade(response)
		if err != nil {
			return
		}
		defer connection.Close()
		incoming := http.Header{}
		for _, name := range []string{sessionUUID, sessionSharedKey, sessionEncodedKey, sessionMethod} {
			incoming[name] = request.Header.Values(name)
		}
		ctx, cancel := context.WithCancel(request.Context())
		defer cancel()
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
			return
		}
		ctx = caller.Context(ctx)
		worker, err := session.NewSession(ctx, caller.SharedKey())
		if err != nil {
			return
		}
		reverse := &reverseSession{original: caller}
		reverse.attach(worker)
		dial := grpchijack.Dialer(control.NewControlClient(b.peer))
		_ = worker.Run(ctx, func(ctx context.Context, protocol string, headers map[string][]string) (net.Conn, error) {
			// The Solve and its local context refer to this exact client ID.
			headers[sessionUUID] = []string{id}
			connection, err := dial(ctx, protocol, headers)
			if err == nil {
				slot.session = reverse
				close(slot.ready)
			}
			return connection, err
		})
	}), nil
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
