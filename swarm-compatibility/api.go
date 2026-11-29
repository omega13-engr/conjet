package swarm

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"
	"sync"

	types "github.com/moby/moby/api/types/swarm"
	"github.com/moby/moby/v2/daemon/cluster/convert"
	"github.com/moby/swarmkit/v2/api"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

type adapter struct {
	profile context.Context
	engine  *engineClient
	root    string
	cpus    int64
	memory  int64

	mu      sync.Mutex
	manager *localManager
}

func (a *adapter) active() (*localManager, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.manager == nil {
		return nil, status.Error(codes.FailedPrecondition, "this engine is not a Swarm manager")
	}
	return a.manager, nil
}

func (a *adapter) stop() error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.manager == nil {
		return nil
	}
	if err := a.manager.stop(); err != nil {
		return err
	}
	a.manager = nil
	return nil
}

func (a *adapter) dispatch(w http.ResponseWriter, r *http.Request) bool {
	path := strings.TrimPrefix(r.URL.Path, "/v1.44")
	ctx := r.Context()
	var err error
	switch {
	case r.Method == "GET" && path == "/conjet/swarm-info":
		a.info(w)
	case r.Method == "POST" && path == "/swarm/init":
		err = a.init(w, r)
	case r.Method == "POST" && path == "/swarm/leave":
		if force := r.URL.Query().Get("force"); force != "1" && force != "true" {
			err = status.Error(codes.InvalidArgument, "a manager must leave with force")
		} else {
			err = a.stop()
			if err == nil {
				w.WriteHeader(http.StatusOK)
			}
		}
	case r.Method == "POST" && path == "/services/create":
		err = a.create(w, r)
	case r.Method == "GET" && strings.HasPrefix(path, "/nodes/"):
		id := strings.TrimPrefix(path, "/nodes/")
		if !taskID.MatchString(id) || r.URL.RawQuery != "" {
			err = status.Error(codes.InvalidArgument, "invalid Swarm node inspection")
		} else {
			err = a.inspectNode(ctx, w, id)
		}
	case r.Method == "GET" && path == "/tasks":
		err = a.listTasks(w, r)
	case strings.HasPrefix(path, "/secrets/") || strings.HasPrefix(path, "/configs/"):
		kind, id, _ := strings.Cut(strings.TrimPrefix(path, "/"), "/")
		err = a.dataResource(w, r, kind, id)
	case strings.HasPrefix(path, "/services/"):
		key, suffix, _ := strings.Cut(strings.TrimPrefix(path, "/services/"), "/")
		if !taskID.MatchString(key) {
			err = status.Error(codes.InvalidArgument, "invalid Swarm service ID")
		} else {
			err = a.service(ctx, w, r, key, suffix)
		}
	default:
		return false
	}
	if err != nil {
		code, message := toHTTP(err)
		writeJSON(w, code, map[string]string{"message": message})
	}
	return true
}

func (a *adapter) info(w http.ResponseWriter) {
	state := map[string]any{"LocalNodeState": "inactive", "ControlAvailable": false}
	if manager, err := a.active(); err == nil {
		state = map[string]any{"LocalNodeState": "active", "ControlAvailable": true,
			"NodeID": manager.node.NodeID(), "Nodes": 1, "Managers": 1}
	}
	writeJSON(w, http.StatusOK, state)
}

func (a *adapter) init(w http.ResponseWriter, r *http.Request) error {
	var request struct{ ListenAddr, AdvertiseAddr string }
	if err := decode(r, &request); err != nil {
		return err
	}
	if request.ListenAddr != "127.0.0.1:2377" || request.AdvertiseAddr != request.ListenAddr {
		return status.Error(codes.InvalidArgument, "diagnostic manager only accepts local loopback")
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.manager != nil {
		return status.Error(codes.FailedPrecondition, "Swarm manager already active")
	}
	m, err := startLocalManager(a.profile, r.Context(), a.root, a.engine, a.cpus, a.memory)
	if err != nil {
		return err
	}
	a.manager = m
	writeJSON(w, http.StatusOK, m.node.NodeID())
	return nil
}

func (a *adapter) inspectNode(ctx context.Context, w http.ResponseWriter, id string) error {
	manager, err := a.active()
	if err != nil {
		return err
	}
	result, err := manager.control.GetNode(ctx, &api.GetNodeRequest{NodeID: id})
	if err != nil {
		return err
	}
	writeJSON(w, http.StatusOK, convert.NodeFromGRPC(*result.Node))
	return nil
}

func (a *adapter) create(w http.ResponseWriter, r *http.Request) error {
	m, err := a.active()
	if err != nil {
		return err
	}
	spec, err := parseService(r)
	if err != nil {
		return err
	}
	result, err := m.control.CreateService(r.Context(), &api.CreateServiceRequest{Spec: spec})
	if err != nil {
		return err
	}
	writeJSON(w, http.StatusCreated, map[string]string{"ID": result.Service.ID})
	return nil
}

func (a *adapter) service(ctx context.Context, w http.ResponseWriter, r *http.Request, id, suffix string) error {
	m, err := a.active()
	if err != nil {
		return err
	}
	switch {
	case r.Method == "GET" && suffix == "":
		result, err := m.control.GetService(ctx, &api.GetServiceRequest{ServiceID: id})
		if err != nil {
			return err
		}
		service, err := convert.ServiceFromGRPC(*result.Service)
		if err != nil {
			return err
		}
		writeJSON(w, http.StatusOK, service)
	case r.Method == "DELETE" && suffix == "":
		if _, err := m.control.RemoveService(ctx, &api.RemoveServiceRequest{ServiceID: id}); err != nil {
			return err
		}
		w.WriteHeader(http.StatusOK)
	case r.Method == "POST" && suffix == "update":
		version, err := strconv.ParseUint(r.URL.Query().Get("version"), 10, 64)
		if err != nil {
			return status.Error(codes.InvalidArgument, "invalid service version")
		}
		spec, err := parseService(r)
		if err != nil {
			return err
		}
		_, err = m.control.UpdateService(ctx, &api.UpdateServiceRequest{
			ServiceID: id, ServiceVersion: &api.Version{Index: version}, Spec: spec,
		})
		if err != nil {
			return err
		}
		writeJSON(w, http.StatusOK, map[string]any{})
	default:
		return status.Error(codes.Unimplemented, "unsupported native Swarm service operation")
	}
	return nil
}

func (a *adapter) listTasks(w http.ResponseWriter, r *http.Request) error {
	m, err := a.active()
	if err != nil {
		return err
	}
	var filters struct {
		Service []string `json:"service"`
	}
	if raw := r.URL.Query().Get("filters"); raw != "" {
		decoder := json.NewDecoder(strings.NewReader(raw))
		decoder.DisallowUnknownFields()
		if decoder.Decode(&filters) != nil || decoder.Decode(new(any)) != io.EOF {
			return status.Error(codes.InvalidArgument, "invalid task filters")
		}
	}
	for _, id := range filters.Service {
		if !taskID.MatchString(id) {
			return status.Error(codes.InvalidArgument, "invalid service ID in task filters")
		}
	}
	result, err := m.control.ListTasks(r.Context(), &api.ListTasksRequest{
		Filters: &api.ListTasksRequest_Filters{ServiceIDs: filters.Service},
	})
	if err != nil {
		return err
	}
	tasks := make([]types.Task, 0, len(result.Tasks))
	for _, task := range result.Tasks {
		converted, err := convert.TaskFromGRPC(*task)
		if err != nil {
			return err
		}
		tasks = append(tasks, converted)
	}
	writeJSON(w, http.StatusOK, tasks)
	return nil
}

func parseService(r *http.Request) (*api.ServiceSpec, error) {
	var spec types.ServiceSpec
	if err := decode(r, &spec); err != nil {
		return nil, err
	}
	if spec.EndpointSpec == nil || spec.EndpointSpec.Mode != types.ResolutionModeDNSRR ||
		len(spec.EndpointSpec.Ports) != 0 || len(spec.TaskTemplate.Networks) != 0 {
		return nil, status.Error(codes.Unimplemented, "diagnostic manager supports isolated DNSRR tasks only")
	}
	result, err := convert.ServiceSpecToGRPC(spec)
	if err != nil {
		return nil, status.Error(codes.InvalidArgument, err.Error())
	}
	return &result, nil
}

func decode(r *http.Request, out any) error {
	const bound = 64 << 10
	data, err := io.ReadAll(io.LimitReader(r.Body, bound+1))
	if err != nil || len(data) > bound {
		return status.Error(codes.InvalidArgument, "Swarm request exceeds its limit")
	}
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.DisallowUnknownFields()
	if decoder.Decode(out) != nil || decoder.Decode(new(any)) != io.EOF {
		return status.Error(codes.InvalidArgument, "invalid Swarm request body")
	}
	return nil
}

func toHTTP(err error) (int, string) {
	var engineError engineHTTPError
	if errors.As(err, &engineError) {
		return engineError.code, engineError.Error()
	}
	switch status.Code(err) {
	case codes.InvalidArgument:
		return http.StatusBadRequest, status.Convert(err).Message()
	case codes.NotFound:
		return http.StatusNotFound, status.Convert(err).Message()
	case codes.FailedPrecondition, codes.AlreadyExists, codes.Aborted:
		return http.StatusConflict, status.Convert(err).Message()
	case codes.Unimplemented:
		return http.StatusNotImplemented, status.Convert(err).Message()
	default:
		return http.StatusInternalServerError, fmt.Sprintf("native Swarm request failed: %v", err)
	}
}

func writeJSON(w http.ResponseWriter, code int, value any) {
	payload, err := json.Marshal(value)
	if err != nil {
		http.Error(w, "encode the Swarm response", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Content-Length", strconv.Itoa(len(payload)))
	w.WriteHeader(code)
	_, _ = w.Write(payload)
}
