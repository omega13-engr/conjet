package project

import (
	"bytes"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httputil"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"
)

type clientKey struct{}

type proxy struct {
	ports       [4]port
	warmup      warmup
	ctx         context.Context
	home, tools string
	removable   bool
	shared      []string
	transport   *http.Transport
	upload      sync.Mutex
	ready       bool
	mu          sync.Mutex
	containers  map[string][]*mount
	watching    map[string]bool
}

func (p *proxy) save() error {
	data, err := json.Marshal(p.containers)
	if err != nil {
		return err
	}
	tmp, err := os.CreateTemp(p.home, ".binds-")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	_, err = tmp.Write(data)
	if closeErr := tmp.Close(); err != nil {
		return err
	} else if closeErr != nil {
		return closeErr
	}
	return os.Rename(tmp.Name(), filepath.Join(p.home, "project-binds.json"))
}

func validID(s string) bool {
	_, err := hex.DecodeString(s)
	return err == nil && len(s) == 64
}

func (p *proxy) remember(resp *http.Response, opened []*mount) error {
	if resp.StatusCode != http.StatusCreated {
		return nil
	}
	b, err := io.ReadAll(io.LimitReader(resp.Body, 1<<20))
	resp.Body.Close()
	var reply struct{ ID string }
	if err != nil || json.Unmarshal(b, &reply) != nil || !validID(reply.ID) {
		return errors.New("missing Docker container identity")
	}
	resp.Body = io.NopCloser(bytes.NewReader(b))
	p.mu.Lock()
	defer p.mu.Unlock()
	p.containers[reply.ID] = opened
	if err = p.save(); err != nil {
		delete(p.containers, reply.ID)
		return err
	}
	p.watch(reply.ID)
	return nil
}

// Container names can move. Resolve them through the guest, but only trust
// the scoped mount records stored in the host's private profile.
func (p *proxy) resolve(ctx context.Context, name string) string {
	if validID(name) {
		return name
	}
	req, err := http.NewRequestWithContext(ctx, "GET", "http://docker/containers/"+name+"/json", nil)
	if err != nil {
		return ""
	}
	resp, err := p.transport.RoundTrip(req)
	if err != nil {
		return ""
	}
	defer resp.Body.Close()
	var info struct{ ID string }
	if resp.StatusCode != 200 || json.NewDecoder(io.LimitReader(resp.Body, 4<<20)).Decode(&info) != nil {
		return ""
	}
	return info.ID
}

func (p *proxy) restore(ctx context.Context, id string) error {
	p.mu.Lock()
	defer p.mu.Unlock()
	if len(p.containers[id]) != 0 {
		p.watch(id)
	}
	for _, m := range p.containers[id] {
		if m.live() {
			continue
		}
		var grant sourceInfo
		if err := json.Unmarshal(m.Grant, &grant); err != nil {
			return err
		}
		allowed, err := p.automatic(grant.Source)
		if err != nil || !allowed {
			return errors.New("mount permissions changed; recreate the container")
		}
		if _, err := p.start(ctx, nil, m, grant.Source, grant.ReadOnly); err != nil {
			return err
		}
	}
	return nil
}

// Docker removes --rm and pruned containers without a DELETE request.
// Called with p.mu held for both new and restored containers.
func (p *proxy) watch(id string) {
	if p.watching[id] {
		return
	}
	p.watching[id] = true
	go p.waitRemoved(id)
}

func (p *proxy) waitRemoved(id string) {
	defer func() {
		p.mu.Lock()
		delete(p.watching, id)
		p.mu.Unlock()
	}()
	req, err := http.NewRequestWithContext(p.ctx, "POST", "http://docker/containers/"+id+"/wait?condition=removed", nil)
	if err != nil {
		return
	}
	resp, err := p.transport.RoundTrip(req)
	if err != nil {
		return
	}
	defer resp.Body.Close()
	var result struct{ StatusCode *int }
	if resp.StatusCode == 404 || (resp.StatusCode == 200 && json.NewDecoder(io.LimitReader(resp.Body, 16384)).Decode(&result) == nil && result.StatusCode != nil) {
		p.forget(id)
	}
}

func (p *proxy) forget(id string) {
	p.mu.Lock()
	defer p.mu.Unlock()
	ms := p.containers[id]
	if len(ms) == 0 {
		return
	}
	for _, m := range ms {
		m.close()
	}
	delete(p.containers, id)
	if err := p.save(); err != nil {
		fmt.Fprintln(os.Stderr, "remove saved project bind:", err)
	}
}

func (p *proxy) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	parts := strings.Split(strings.Trim(r.URL.Path, "/"), "/")
	if len(parts) > 0 && strings.HasPrefix(parts[0], "v") {
		parts = parts[1:]
	}
	forward := httputil.ReverseProxy{
		Transport:     p.transport,
		FlushInterval: -1,
		Rewrite: func(pr *httputil.ProxyRequest) {
			pr.Out.URL.Scheme = "http"
			pr.Out.URL.Host = "docker"
			pr.Out.Host = "docker"
		},
		ErrorHandler: func(w http.ResponseWriter, r *http.Request, err error) {
			http.Error(w, "Docker endpoint unavailable", http.StatusBadGateway)
		},
	}
	// GET /info is the last request in DockerSocketReadinessProbe. Let
	// Docker finish the entire probe before competing for guest CPU.
	if len(parts) == 1 && parts[0] == "info" && r.Method == "GET" {
		var ready bool
		forward.ModifyResponse = func(resp *http.Response) error {
			ready = resp.StatusCode == http.StatusOK
			return nil
		}
		forward.ServeHTTP(w, r)
		if ready {
			p.warmup.begin(p.prepareWorker)
		}
		return
	}
	reject := func(err error) {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusBadRequest)
		_ = json.NewEncoder(w).Encode(map[string]string{"message": err.Error()})
	}
	if len(parts) == 2 && parts[0] == "containers" && parts[1] == "create" && r.Method == "POST" {
		var opened []*mount
		defer func() {
			for _, m := range opened {
				m.close()
			}
		}()
		err := p.rewrite(r, func(source string, ro bool) (string, error) {
			if len(opened) >= 8 {
				return "", errors.New("at most eight project binds per container")
			}
			conn, ok := r.Context().Value(clientKey{}).(*net.UnixConn)
			if !ok {
				return "", errors.New("a local Docker client is required")
			}
			m := newMount()
			path, err := p.start(r.Context(), conn, m, source, ro)
			if err == nil {
				opened = append(opened, m)
			}
			return path, err
		})
		if err != nil {
			reject(err)
			return
		}
		if len(opened) > 0 {
			forward.ModifyResponse = func(resp *http.Response) error {
				if resp.StatusCode != http.StatusCreated {
					return nil
				}
				if err := p.remember(resp, opened); err != nil {
					return err
				}
				opened = nil
				return nil
			}
		}
	} else if len(parts) >= 2 && parts[0] == "containers" {
		if r.Method == "GET" && (len(parts) == 2 || len(parts) == 3) && parts[len(parts)-1] == "json" {
			p.mu.Lock()
			if len(p.containers) != 0 {
				forward.ModifyResponse = p.inspect
			}
			p.mu.Unlock()
		}
		remove := r.Method == "DELETE" && len(parts) == 2
		launch := r.Method == "POST" && len(parts) == 3 && (parts[2] == "start" || parts[2] == "restart")
		if remove || launch {
			p.mu.Lock()
			has := len(p.containers) > 0
			p.mu.Unlock()
			if has {
				id := p.resolve(r.Context(), parts[1])
				if remove {
					forward.ModifyResponse = func(resp *http.Response) error {
						if resp.StatusCode == http.StatusNoContent {
							p.forget(id)
						}
						return nil
					}
				} else if err := p.restore(r.Context(), id); err != nil {
					reject(err)
					return
				}
			}
		}
	}
	forward.ServeHTTP(w, r)
}

// Run owns the public socket only for the lifetime of this one QEMU session.
func Run(ctx context.Context, listen, backend string, shared []string, removable bool) error {
	exe, err := os.Executable()
	if err != nil {
		return err
	}
	home := os.Getenv("LIMA_HOME")
	if !filepath.IsAbs(home) || !filepath.IsAbs(listen) || !filepath.IsAbs(backend) || listen == backend {
		return errors.New("invalid project mount paths")
	}
	dialer := net.Dialer{Timeout: 5 * time.Second}
	p := &proxy{ctx: ctx, home: home, tools: filepath.Dir(exe), shared: shared, removable: removable, containers: map[string][]*mount{}, watching: map[string]bool{},
		transport: &http.Transport{DisableCompression: true, MaxIdleConnsPerHost: 16, IdleConnTimeout: 60 * time.Second,
			DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
				return dialer.DialContext(ctx, "unix", backend)
			}}}
	defer p.transport.CloseIdleConnections()
	if b, err := os.ReadFile(filepath.Join(home, "project-binds.json")); err == nil {
		if err = json.Unmarshal(b, &p.containers); err != nil {
			return err
		}
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: listen, Net: "unix"})
	if err != nil {
		return err
	}
	defer listener.Close()
	if err = os.Chmod(listen, 0600); err != nil {
		return err
	}
	server := http.Server{Handler: p, ReadHeaderTimeout: 15 * time.Second,
		BaseContext: func(net.Listener) context.Context { return ctx },
		ConnContext: func(ctx context.Context, c net.Conn) context.Context { return context.WithValue(ctx, clientKey{}, c) }}
	go func() { <-ctx.Done(); server.Close() }()
	err = server.Serve(listener)
	p.mu.Lock()
	defer p.mu.Unlock()
	for _, mounts := range p.containers {
		for _, m := range mounts {
			m.close()
		}
	}
	if errors.Is(err, http.ErrServerClosed) {
		return nil
	}
	return err
}
