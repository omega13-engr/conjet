package swarm

import (
	"context"
	"errors"
	"net/http"
	"regexp"
	"time"

	networktypes "github.com/moby/moby/api/types/network"
	types "github.com/moby/moby/api/types/swarm"
	"github.com/moby/moby/v2/daemon/cluster/convert"
	"github.com/moby/swarmkit/v2/api"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

var networkName = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9_.-]{0,62}$`)

func (a *adapter) createOverlay(w http.ResponseWriter, r *http.Request) error {
	m, err := a.active()
	if err != nil {
		return err
	}
	var body networktypes.CreateRequest
	if err := decode(r, &body); err != nil {
		return err
	}
	if !networkName.MatchString(body.Name) || body.Driver != "overlay" || !body.Attachable ||
		body.Ingress || body.ConfigOnly || body.ConfigFrom != nil || body.EnableIPv6 != nil && *body.EnableIPv6 ||
		len(body.Options) != 0 || len(body.Labels) > 16 {
		return status.Error(codes.InvalidArgument, "expected a private attachable IPv4 overlay")
	}
	spec := convert.BasicNetworkCreateToGRPC(body)
	result, err := m.control.CreateNetwork(r.Context(), &api.CreateNetworkRequest{Spec: &spec})
	if err != nil {
		return err
	}
	if err := a.realizeOverlay(r.Context(), m, result.Network.ID); err != nil {
		cleanup, finish := context.WithTimeout(context.Background(), 4*time.Second)
		defer finish()
		_, removeErr := m.control.RemoveNetwork(cleanup, &api.RemoveNetworkRequest{NetworkID: result.Network.ID})
		return errors.Join(err, removeErr)
	}
	writeJSON(w, http.StatusCreated, map[string]string{"Id": result.Network.ID})
	return nil
}

func (a *adapter) overlayNetwork(w http.ResponseWriter, r *http.Request, id string) error {
	if !taskID.MatchString(id) || r.URL.RawQuery != "" {
		return status.Error(codes.InvalidArgument, "expected an owned overlay network ID")
	}
	m, err := a.active()
	if err != nil {
		return err
	}
	ctx := r.Context()
	switch r.Method {
	case http.MethodGet:
		result, err := m.control.GetNetwork(ctx, &api.GetNetworkRequest{NetworkID: id})
		if err != nil {
			return err
		}
		network, err := convert.NetworkInspectFromGRPC(*result.Network)
		if err != nil {
			return err
		}
		writeJSON(w, http.StatusOK, network)
	case http.MethodDelete:
		if _, err := m.control.RemoveNetwork(ctx, &api.RemoveNetworkRequest{NetworkID: id}); err != nil && status.Code(err) != codes.NotFound {
			return err
		}
		if a.coordinate {
			if err := a.engine.call(ctx, "DELETE", "/conjet/overlay/networks/"+id, nil, nil, http.StatusNoContent); err != nil {
				return err
			}
		}
		w.WriteHeader(http.StatusNoContent)
	default:
		return status.Error(codes.Unimplemented, "unsupported overlay operation")
	}
	return nil
}

func validateOverlayService(spec types.ServiceSpec) error {
	if spec.EndpointSpec == nil || spec.EndpointSpec.Mode != types.ResolutionModeVIP ||
		len(spec.TaskTemplate.Networks) != 1 ||
		!taskID.MatchString(spec.TaskTemplate.Networks[0].Target) ||
		len(spec.EndpointSpec.Ports) > 1 {
		return status.Error(codes.InvalidArgument, "expected one private overlay and VIP endpoint")
	}
	for _, binding := range spec.EndpointSpec.Ports {
		if binding.Protocol != "tcp" || binding.PublishMode != types.PortConfigPublishModeIngress ||
			binding.TargetPort < 1024 || binding.TargetPort > 65535 || binding.PublishedPort < 1024 || binding.PublishedPort > 65535 {
			return status.Error(codes.InvalidArgument, "expected a private TCP routing-mesh port")
		}
	}
	return nil
}
