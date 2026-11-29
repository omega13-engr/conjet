package swarm

import (
	"context"
	"errors"
	"net"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/moby/swarmkit/v2/agent"
	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/manager/allocator/networkallocator"
	"github.com/moby/swarmkit/v2/node"
)

func TestPinnedSwarmKitKeepsQuorumAfterLeaderStops(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 50*time.Second)
	defer cancel()
	root, err := os.MkdirTemp(os.Getenv("TMPDIR"), "sq")
	if err != nil {
		t.Fatal(err)
	}
	type manager struct {
		node    *node.Node
		control api.ControlClient
		stopped bool
		config  *node.Config
		remote  string
	}
	var managers []*manager
	defer func() {
		stop, end := context.WithTimeout(context.Background(), 10*time.Second)
		defer end()
		for _, n := range managers {
			if n.stopped {
				continue
			}
			if err := n.node.Stop(stop); err != nil {
				t.Errorf("stop test manager: %v", err)
				return
			}
		}
		if err := os.RemoveAll(root); err != nil {
			t.Errorf("remove reaped test manager data: %v", err)
		}
	}()
	start := func(config *node.Config) *manager {
		machine, err := node.New(config)
		if err != nil {
			t.Fatal(err)
		}
		if err := machine.Start(ctx); err != nil {
			t.Fatal(err)
		}
		record := &manager{node: machine, config: config}
		managers = append(managers, record)
		select {
		case <-machine.Ready():
		case <-ctx.Done():
			t.Fatalf("owned manager %s never registered", config.Hostname)
		}
		wait, done := context.WithTimeout(ctx, 5*time.Second)
		defer done()
		for socket := range machine.ListenControlSocket(wait) {
			if socket != nil {
				record.control = api.NewControlClient(socket)
				record.remote, err = machine.RemoteAPIAddr()
				if err != nil {
					t.Fatal("owned manager did not publish its TLS listener")
				}
				return record
			}
		}
		t.Fatalf("owned manager %s never exposed control", config.Hostname)
		return nil
	}
	boot := func(name, joinAddr, token string) *manager {
		config := &node.Config{
			Hostname:         name,
			StateDir:         filepath.Join(root, name),
			ListenControlAPI: filepath.Join(root, name, "c"),
			ListenRemoteAPI:  "127.0.0.1:0",
			JoinAddr:         joinAddr,
			JoinToken:        token,
			Availability:     api.NodeAvailabilityActive,
			NetworkProvider:  networkallocator.InertProvider{},
			Executor: &nativeExecutor{name: name, memory: 512 << 20, cpus: 1,
				profile: name, dependencies: agent.NewDependencyManager(nil)},
		}
		return start(config)
	}
	first := boot("a", "", "")
	cluster, err := first.control.ListClusters(ctx, &api.ListClustersRequest{})
	if err != nil || cluster == nil || len(cluster.Clusters) != 1 {
		t.Fatal("the owned cluster was not created")
	}
	token := cluster.Clusters[0].RootCA.JoinTokens.Manager
	bind, err := first.node.RemoteAPIAddr()
	host, port, split := net.SplitHostPort(bind)
	if err != nil || split != nil || host != "127.0.0.1" || port == "0" || len(token) == 0 {
		t.Fatal("the test manager did not publish a verified private TLS listener")
	}
	boot("b", bind, token)
	boot("c", bind, token)
	find := func(controller api.ControlClient) (string, error) {
		view, err := controller.ListNodes(ctx, &api.ListNodesRequest{})
		if err != nil || view == nil || len(view.Nodes) != 3 {
			return "", errors.New("three real cluster members did not become visible")
		}
		var leader string
		for _, member := range view.Nodes {
			if member.Role != api.NodeRoleManager || member.ManagerStatus == nil ||
				member.Status.State != api.NodeStatus_READY {
				return "", errors.New("cluster member was not a registered manager")
			}
			if member.ManagerStatus.Leader {
				leader = member.ID
			}
		}
		return leader, nil
	}
	leader, err := find(first.control)
	if err != nil || leader == "" {
		t.Fatal("the three managers did not elect a leader")
	}
	firstConfig, err := first.control.CreateConfig(ctx, &api.CreateConfigRequest{
		Spec: &api.ConfigSpec{Annotations: api.Annotations{Name: "before-leader-loss"}, Data: []byte("before")},
	})
	if err != nil {
		t.Fatal(err)
	}
	var survivors []*manager
	for _, member := range managers {
		if member.node.NodeID() == leader {
			stop, finish := context.WithTimeout(ctx, 5*time.Second)
			err := member.node.Stop(stop)
			finish()
			if err != nil {
				t.Fatal(err)
			}
			member.stopped = true
		} else {
			survivors = append(survivors, member)
		}
	}
	if len(survivors) != 2 {
		t.Fatal("the fixture did not stop exactly the elected leader")
	}
	var after *api.Config
	for after == nil {
		attempt, finish := context.WithTimeout(ctx, 750*time.Millisecond)
		created, err := survivors[0].control.CreateConfig(attempt, &api.CreateConfigRequest{
			Spec: &api.ConfigSpec{Annotations: api.Annotations{Name: "after-leader-loss"}, Data: []byte("after")},
		})
		finish()
		if err == nil {
			after = created.Config
			break
		}
		select {
		case <-ctx.Done():
			t.Fatal("the two surviving managers never restored writable quorum")
		case <-time.After(150 * time.Millisecond):
		}
	}
	for _, manager := range survivors {
		for _, config := range []*api.Config{firstConfig.Config, after} {
			read, err := manager.control.GetConfig(ctx, &api.GetConfigRequest{ConfigID: config.ID})
			if err != nil || read == nil || read.Config == nil || read.Config.Meta.Version.Index != config.Meta.Version.Index ||
				string(read.Config.Spec.Data) != string(config.Spec.Data) {
				t.Fatal("surviving Raft managers disagree on a committed version")
			}
		}
	}
	left, offline := survivors[0], survivors[1]
	expectedReturn := offline.node.NodeID()
	stopSecond, finishSecond := context.WithTimeout(ctx, 5*time.Second)
	err = offline.node.Stop(stopSecond)
	finishSecond()
	if err != nil {
		t.Fatal("failed to stop the second manager")
	}
	offline.stopped = true

	const minorityName = "minority-must-not-acknowledge"
	attempt, finish := context.WithTimeout(ctx, 2*time.Second)
	uncommitted, err := left.control.CreateConfig(attempt, &api.CreateConfigRequest{
		Spec: &api.ConfigSpec{Annotations: api.Annotations{Name: minorityName}, Data: []byte("minority")},
	})
	finish()
	if err == nil || uncommitted != nil {
		t.Fatal("a single manager acknowledged a write without the majority")
	}

	restoredConfig := *offline.config
	restoredConfig.ListenRemoteAPI = offline.remote
	restoredConfig.AdvertiseRemoteAPI = offline.remote
	restoredConfig.JoinAddr = left.remote
	restoredConfig.JoinToken = ""
	restored := start(&restoredConfig)
	if restored.node.NodeID() != expectedReturn {
		t.Fatal("the restarted manager acquired a duplicate node identity")
	}
	// Successful writes and identical reads on the two recovered managers
	// distinguish actual replicated state from an API readiness response.
	finishConfig, err := restored.control.CreateConfig(ctx, &api.CreateConfigRequest{
		Spec: &api.ConfigSpec{Annotations: api.Annotations{Name: "after-recovering-quorum"}, Data: []byte("recovered")},
	})
	if err != nil {
		t.Fatal("restored managers could not commit a new record")
	}
	for _, manager := range []*manager{left, restored} {
		records, err := manager.control.ListConfigs(ctx, &api.ListConfigsRequest{
			Filters: &api.ListConfigsRequest_Filters{Names: []string{"after-recovering-quorum"}},
		})
		if err != nil || records == nil || len(records.Configs) != 1 ||
			records.Configs[0].ID != finishConfig.Config.ID ||
			string(records.Configs[0].Spec.Data) != "recovered" {
			t.Fatal("recovered Raft managers disagree or duplicated the new commit")
		}
	}
	t.Log("the three pinned managers re-elected a leader, refused a minority acknowledgment, recovered the same node ID, and agreed on one new commit")
}
