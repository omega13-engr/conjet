package swarm

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/moby/swarmkit/v2/api"
)

func TestManagerDiscardsStateOnlyOnLeave(t *testing.T) {
	ctx, finish := context.WithTimeout(context.Background(), 40*time.Second)
	defer finish()
	root, err := os.MkdirTemp(os.Getenv("TMPDIR"), "sm")
	if err != nil {
		t.Fatal(err)
	}
	defer os.RemoveAll(root)
	a := &adapter{profile: ctx, root: root, controlDir: root, cpus: 1, memory: 512 << 20}
	original, err := a.startNewManager(ctx, "127.0.0.1:0", "", "")
	if err != nil {
		t.Fatal(err)
	}
	stopped := false
	defer func() {
		if !stopped {
			_ = original.shutdown()
		}
	}()
	id := original.node.NodeID()
	address, err := original.node.RemoteAPIAddr()
	if err != nil {
		t.Fatal(err)
	}
	written, err := original.control.CreateConfig(ctx, &api.CreateConfigRequest{
		Spec: &api.ConfigSpec{Annotations: api.Annotations{Name: "owned-config"}, Data: []byte("persisted")},
	})
	if err != nil {
		t.Fatal(err)
	}
	configID := written.Config.ID
	if err := original.shutdown(); err != nil {
		t.Fatal(err)
	}
	stopped = true
	record := filepath.Join(root, "state", managerRecord)
	if _, err := os.Stat(record); err != nil {
		t.Fatal(err)
	}
	restored, err := a.resumeManager(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if err := restored.stop(); err != nil {
			t.Error(err)
		}
		if _, err := os.Stat(record); !errors.Is(err, os.ErrNotExist) {
			t.Error("state remained after explicit leave", err)
		}
	}()
	after, err := restored.node.RemoteAPIAddr()
	if err != nil || after != address || restored.node.NodeID() != id {
		t.Fatal("reopened manager did not retain its exact node and endpoint", err)
	}
	value, err := restored.control.GetConfig(ctx, &api.GetConfigRequest{ConfigID: configID})
	if err != nil || value.Config.ID != configID || string(value.Config.Spec.Data) != "persisted" {
		t.Fatal("the reopened manager lost its committed configuration", err)
	}
}
