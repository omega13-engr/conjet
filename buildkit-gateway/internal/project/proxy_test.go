package project

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"testing/synctest"
	"time"
)

func TestFirstMountRacesPreparation(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 2*time.Second)
	defer cancel()
	var w warmup
	var starts atomic.Int32
	ready := make(chan struct{})
	start := func() {
		starts.Add(1)
		select {
		case <-ready:
		case <-ctx.Done():
		}
	}
	var probes sync.WaitGroup
	for range 16 {
		probes.Go(func() { w.begin(start) })
	}
	probes.Wait()
	aborted, abort := context.WithCancel(ctx)
	abort()
	if err := w.claim(aborted); !errors.Is(err, context.Canceled) {
		t.Fatalf("cancelled mount returned %v", err)
	}
	close(ready)
	if err := w.claim(ctx); err != nil || starts.Load() != 1 {
		t.Fatalf("first mount: %v, prepared %d times", err, starts.Load())
	}
}

func TestMountBeforeProbeStaysOnDemand(t *testing.T) {
	var w warmup
	if err := w.claim(t.Context()); err != nil {
		t.Fatal(err)
	}
	w.begin(func() {})
	if w.done != nil {
		t.Fatal("a second worker started after a mount claimed setup")
	}
}

func TestIdleWorkerExpiresOnlyOnCurrentTimer(t *testing.T) {
	synctest.Test(t, func(t *testing.T) {
		ctx, cancel := context.WithCancel(t.Context())
		defer cancel()
		ack, control := io.Pipe()
		slot := port{cancel: cancel, ack: ack, control: control}
		slot.Lock()
		slot.retireAfter(time.Second)
		// Simulate an old callback already queued when a new lease finishes.
		slot.retireAfter(2 * time.Second)
		slot.Unlock()
		time.Sleep(time.Second)
		synctest.Wait()
		if ctx.Err() != nil {
			t.Fatal("a stale timer stopped the new worker")
		}
		time.Sleep(time.Second)
		synctest.Wait()
		if ctx.Err() == nil || slot.cancel != nil {
			t.Fatal("idle worker was not retired")
		}
	})
}

func TestPreparationRequiresConnectedForwardAndNeverGrantsAccess(t *testing.T) {
	ctx, cancel := context.WithTimeout(t.Context(), 2*time.Second)
	defer cancel()
	// A macOS Unix socket path may not exceed 103 bytes.
	home, err := os.MkdirTemp("", "qb")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(home)
	p := proxy{ctx: ctx, home: home}
	path := filepath.Join(home, "q.sock")
	transport := p.dockerTransport(path)
	defer transport.CloseIdleConnections()
	if conn, err := transport.DialContext(ctx, "", ""); err == nil {
		conn.Close()
		t.Fatal("unexpected connection without a private forward")
	}
	if p.warmup.done != nil {
		t.Fatal("failed dial triggered preparation")
	}
	listener, err := net.Listen("unix", path)
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	conn, err := transport.DialContext(ctx, "", "")
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if p.warmup.done == nil {
		t.Fatal("private forward did not trigger preparation")
	}
	// No virtio port exists. The normal on-demand transfer must remain available.
	if err := p.warmup.claim(ctx); err != nil || p.ready || len(p.containers) != 0 {
		t.Fatalf("unexpected grants or upload: %v", err)
	}
}

func TestUploadUsesOnlyTheSelectedTransport(t *testing.T) {
	const payload = "test helper"
	var control strings.Builder
	if err := uploadHelper(&control, nil, strings.NewReader(payload)); err != nil || control.String() != payload {
		t.Fatalf("management stream upload: %v", err)
	}
	for _, marker := range []string{"B", "R"} {
		control.Reset()
		host, guest := net.Pipe()
		deadline := time.Now().Add(2 * time.Second)
		host.SetDeadline(deadline)
		guest.SetDeadline(deadline)
		received := make(chan string, 1)
		go func() {
			defer guest.Close()
			io.WriteString(guest, marker)
			data, _ := io.ReadAll(guest)
			received <- string(data)
		}()
		err := uploadHelper(&control, host, strings.NewReader(payload))
		host.Close()
		raw := <-received
		if control.Len() != 0 {
			t.Fatal("helper leaked onto the control stream")
		}
		if marker == "B" {
			if err != nil || raw != payload {
				t.Fatalf("private upload: %v, got %q", err, raw)
			}
		} else if err == nil || raw != "" {
			t.Fatal("unexpected marker allowed an upload")
		}
	}
}

func TestAutomaticRemovalClosesOnlyMatchingLease(t *testing.T) {
	id := strings.Repeat("a", 64)
	other := strings.Repeat("b", 64)
	removed := make(chan struct{})
	docker := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != "POST" || r.URL.RequestURI() != "/containers/"+id+"/wait?condition=removed" {
			t.Errorf("unexpected request %s %s", r.Method, r.URL)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		select {
		case <-removed:
			io.WriteString(w, `{"StatusCode":0}`)
		case <-r.Context().Done():
		}
	}))
	defer docker.Close()
	ctx, cancel := context.WithTimeout(t.Context(), 3*time.Second)
	defer cancel()
	transport := &http.Transport{
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			return (&net.Dialer{}).DialContext(ctx, "tcp", docker.Listener.Addr().String())
		},
	}
	defer transport.CloseIdleConnections()
	p := proxy{ctx: ctx, home: t.TempDir(), transport: transport, watching: map[string]bool{},
		containers: map[string][]*mount{other: {{ID: "untouched"}}}}
	lease, release := context.WithCancel(ctx)
	defer release()
	reply := `{"Id":"` + id + `"}`
	resp := &http.Response{StatusCode: http.StatusCreated, Body: io.NopCloser(strings.NewReader(reply))}
	if err := p.remember(resp, []*mount{{ID: "active", cancel: release, done: lease.Done()}}); err != nil {
		t.Fatal(err)
	}
	if body, err := io.ReadAll(resp.Body); err != nil || string(body) != reply {
		t.Fatalf("create response changed: %s, %v", body, err)
	}
	state := filepath.Join(p.home, "project-binds.json")
	if stat, err := os.Stat(state); err != nil || stat.Mode().Perm() != 0600 {
		t.Fatalf("missing or non-private state: %v, %v", stat, err)
	}
	close(removed)
	<-lease.Done()
	p.mu.Lock()
	defer p.mu.Unlock()
	if ctx.Err() != nil || len(p.containers) != 1 || p.containers[other] == nil {
		t.Fatal("removal did not release exactly the expected lease")
	}
	data, err := os.ReadFile(state)
	var saved map[string][]*mount
	if err != nil || json.Unmarshal(data, &saved) != nil || len(saved) != 1 || saved[other] == nil {
		t.Fatal("unexpected persisted leases")
	}
}
