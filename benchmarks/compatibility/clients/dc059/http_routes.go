package fixture

import (
	"context"
	"errors"
	"io"
	"net"
	"net/http"
	"net/netip"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const vpnName = "vpn-route.conjet.test"
const VPNProof = "owned VPN route marker\n"
const DirectProof = "owned ordinary direct route marker\n"

type Ports struct {
	VPNIngress, HTTPProxy, OrdinaryDirect uint16
}

type Witness struct {
	VPNRequests, ProxyRequests, DirectRequests uint64
	ClientFrames, ServerFrames                 uint64
}

type HTTPRoutes struct {
	pair               *PeerPair
	listeners          []net.Listener
	servers            []*http.Server
	workers            sync.WaitGroup
	vpn, proxy, direct atomic.Uint64
	ports              Ports
	transport          *http.Transport
}

func NewHTTPRoutes() (*HTTPRoutes, error) {
	pair, err := NewPeerPair()
	if err != nil {
		return nil, err
	}
	r := &HTTPRoutes{pair: pair}
	ready := false
	defer func() {
		if !ready {
			r.Close()
		}
	}()
	service, err := pair.Listen(0)
	if err != nil {
		return nil, err
	}
	inside := service.Addr().(*net.TCPAddr).AddrPort()
	r.serve(service, http.HandlerFunc(func(w http.ResponseWriter, request *http.Request) {
		source, err := netip.ParseAddrPort(request.RemoteAddr)
		if err != nil || source.Addr() != vpnClientIP ||
			request.Method != "GET" || request.URL.Path != "/owned-proof" {
			http.Error(w, "unapproved VPN request", http.StatusForbidden)
			return
		}
		r.vpn.Add(1)
		io.WriteString(w, VPNProof)
	}))
	r.transport = &http.Transport{
		DisableKeepAlives: true,
		DialContext: func(ctx context.Context, proto, addr string) (net.Conn, error) {
			if proto != "tcp" || addr != "owned-vpn:80" {
				return nil, errors.New("unapproved tunnel destination")
			}
			return pair.Dial(ctx, inside)
		},
	}
	client := &http.Client{Transport: r.transport, Timeout: 2 * time.Second}
	forward := func(w http.ResponseWriter, req *http.Request) {
		probe, err := http.NewRequestWithContext(req.Context(), "GET", "http://owned-vpn/owned-proof", nil)
		if err != nil {
			http.Error(w, "cannot create VPN request", http.StatusInternalServerError)
			return
		}
		response, err := client.Do(probe)
		if err != nil {
			http.Error(w, "VPN transport failed", http.StatusBadGateway)
			return
		}
		defer response.Body.Close()
		data, err := io.ReadAll(io.LimitReader(response.Body, 129))
		if err != nil || len(data) > 128 || response.StatusCode != http.StatusOK {
			http.Error(w, "unexpected VPN response", http.StatusBadGateway)
			return
		}
		w.Write(data)
	}
	stage := func(handler http.Handler) (uint16, error) {
		listener, err := net.Listen("tcp4", "127.0.0.1:0")
		if err != nil {
			return 0, err
		}
		r.serve(listener, handler)
		return listener.Addr().(*net.TCPAddr).AddrPort().Port(), nil
	}
	r.ports.VPNIngress, err = stage(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.Method != "GET" || req.URL.Path != "/owned-proof" || req.URL.IsAbs() {
			http.Error(w, "not the owned VPN route", http.StatusForbidden)
			return
		}
		forward(w, req)
	}))
	if err != nil {
		return nil, err
	}
	r.ports.HTTPProxy, err = stage(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.Method != "GET" || req.URL.Scheme != "http" || req.URL.Host != vpnName ||
			req.URL.User != nil || req.URL.Path != "/owned-proof" || req.URL.RawQuery != "" {
			http.Error(w, "unapproved proxy origin", http.StatusForbidden)
			return
		}
		r.proxy.Add(1)
		forward(w, req)
	}))
	if err != nil {
		return nil, err
	}
	r.ports.OrdinaryDirect, err = stage(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		if req.Method != "GET" || req.URL.Path != "/owned-proof" || strings.Contains(req.RequestURI, "://") {
			http.Error(w, "not the ordinary direct path", http.StatusForbidden)
			return
		}
		r.direct.Add(1)
		io.WriteString(w, DirectProof)
	}))
	if err != nil {
		return nil, err
	}
	ready = true
	return r, nil
}

func (r *HTTPRoutes) serve(listener net.Listener, handler http.Handler) {
	server := &http.Server{Handler: handler, ReadHeaderTimeout: time.Second,
		WriteTimeout: 3 * time.Second, MaxHeaderBytes: 4 << 10}
	r.listeners = append(r.listeners, listener)
	r.servers = append(r.servers, server)
	r.workers.Go(func() { _ = server.Serve(listener) })
}

func (r *HTTPRoutes) Ports() Ports { return r.ports }

func (r *HTTPRoutes) Witness() Witness {
	return Witness{
		VPNRequests: r.vpn.Load(), ProxyRequests: r.proxy.Load(), DirectRequests: r.direct.Load(),
		ClientFrames: r.pair.clientBind.tx.Load(), ServerFrames: r.pair.serverBind.tx.Load(),
	}
}

func (r *HTTPRoutes) Close() {
	for _, server := range r.servers {
		server.Close()
	}
	for _, listener := range r.listeners {
		listener.Close()
	}
	if r.transport != nil {
		r.transport.CloseIdleConnections()
	}
	r.pair.Close()
	r.workers.Wait()
}
