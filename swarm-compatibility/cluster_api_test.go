package swarm

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/moby/moby/api/types/swarm"
)

func TestClusterAPIJoinsIndependentManagers(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 80*time.Second)
	defer cancel()
	root, err := os.MkdirTemp(os.Getenv("TMPDIR"), "sa")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(root)
	members := make([]*adapter, 3)
	for index, name := range []string{"a", "b", "c"} {
		state := filepath.Join(root, name)
		if err := os.Mkdir(state, 0700); err != nil {
			t.Fatal(err)
		}
		member := &adapter{profile: ctx, root: state, controlDir: state, cpus: 1, memory: 512 << 20}
		members[index] = member
		defer func() {
			if err := member.leave(true); err != nil {
				t.Error(err)
			}
		}()
	}
	call := func(member *adapter, method, route string, expected int, payload, target any) {
		t.Helper()
		body, err := json.Marshal(payload)
		if err != nil {
			t.Fatal(err)
		}
		request := httptest.NewRequestWithContext(ctx, method, route, bytes.NewReader(body))
		response := httptest.NewRecorder()
		if !member.dispatch(response, request) || response.Code != expected {
			t.Fatalf("%s %s returned HTTP %d", method, route, response.Code)
		}
		if target != nil {
			if err := json.Unmarshal(response.Body.Bytes(), target); err != nil {
				t.Fatal(err)
			}
		}
	}
	address := "127.0.0.1:0"
	config := map[string]string{"ListenAddr": address, "AdvertiseAddr": address}
	var first string
	call(members[0], "POST", "/swarm/init", 200, config, &first)
	var cluster struct {
		ID         string
		NodeAddr   string
		JoinTokens struct{ Manager string }
	}
	call(members[0], "GET", "/swarm", 200, nil, &cluster)
	for _, member := range members[1:] {
		call(member, "POST", "/swarm/join", 200, map[string]any{
			"ListenAddr": address, "AdvertiseAddr": address,
			"RemoteAddrs": []string{cluster.NodeAddr}, "JoinToken": cluster.JoinTokens.Manager,
		}, nil)
	}
	ids := map[string]bool{}
	for _, member := range members {
		active, err := member.active()
		if err != nil {
			t.Fatal(err)
		}
		ids[active.node.NodeID()] = true
	}
	if len(ids) != 3 || !ids[first] {
		t.Fatal("the API did not start three independent members")
	}
	var leaderID string
	for _, member := range members {
		var nodes []swarm.Node
		call(member, "GET", "/nodes", 200, nil, &nodes)
		if len(nodes) != 3 {
			t.Fatalf("expected three member identities, saw %d", len(nodes))
		}
		leaders := 0
		for _, node := range nodes {
			if !ids[node.ID] || node.Spec.Role != swarm.NodeRoleManager || node.ManagerStatus == nil {
				t.Fatal("unverified manager in the node response")
			}
			if node.ManagerStatus.Leader {
				leaders++
				if leaderID != "" && leaderID != node.ID {
					t.Fatal("members disagree on the elected leader")
				}
				leaderID = node.ID
			}
		}
		if leaders != 1 {
			t.Fatalf("expected one leader, got %d", leaders)
		}
	}

	var leader *adapter
	var majority []*adapter
	for _, member := range members {
		current, err := member.active()
		if err != nil {
			t.Fatal(err)
		}
		if current.node.NodeID() == leaderID {
			leader = member
		} else {
			majority = append(majority, member)
		}
	}
	if leader == nil || len(majority) != 2 {
		t.Fatal("could not identify the real leader and followers")
	}
	record := []byte("owned-cluster-config")
	var created struct{ ID string }
	call(leader, "POST", "/configs/create", http.StatusCreated, map[string]any{
		"Name": "conjet-swarm-data-quorum", "Data": base64.StdEncoding.EncodeToString(record),
	}, &created)
	if err := leader.suspend(); err != nil {
		t.Fatal(err)
	}

	// During an election the survivor may return unavailable. A successful
	// list must report an elected, different member before admitting writes.
	wait, cancelWait := context.WithTimeout(ctx, 30*time.Second)
	defer cancelWait()
	var successor string
	for successor == "" {
		if wait.Err() != nil {
			t.Fatal("remaining members did not elect a replacement")
		}
		attempt, cancelAttempt := context.WithTimeout(wait, time.Second)
		req := httptest.NewRequestWithContext(attempt, "GET", "/nodes", nil)
		response := httptest.NewRecorder()
		majority[0].dispatch(response, req)
		cancelAttempt()
		if response.Code == http.StatusOK {
			var nodes []swarm.Node
			if err := json.Unmarshal(response.Body.Bytes(), &nodes); err != nil {
				t.Fatal(err)
			}
			for _, node := range nodes {
				if node.ManagerStatus != nil && node.ManagerStatus.Leader && node.ID != leaderID {
					successor = node.ID
				}
			}
		}
		if successor == "" {
			time.Sleep(50 * time.Millisecond)
		}
	}
	var replacement struct{ ID string }
	call(majority[0], "POST", "/configs/create", http.StatusCreated, map[string]any{
		"Name": "conjet-swarm-data-after-failover", "Data": base64.StdEncoding.EncodeToString(record),
	}, &replacement)
	if created.ID == replacement.ID {
		t.Fatal("majority did not assign a distinct record")
	}
	if err := leader.restore(ctx); err != nil {
		t.Fatal(err)
	}
	reopened, err := leader.active()
	if err != nil || reopened.node.NodeID() != leaderID {
		t.Fatal("former leader did not recover its persisted node identity", err)
	}
	for _, member := range members {
		var records []swarm.Config
		call(member, "GET", "/configs", http.StatusOK, nil, &records)
		if len(records) != 2 {
			t.Fatalf("unexpected number of config records after recovery: %d", len(records))
		}
		found := make(map[string]string)
		for _, config := range records {
			found[config.ID] = config.Spec.Name
			if !bytes.Equal(config.Spec.Data, record) {
				t.Fatal("a recovered member returned different config data")
			}
		}
		if found[created.ID] != "conjet-swarm-data-quorum" ||
			found[replacement.ID] != "conjet-swarm-data-after-failover" {
			t.Fatal("a recovered member lost or duplicated committed ownership")
		}
	}
}
