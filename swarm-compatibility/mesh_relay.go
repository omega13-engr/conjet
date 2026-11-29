package swarm

import (
	"context"
	"errors"
	"io"
	"net"
	"net/http"
	"net/netip"
	"slices"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

type MeshRelay struct {
	member netip.Addr
	mu     sync.Mutex
	routes map[string]*tcpRoute
	closed bool
}

type routeRequest struct {
	Listen  string
	Network string
	Targets []string
}

type tcpRoute struct {
	listener net.Listener
	cancel   context.CancelFunc
	tasks    sync.WaitGroup
	slots    chan struct{}
	hits     atomic.Uint64
}

func (m *MeshRelay) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	key := strings.TrimPrefix(r.URL.Path, "/v1.44")
	key = strings.TrimPrefix(key, "/conjet/overlay/routes/")
	if !taskID.MatchString(key) || r.URL.RawQuery != "" {
		writeJSON(w, http.StatusBadRequest, map[string]string{"message": "expected an owned mesh route ID"})
		return
	}

	switch r.Method {
	case http.MethodPost:
		var request routeRequest
		if err := decode(r, &request); err != nil {
			code, reason := toHTTP(err)
			writeJSON(w, code, map[string]string{"message": reason})
			return
		}
		if err := m.open(key, request); err != nil {
			code, reason := toHTTP(err)
			writeJSON(w, code, map[string]string{"message": reason})
			return
		}
		w.WriteHeader(http.StatusCreated)
	case http.MethodDelete:
		m.remove(key)
		w.WriteHeader(http.StatusNoContent)
	default:
		w.WriteHeader(http.StatusMethodNotAllowed)
	}
}

func (m *MeshRelay) open(id string, request routeRequest) error {
	listen, err := netip.ParseAddrPort(request.Listen)
	network, badNetwork := netip.ParsePrefix(request.Network)
	if err != nil || badNetwork != nil || listen.Port() < 1024 || !ownedAddress(listen.Addr()) ||
		(!privatePeers(listen.Addr(), network) && listen.Addr() != m.member) ||
		len(request.Targets) == 0 || len(request.Targets) > 8 {
		return status.Error(codes.InvalidArgument, "expected an owned private mesh endpoint")
	}
	addresses := make([]string, 0, len(request.Targets))
	for _, candidate := range request.Targets {
		peer, err := netip.ParseAddrPort(candidate)
		if err != nil || !privatePeers(peer.Addr(), network) || slices.Contains(addresses, peer.String()) ||
			peer.Port() < 1024 || peer == listen {
			return status.Error(codes.InvalidArgument, "invalid or duplicated overlay destination")
		}
		addresses = append(addresses, peer.String())
	}

	m.mu.Lock()
	defer m.mu.Unlock()
	if _, exists := m.routes[id]; m.closed || exists || len(m.routes) == 8 {
		return status.Error(codes.AlreadyExists, "mesh route ID or capacity is unavailable")
	}
	listener, err := net.Listen("tcp4", listen.String())
	if err != nil {
		return status.Error(codes.AlreadyExists, "owned mesh address could not be opened")
	}
	ctx, cancel := context.WithCancel(context.Background())
	route := &tcpRoute{listener: listener, cancel: cancel, slots: make(chan struct{}, 16)}
	route.tasks.Add(1)
	go route.serve(ctx, addresses)
	m.routes[id] = route
	return nil
}

func (m *MeshRelay) remove(id string) {
	m.mu.Lock()
	route := m.routes[id]
	delete(m.routes, id)
	m.mu.Unlock()
	if route != nil {
		route.close()
	}
}

func (m *MeshRelay) close() {
	m.mu.Lock()
	all := m.routes
	m.closed = true
	m.routes = make(map[string]*tcpRoute)
	m.mu.Unlock()
	for _, route := range all {
		route.close()
	}
}

func (r *tcpRoute) close() {
	r.cancel()
	_ = r.listener.Close()
	r.tasks.Wait()
}

func (r *tcpRoute) serve(ctx context.Context, addresses []string) {
	defer r.tasks.Done()
	for {
		incoming, err := r.listener.Accept()
		if err != nil {
			return
		}
		select {
		case r.slots <- struct{}{}:
			r.tasks.Add(1)
			go func() {
				defer r.tasks.Done()
				defer func() { <-r.slots }()
				defer incoming.Close()
				r.forward(ctx, incoming.(*net.TCPConn), addresses)
			}()
		default:
			incoming.Close()
		}
	}
}

func (r *tcpRoute) forward(ctx context.Context, client *net.TCPConn, addresses []string) {
	first := r.hits.Add(1) - 1
	dialer := net.Dialer{Timeout: 800 * time.Millisecond}
	var upstream *net.TCPConn
	for index := range addresses {
		target := addresses[(int(first%uint64(len(addresses)))+index)%len(addresses)]
		socket, err := dialer.DialContext(ctx, "tcp4", target)
		if err == nil {
			upstream = socket.(*net.TCPConn)
			break
		}
		if errors.Is(err, context.Canceled) {
			return
		}
	}
	if upstream == nil {
		return
	}
	defer upstream.Close()
	stop := context.AfterFunc(ctx, func() {
		client.Close()
		upstream.Close()
	})
	defer stop()
	deadline := time.Now().Add(30 * time.Second)
	_ = client.SetDeadline(deadline)
	_ = upstream.SetDeadline(deadline)
	sent := make(chan struct{})
	go func() {
		_, _ = io.Copy(upstream, client)
		_ = upstream.CloseWrite()
		close(sent)
	}()
	_, _ = io.Copy(client, upstream)
	_ = client.Close()
	<-sent
}
