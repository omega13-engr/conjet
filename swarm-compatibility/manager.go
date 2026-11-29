package swarm

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/netip"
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

const managerRecord = "owner.json"

type managerIdentity struct {
	Address string
	NodeID  string
}

func validControlAddress(value string) bool {
	address, err := netip.ParseAddrPort(value)
	return err == nil && address.Addr() == netip.AddrFrom4([4]byte{127, 0, 0, 1}) && address.Port() >= 1024
}

func startManager(profile, startup context.Context, root, controlDir string, engine *engineClient,
	cpus, memory int64, listenAddress, joinAddress, joinToken string) (*localManager, error) {
	state := filepath.Join(root, "state")
	if err := os.Mkdir(state, 0700); err != nil {
		return nil, err
	}
	manager, err := launchManager(profile, startup, controlDir, state, engine, cpus, memory,
		listenAddress, joinAddress, joinToken)
	if err != nil {
		return nil, errors.Join(err, os.RemoveAll(state))
	}
	var address string
	if manager.control != nil {
		address, err = manager.node.RemoteAPIAddr()
		if err == nil && !validControlAddress(address) {
			err = errors.New("Swarm opened an invalid control endpoint")
		}
	}
	if err == nil {
		record := managerIdentity{Address: address, NodeID: manager.node.NodeID()}
		err = writeManagerIdentity(state, record)
	}
	if err != nil {
		return nil, errors.Join(err, manager.stop())
	}
	return manager, nil
}

func resumeManager(profile, startup context.Context, root, controlDir string, engine *engineClient,
	cpus, memory int64) (*localManager, error) {
	state := filepath.Join(root, "state")
	info, err := os.Lstat(state)
	if err != nil {
		return nil, err
	}
	if !info.IsDir() || info.Mode().Perm() != 0700 {
		return nil, errors.New("Swarm manager state is not private")
	}
	var identity managerIdentity
	recordPath := filepath.Join(state, managerRecord)
	file, err := os.Lstat(recordPath)
	if err != nil {
		return nil, err
	}
	if !file.Mode().IsRegular() || file.Mode().Perm() != 0600 || file.Size() > 512 {
		return nil, errors.New("invalid persisted Swarm identity file")
	}
	record, err := os.ReadFile(recordPath)
	if err != nil {
		return nil, err
	}
	if json.Unmarshal(record, &identity) != nil || !taskID.MatchString(identity.NodeID) ||
		(identity.Address != "" && !validControlAddress(identity.Address)) {
		return nil, errors.New("invalid persisted Swarm identity")
	}
	manager, err := launchManager(profile, startup, controlDir, state, engine, cpus, memory,
		identity.Address, "", "")
	if err != nil {
		return nil, err
	}
	if manager.node.NodeID() != identity.NodeID || (manager.control == nil) != (identity.Address == "") {
		return nil, errors.Join(errors.New("persisted Swarm node changed identity"), manager.shutdown())
	}
	return manager, nil
}

func writeManagerIdentity(state string, identity managerIdentity) error {
	record, err := json.Marshal(identity)
	if err != nil {
		return err
	}
	temp, err := os.CreateTemp(state, ".owner-")
	if err != nil {
		return err
	}
	defer os.Remove(temp.Name())
	_, err = temp.Write(record)
	if err == nil {
		err = temp.Sync()
	}
	err = errors.Join(err, temp.Close())
	if err != nil {
		return err
	}
	if err := os.Rename(temp.Name(), filepath.Join(state, managerRecord)); err != nil {
		return err
	}
	directory, err := os.Open(state)
	if err != nil {
		return err
	}
	return errors.Join(directory.Sync(), directory.Close())
}

func launchManager(profile, startup context.Context, controlDir, state string, engine *engineClient,
	cpus, memory int64, address, joinAddress, joinToken string) (*localManager, error) {
	controlPath := filepath.Join(controlDir, "ctl")
	ctx, cancel := context.WithCancel(profile)
	started := false
	defer func() {
		if !started {
			cancel()
		}
	}()
	if len(controlPath) >= 104 {
		return nil, errors.New("Swarm local control socket path is too long")
	}
	config := &node.Config{
		Hostname:         "conjet-local",
		StateDir:         state,
		ListenControlAPI: controlPath,
		ListenRemoteAPI:  address,
		JoinAddr:         joinAddress,
		JoinToken:        joinToken,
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
			_ = manager.shutdown()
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
	if n.Manager() != nil {
		for control := range n.ListenControlSocket(wait) {
			if control != nil {
				manager.control = api.NewControlClient(control)
				break
			}
		}
		if manager.control == nil {
			return nil, errors.New("Swarm manager local control did not become available")
		}
	}
	if !taskID.MatchString(n.NodeID()) {
		return nil, errors.New("Swarm node has no registered identity")
	}
	ready = true
	return manager, nil
}

func (m *localManager) stop() error {
	if err := m.shutdown(); err != nil {
		return err
	}
	return os.RemoveAll(m.state)
}

func (m *localManager) shutdown() error {
	ctx, finish := context.WithTimeout(context.Background(), 3*time.Second)
	defer finish()
	err := m.node.Stop(ctx)
	m.cancel()
	return err
}
