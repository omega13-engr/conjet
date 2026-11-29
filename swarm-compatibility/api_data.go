package swarm

import (
	"net/http"
	"strings"

	types "github.com/moby/moby/api/types/swarm"
	"github.com/moby/moby/v2/daemon/cluster/convert"
	"github.com/moby/swarmkit/v2/api"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

func (a *adapter) listConfigs(w http.ResponseWriter, r *http.Request) error {
	if r.URL.RawQuery != "" {
		return status.Error(codes.InvalidArgument, "unsupported Swarm config filters")
	}
	manager, err := a.active()
	if err != nil {
		return err
	}
	result, err := manager.control.ListConfigs(r.Context(), &api.ListConfigsRequest{})
	if err != nil {
		return err
	}
	configs := make([]types.Config, 0, len(result.Configs))
	for _, config := range result.Configs {
		configs = append(configs, convert.ConfigFromGRPC(config))
	}
	writeJSON(w, http.StatusOK, configs)
	return nil
}

func (a *adapter) dataResource(w http.ResponseWriter, r *http.Request, kind, id string) error {
	manager, err := a.active()
	if err != nil {
		return err
	}
	ctx := r.Context()
	if r.Method == "POST" && id == "create" {
		switch kind {
		case "secrets":
			var request types.SecretSpec
			if err := decode(r, &request); err != nil {
				return err
			}
			if !validDiagnosticData(request.Annotations.Name, request.Data) {
				return status.Error(codes.InvalidArgument, "expected synthetic diagnostic secret bytes")
			}
			defer clear(request.Data)
			spec := convert.SecretSpecToGRPC(request)
			result, err := manager.control.CreateSecret(ctx, &api.CreateSecretRequest{Spec: &spec})
			if err != nil {
				return err
			}
			writeJSON(w, http.StatusCreated, map[string]string{"ID": result.Secret.ID})
		case "configs":
			var request types.ConfigSpec
			if err := decode(r, &request); err != nil {
				return err
			}
			if !validDiagnosticData(request.Annotations.Name, request.Data) {
				return status.Error(codes.InvalidArgument, "expected synthetic diagnostic config bytes")
			}
			spec := convert.ConfigSpecToGRPC(request)
			result, err := manager.control.CreateConfig(ctx, &api.CreateConfigRequest{Spec: &spec})
			if err != nil {
				return err
			}
			writeJSON(w, http.StatusCreated, map[string]string{"ID": result.Config.ID})
		}
		return nil
	}
	if !taskID.MatchString(id) {
		return status.Error(codes.InvalidArgument, "invalid Swarm resource ID")
	}
	switch {
	case r.Method == "GET" && kind == "secrets":
		result, err := manager.control.GetSecret(ctx, &api.GetSecretRequest{SecretID: id})
		if err != nil {
			return err
		}
		secret := result.Secret.Copy()
		secret.Spec.Data = nil
		writeJSON(w, http.StatusOK, convert.SecretFromGRPC(secret))
	case r.Method == "GET" && kind == "configs":
		result, err := manager.control.GetConfig(ctx, &api.GetConfigRequest{ConfigID: id})
		if err != nil {
			return err
		}
		writeJSON(w, http.StatusOK, convert.ConfigFromGRPC(result.Config))
	case r.Method == "DELETE" && kind == "secrets":
		if _, err := manager.control.RemoveSecret(ctx, &api.RemoveSecretRequest{SecretID: id}); err != nil {
			return err
		}
		w.WriteHeader(http.StatusNoContent)
	case r.Method == "DELETE" && kind == "configs":
		if _, err := manager.control.RemoveConfig(ctx, &api.RemoveConfigRequest{ConfigID: id}); err != nil {
			return err
		}
		w.WriteHeader(http.StatusNoContent)
	default:
		return status.Error(codes.Unimplemented, "unsupported diagnostic Swarm data operation")
	}
	return nil
}

func validDiagnosticData(name string, data []byte) bool {
	return strings.HasPrefix(name, "conjet-swarm-data-") && len(data) > 0 && len(data) <= 1024
}
