package project

import (
	"context"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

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
