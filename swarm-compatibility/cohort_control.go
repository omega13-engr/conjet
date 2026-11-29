package swarm

import (
	"context"
	"errors"
	"net/http"
	"net/netip"
	"strconv"
	"time"

	"github.com/moby/swarmkit/v2/api"
)

const overlayVNI = "com.docker.network.driver.overlay.vxlanid_list"

func (a *adapter) realizeOverlay(ctx context.Context, m *localManager, id string) error {
	if !a.coordinate {
		return nil
	}
	for {
		reply, err := m.control.GetNetwork(ctx, &api.GetNetworkRequest{NetworkID: id})
		if err != nil {
			return err
		}
		if n := reply.Network; n != nil && n.DriverState != nil && n.IPAM != nil && len(n.IPAM.Configs) == 1 {
			identifier, err := strconv.ParseUint(n.DriverState.Options[overlayVNI], 10, 24)
			if err != nil || identifier < 4096 {
				return errors.New("Swarm allocator did not publish an owned VXLAN VNI")
			}
			data := map[string]any{"Vni": identifier, "Subnet": n.IPAM.Configs[0].Subnet, "Name": n.Spec.Annotations.Name}
			return a.engine.call(ctx, "POST", "/conjet/overlay/networks/"+id, data, nil, http.StatusCreated)
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(40 * time.Millisecond):
		}
	}
}

func (a *adapter) realizeService(ctx context.Context, m *localManager, id string, spec *api.ServiceSpec) error {
	if !a.coordinate || len(spec.Endpoint.Ports) != 1 || len(spec.Task.Networks) != 1 {
		return nil
	}
	overlay := spec.Task.Networks[0].Target
	endpoint := spec.Endpoint.Ports[0]
	replicas := spec.GetReplicated()
	if replicas == nil || replicas.Replicas == 0 || replicas.Replicas > 8 {
		return errors.New("private overlay requires bounded replicas")
	}
	for {
		service, err := m.control.GetService(ctx, &api.GetServiceRequest{ServiceID: id})
		if err != nil {
			return err
		}
		var vip string
		if service.Service.Endpoint != nil {
			for _, allocation := range service.Service.Endpoint.VirtualIPs {
				if allocation.NetworkID == overlay {
					prefix, err := netip.ParsePrefix(allocation.Addr)
					if err == nil {
						vip = prefix.Addr().String()
					}
				}
			}
		}
		tasks, err := m.control.ListTasks(ctx, &api.ListTasksRequest{
			Filters: &api.ListTasksRequest_Filters{ServiceIDs: []string{id}},
		})
		if err != nil {
			return err
		}
		targets := make([]string, 0, replicas.Replicas)
		for _, task := range tasks.Tasks {
			if task.Status.State != api.TaskStateRunning || task.DesiredState != api.TaskStateRunning {
				continue
			}
			for _, attachment := range task.Networks {
				if attachment.Network != nil && attachment.Network.ID == overlay && len(attachment.Addresses) == 1 {
					address, err := netip.ParsePrefix(attachment.Addresses[0])
					if err == nil {
						targets = append(targets, address.Addr().String())
					}
				}
			}
		}
		if vip != "" && uint64(len(targets)) == replicas.Replicas {
			data := map[string]any{
				"Network": overlay, "Name": spec.Annotations.Name, "VIP": vip, "Backends": targets,
				"TargetPort": endpoint.TargetPort, "PublishedPort": endpoint.PublishedPort,
			}
			return a.engine.call(ctx, "POST", "/conjet/overlay/services/"+id, data, nil, http.StatusCreated)
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(100 * time.Millisecond):
		}
	}
}
