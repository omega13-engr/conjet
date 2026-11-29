package swarm

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/moby/swarmkit/v2/api"
)

func TestActualSwarmKitManagerRegistersAndStops(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 25*time.Second)
	defer cancel()
	root, err := os.MkdirTemp(os.Getenv("TMPDIR"), "st")
	if err != nil {
		t.Fatal(err)
	}
	defer os.Remove(root)
	a := &adapter{profile: ctx, root: root, controlDir: root, cpus: 4, memory: 4 << 30}
	manager, err := a.startNewManager(ctx, "127.0.0.1:0", "", "")
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := manager.stop(); err != nil {
			t.Errorf("stop owned manager: %v", err)
		}
		if _, err := os.Stat(manager.state); !errors.Is(err, os.ErrNotExist) {
			t.Errorf("owned manager still has state: %v", err)
		}
	}()
	id := manager.node.NodeID()
	result, err := manager.control.GetNode(ctx, &api.GetNodeRequest{NodeID: id})
	if err != nil {
		t.Fatal(err)
	}
	node := result.Node
	if node.ID != id || node.Role != api.NodeRoleManager || node.Status.State != api.NodeStatus_READY ||
		node.Description.Platform.OS != "linux" || node.Description.Resources.MemoryBytes != 4<<30 {
		t.Fatalf("manager did not register an assigned native node: %v", node)
	}
}
