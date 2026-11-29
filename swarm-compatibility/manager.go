package swarm

import (
	"context"
	"errors"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"time"

	"github.com/moby/swarmkit/v2/agent"
	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/identity"
	"github.com/moby/swarmkit/v2/manager/allocator/networkallocator"
	"github.com/moby/swarmkit/v2/node"
)

type localManager struct {
	node    *node.Node
	control api.ControlClient
	cancel  context.CancelFunc
	state   string
}

func startLocalManager(profile, startup context.Context, root string, engine *engineClient,
	cpus, memory int64) (*localManager, error) {
	state, err := os.MkdirTemp(root, "sw")
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithCancel(profile)
	started := false
	defer func() {
		if !started {
			cancel()
			os.RemoveAll(state)
		}
	}()
	host := "127.0.0.1"
	if len(filepath.Join(state, "c")) >= 104 {
		return nil, errors.New("Swarm local control socket path is too long")
	}
	config := &node.Config{
		Hostname:         "conjet-local",
		StateDir:         state,
		ListenControlAPI: filepath.Join(state, "c"),
		ListenRemoteAPI:  net.JoinHostPort(host, "0"),
		Executor: &nativeExecutor{engine: engine, name: "conjet-local",
			cpus: cpus, memory: memory, profile: identity.NewID(),
			dependencies: agent.NewDependencyManager(nil)},
		Availability:    api.NodeAvailabilityActive,
		NetworkProvider: networkallocator.InertProvider{},
	}
	n, err := node.New(config)
	if err != nil {
		return nil, err
	}
	if err := n.Start(ctx); err != nil {
		return nil, err
	}
	started = true
	manager := &localManager{node: n, state: state, cancel: cancel}
	ready := false
	defer func() {
		if !ready {
			_ = manager.stop()
		}
	}()
	wait, stop := context.WithTimeout(startup, 20*time.Second)
	defer stop()
	done := make(chan error, 1)
	go func() { done <- n.Err(ctx) }()
	select {
	case <-n.Ready():
	case err := <-done:
		return nil, fmt.Errorf("Swarm manager ended before registration: %v", err)
	case <-wait.Done():
		return nil, wait.Err()
	}
	for control := range n.ListenControlSocket(wait) {
		if control != nil {
			manager.control = api.NewControlClient(control)
			break
		}
	}
	if manager.control == nil || !taskID.MatchString(n.NodeID()) {
		return nil, errors.New("Swarm manager local control did not become available")
	}
	ready = true
	return manager, nil
}

func (m *localManager) stop() error {
	ctx, finish := context.WithTimeout(context.Background(), 10*time.Second)
	defer finish()
	err := m.node.Stop(ctx)
	m.cancel()
	if err != nil {
		return err
	}
	return os.RemoveAll(m.state)
}
