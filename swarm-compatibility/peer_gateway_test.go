package swarm

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestPeerGatewayOwnsWorkloadAndReapsIt(t *testing.T) {
	root, err := os.MkdirTemp("", "cjgw")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(root)
	root, err = filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	endpoint := filepath.Join(root, "docker.sock")
	socket, err := net.Listen("unix", endpoint)
	if err != nil {
		t.Fatal(err)
	}
	defer socket.Close()
	leases := filepath.Join(root, "leases.json")
	var model peerGatewayConfig
	model.Image = "neutral-fixture:owned"
	for index := range model.Peers {
		lease := &model.Peers[index]
		lease.Name = fmt.Sprintf("owned-%d", index)
		lease.Address = netip.MustParseAddr(fmt.Sprintf("10.247.15.%d", 11+index))
		lease.Lease = fmt.Sprintf("%064x", 1+index)
		lease.Management = fmt.Sprintf("%064x", 4+index)
	}
	contents, err := json.Marshal(model)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(leases, contents, 0600); err != nil {
		t.Fatal(err)
	}
	workload, overlay := strings.Repeat("b", 25), strings.Repeat("a", 25)
	nativeID := strings.Repeat("c", 64)
	var mu sync.Mutex
	var events []string
	mock := &http.Server{Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		events = append(events, r.Method+" "+r.URL.RequestURI())
		switch r.URL.Path {
		case peerVersion + "/conjet/swarm/overlay/4097":
			if r.Method == "POST" {
				var plan struct {
					Subnet  string
					Members []map[string]string
				}
				if err := json.NewDecoder(r.Body).Decode(&plan); err != nil || plan.Subnet != "10.246.23.0/24" ||
					len(plan.Members) != 3 || plan.Members[2]["gateway"] != "10.246.23.252" {
					t.Errorf("wrong native member allocations: %+v %v", plan, err)
				}
				w.WriteHeader(http.StatusCreated)
			} else {
				w.WriteHeader(http.StatusNoContent)
			}
		case peerVersion + "/containers/create":
			var captured struct {
				Labels     map[string]string
				HostConfig struct {
					NetworkMode string
					AutoRemove  bool
				}
				NetworkingConfig struct {
					EndpointsConfig map[string]struct{ IPAMConfig map[string]string }
				}
			}
			destination := "cjov-" + overlay + "-1"
			if err := json.NewDecoder(r.Body).Decode(&captured); err != nil ||
				!captured.HostConfig.AutoRemove || captured.HostConfig.NetworkMode != destination ||
				captured.Labels[peerLabel] != model.Peers[1].Name ||
				captured.NetworkingConfig.EndpointsConfig[destination].IPAMConfig["IPv4Address"] != "10.246.23.3" {
				t.Errorf("wrong routed native workload: %+v %v", captured, err)
			}
			writeJSON(w, http.StatusCreated, map[string]string{"Id": nativeID})
		case peerVersion + "/containers/" + nativeID + "/json":
			writeJSON(w, http.StatusOK, map[string]string{"Id": nativeID})
		case peerVersion + "/containers/" + nativeID:
			if r.Method != "DELETE" || r.URL.RawQuery != "force=true" {
				t.Error("unexpected container mutation")
			}
			w.WriteHeader(http.StatusNoContent)
		default:
			t.Errorf("unexpected request at native engine: %s", r.URL.Path)
			w.WriteHeader(http.StatusBadRequest)
		}
	})}
	defer mock.Close()
	go func() { _ = mock.Serve(socket) }()

	listener, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	ready := make(chan uint16, 1)
	ended := make(chan error, 1)
	go func() {
		ended <- RunPeerGateway(ctx, listener, endpoint, leases, func(port uint16) error {
			ready <- port
			return nil
		})
	}()
	var port uint16
	select {
	case port = <-ready:
	case err := <-ended:
		t.Fatalf("gateway exited before ready: %v", err)
	case <-time.After(3 * time.Second):
		t.Fatal("gateway failed to become ready")
	}
	call := func(node int, method, route string, data any, expected int) {
		t.Helper()
		var payload []byte
		if data != nil {
			payload, err = json.Marshal(data)
			if err != nil {
				t.Fatal(err)
			}
		}
		req, err := http.NewRequest(method, fmt.Sprintf("http://127.0.0.1:%d%s%s", port, peerVersion, route), bytes.NewReader(payload))
		if err != nil {
			t.Fatal(err)
		}
		if node >= 0 {
			req.Header.Set("Authorization", "Bearer "+model.Peers[node].Lease)
		}
		client := &http.Client{Timeout: 3 * time.Second}
		reply, err := client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		defer reply.Body.Close()
		_, _ = io.Copy(io.Discard, reply.Body)
		if reply.StatusCode != expected {
			t.Errorf("%s: received %d, expected %d", route, reply.StatusCode, expected)
		}
	}
	plan := map[string]any{"Vni": 4097, "Subnet": "10.246.23.0/24", "Name": "owned-overlay"}
	createOverlay := "/conjet/overlay/networks/" + overlay
	call(-1, "POST", createOverlay, plan, http.StatusUnauthorized)
	call(1, "POST", createOverlay, plan, http.StatusForbidden)
	call(0, "POST", createOverlay, plan, http.StatusCreated)
	job := map[string]any{"Image": model.Image, "Labels": map[string]string{
		taskLabel: workload, profileLabel: overlay, overlayLabel: overlay, overlayAddress: "10.246.23.3", overlayService: "owned-vip",
	}, "HostConfig": map[string]string{"NetworkMode": "none"}}
	createTask := "/containers/create?name=conjet-task-" + workload
	job["HostConfig"] = map[string]any{"Privileged": true}
	call(1, "POST", createTask, job, http.StatusBadRequest)
	job["HostConfig"] = map[string]string{"NetworkMode": "none"}
	call(1, "POST", createTask, job, http.StatusCreated)
	call(2, "GET", "/containers/"+nativeID+"/json", nil, http.StatusNotFound)
	call(1, "GET", "/containers/"+nativeID+"/json", nil, http.StatusOK)
	cancel()
	select {
	case err := <-ended:
		if err != nil {
			t.Fatal(err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("gateway did not tear down")
	}
	mu.Lock()
	defer mu.Unlock()
	if len(events) != 5 || events[3] != "DELETE "+peerVersion+"/containers/"+nativeID+"?force=true" ||
		events[4] != "DELETE "+peerVersion+"/conjet/swarm/overlay/4097" {
		t.Errorf("unexpected forwarded or cleanup requests: %v", events)
	}
}
