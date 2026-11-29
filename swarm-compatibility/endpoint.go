package swarm

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"time"
)

func RunProfile(shutdown context.Context, listener net.Listener, native, root string, cpus, memory int64) error {
	if listener.Addr().Network() != "unix" || cpus < 1 || cpus > 32 ||
		memory < 512<<20 || memory > 8192<<20 {
		return errors.New("wrong profile parameters for isolated native Swarm")
	}
	if err := privateState(root); err != nil {
		return err
	}
	engine, err := newEngineClient(native)
	if err != nil {
		return err
	}
	defer engine.http.CloseIdleConnections()
	a := &adapter{engine: engine, root: root, controlDir: filepath.Dir(listener.Addr().String()),
		cpus: cpus, memory: memory}
	return serveAdapter(shutdown, listener, a, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !a.dispatch(w, r) {
			http.NotFound(w, r)
		}
	}))
}

func privateState(root string) error {
	stat, err := os.Lstat(root)
	resolved, resolveErr := filepath.EvalSymlinks(root)
	if err != nil || resolveErr != nil || resolved != root || !stat.IsDir() || stat.Mode().Perm() != 0700 {
		return errors.New("Swarm state must be owned by a private profile")
	}
	return nil
}

func serveAdapter(shutdown context.Context, listener net.Listener, a *adapter, handler http.Handler) error {
	profile, cancel := context.WithCancel(context.WithoutCancel(shutdown))
	defer cancel()
	a.profile = profile
	if _, err := os.Lstat(filepath.Join(a.root, "state", managerRecord)); err == nil {
		if err := a.restore(shutdown); err != nil {
			return fmt.Errorf("restore Swarm profile: %w", err)
		}
	} else if !errors.Is(err, os.ErrNotExist) {
		return err
	}
	server := &http.Server{
		BaseContext:       func(net.Listener) context.Context { return profile },
		ReadHeaderTimeout: 3 * time.Second, MaxHeaderBytes: 16 << 10,
		Handler: handler,
	}
	stop := context.AfterFunc(shutdown, func() { _ = server.Close() })
	defer stop()
	err := server.Serve(listener)
	result := a.suspend()
	if errors.Is(err, http.ErrServerClosed) {
		return result
	}
	return errors.Join(err, result)
}
