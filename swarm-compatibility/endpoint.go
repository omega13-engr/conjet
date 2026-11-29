package swarm

import (
	"context"
	"errors"
	"net"
	"net/http"
	"os"
	"time"
)

func RunProfile(shutdown context.Context, listener net.Listener, native, root string, cpus, memory int64) error {
	if listener.Addr().Network() != "unix" || cpus < 1 || cpus > 32 ||
		memory < 512<<20 || memory > 8192<<20 {
		return errors.New("wrong profile parameters for isolated native Swarm")
	}
	stat, err := os.Lstat(root)
	if err != nil || !stat.IsDir() || stat.Mode().Perm()&0077 != 0 {
		return errors.New("Swarm state must be owned by a private profile")
	}
	engine, err := newEngineClient(native)
	if err != nil {
		return err
	}
	defer engine.http.CloseIdleConnections()
	profile, cancel := context.WithCancel(context.WithoutCancel(shutdown))
	defer cancel()
	adapter := &adapter{profile: profile, engine: engine, root: root, cpus: cpus, memory: memory}
	server := &http.Server{
		BaseContext:       func(net.Listener) context.Context { return profile },
		ReadHeaderTimeout: 3 * time.Second, MaxHeaderBytes: 16 << 10,
		Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if !adapter.dispatch(w, r) {
				http.NotFound(w, r)
			}
		}),
	}
	stop := context.AfterFunc(shutdown, func() { _ = server.Close() })
	defer stop()
	err = server.Serve(listener)
	result := adapter.stop()
	if errors.Is(err, http.ErrServerClosed) {
		return result
	}
	return errors.Join(err, result)
}
