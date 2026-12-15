package swarm

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"time"

	types "github.com/moby/moby/api/types/swarm"
	"github.com/moby/moby/v2/daemon/cluster/convert"
	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/manager/allocator/networkallocator"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

type adapter struct {
	profile      context.Context
	engine       *engineClient
	root         string
	controlDir   string
	network      controlNetwork
	overlay      networkallocator.Provider
	coordinate   bool
	electionTick uint32
	cpus         int64
	memory       int64

	mu      sync.Mutex
	manager *localManager
}

func (a *adapter) active() (*localManager, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.manager == nil || a.manager.control == nil {
		return nil, status.Error(codes.FailedPrecondition, "this engine is not a Swarm manager")
	}
	return a.manager, nil
}

func (a *adapter) leave(force bool) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.manager == nil {
		if force {
			// No activation record means the interrupted init never committed.
			return os.RemoveAll(filepath.Join(a.root, "state"))
		}
		return nil
	}
	if !force && a.manager.control != nil {
		return status.Error(codes.InvalidArgument, "a manager must leave with force")
	}
	if err := a.manager.stop(); err != nil {
		return err
	}
	a.manager = nil
	return nil
}

func (a *adapter) suspend() error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.manager == nil {
		return nil
	}
	if err := a.manager.shutdown(); err != nil {
		return err
	}
	a.manager = nil
	return nil
}

func (a *adapter) restore(ctx context.Context) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.manager != nil {
		return status.Error(codes.FailedPrecondition, "Swarm manager already active")
	}
	m, err := a.resumeManager(ctx)
	if err != nil {
		return err
	}
	a.manager = m
	return nil
}

func (a *adapter) dispatch(w http.ResponseWriter, r *http.Request) bool {
	path := strings.TrimPrefix(r.URL.Path, "/v1.44")
	ctx := r.Context()
	var err error
	switch {
	case r.Method == "GET" && path == "/conjet/swarm-info":
		writeJSON(w, http.StatusOK, a.info(ctx))
	case r.Method == "POST" && path == "/swarm/init":
		err = a.init(w, r)
	case r.Method == "POST" && path == "/swarm/join":
		err = a.join(w, r)
	case r.Method == "GET" && path == "/swarm":
		err = a.cluster(w, r)
	case r.Method == "GET" && path == "/nodes":
		err = a.nodes(w, r)
	case r.Method == "POST" && path == "/swarm/leave":
		force := r.URL.Query().Get("force")
		err = a.leave(force == "1" || force == "true")
		if err == nil {
			w.WriteHeader(http.StatusOK)
		}
	case a.overlay != nil && path == "/networks/create" && r.Method == "POST":
		err = a.createOverlay(w, r)
	case a.overlay != nil && strings.HasPrefix(path, "/networks/"):
		err = a.overlayNetwork(w, r, strings.TrimPrefix(path, "/networks/"))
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
	case r.Method == "GET" && path == "/configs":
		err = a.listConfigs(w, r)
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

func (a *adapter) info(ctx context.Context) map[string]any {
	a.mu.Lock()
	manager := a.manager
	a.mu.Unlock()
	state := map[string]any{"LocalNodeState": "inactive", "ControlAvailable": false}
	if manager != nil {
		state = map[string]any{"LocalNodeState": "active", "ControlAvailable": manager.control != nil,
			"NodeID": manager.node.NodeID()}
		if manager.control != nil {
			names, cancel := context.WithTimeout(ctx, 250*time.Millisecond)
			defer cancel()
			if members, err := manager.control.ListNodes(names, &api.ListNodesRequest{}); err == nil {
				managers := 0
				for _, node := range members.Nodes {
					if node.Role == api.NodeRoleManager {
						managers++
					}
				}
				state["Nodes"], state["Managers"] = len(members.Nodes), managers
			}
		}
	}
	return state
}

func (a *adapter) validDataPath(address string) bool {
	return address == "" || (a.network.member.IsValid() && address == a.network.member.String())
}

func (a *adapter) init(w http.ResponseWriter, r *http.Request) error {
	var request struct{ ListenAddr, AdvertiseAddr, DataPathAddr string }
	if err := decode(r, &request); err != nil {
		return err
	}
	listen, valid := a.network.listen(request.ListenAddr, request.AdvertiseAddr)
	if !valid || !a.validDataPath(request.DataPathAddr) {
		return status.Error(codes.InvalidArgument, "expected a private local Swarm address")
	}
	m, err := a.start(r.Context(), listen, "", "")
	if err != nil {
		return err
	}
	writeJSON(w, http.StatusOK, m.node.NodeID())
	return nil
}

func (a *adapter) join(w http.ResponseWriter, r *http.Request) error {
	var request struct {
		ListenAddr, AdvertiseAddr, DataPathAddr, JoinToken string
		RemoteAddrs                                        []string
	}
	if err := decode(r, &request); err != nil {
		return err
	}
	listen, valid := a.network.listen(request.ListenAddr, request.AdvertiseAddr)
	if len(request.RemoteAddrs) != 1 || !valid || !a.validDataPath(request.DataPathAddr) ||
		!strings.HasPrefix(request.JoinToken, "SWMTKN-1-") || len(request.JoinToken) > 512 {
		return status.Error(codes.InvalidArgument, "expected a local Swarm join configuration")
	}
	if remote := request.RemoteAddrs[0]; !a.network.permits(remote) || remote == listen {
		return status.Error(codes.InvalidArgument, "expected an admitted private Swarm manager endpoint")
	}
	if _, err := a.start(r.Context(), listen, request.RemoteAddrs[0], request.JoinToken); err != nil {
		return err
	}
	w.WriteHeader(http.StatusOK)
	return nil
}

func (a *adapter) start(ctx context.Context, listen, address, token string) (*localManager, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.manager != nil {
		return nil, status.Error(codes.FailedPrecondition, "Swarm manager already active")
	}
	m, err := a.startNewManager(ctx, listen, address, token)
	if err != nil {
		return nil, err
	}
	a.manager = m
	return m, nil
}

func (a *adapter) cluster(w http.ResponseWriter, r *http.Request) error {
	manager, err := a.active()
	if err != nil {
		return err
	}
	result, err := manager.control.ListClusters(r.Context(), &api.ListClustersRequest{})
	if err != nil {
		return err
	}
	if len(result.Clusters) != 1 {
		return errors.New("missing active cluster")
	}
	remote, err := manager.node.RemoteAPIAddr()
	if err != nil {
		return err
	}
	cluster := result.Clusters[0]
	writeJSON(w, http.StatusOK, map[string]any{
		"ID": cluster.ID, "NodeAddr": remote, "JoinTokens": map[string]string{
			"Worker": cluster.RootCA.JoinTokens.Worker, "Manager": cluster.RootCA.JoinTokens.Manager,
		},
	})
	return nil
}

func (a *adapter) nodes(w http.ResponseWriter, r *http.Request) error {
	manager, err := a.active()
	if err != nil {
		return err
	}
	result, err := manager.control.ListNodes(r.Context(), &api.ListNodesRequest{})
	if err != nil {
		return err
	}
	visible := make([]types.Node, 0, len(result.Nodes))
	for _, node := range result.Nodes {
		visible = append(visible, convert.NodeFromGRPC(*node))
	}
	writeJSON(w, http.StatusOK, visible)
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
	spec, err := a.parseService(r)
	if err != nil {
		return err
	}
	result, err := m.control.CreateService(r.Context(), &api.CreateServiceRequest{Spec: spec})
	if err != nil {
		return err
	}
	if err := a.realizeService(r.Context(), m, result.Service.ID, spec); err != nil {
		cleanup, finish := context.WithTimeout(context.Background(), 4*time.Second)
		defer finish()
		_, removeErr := m.control.RemoveService(cleanup, &api.RemoveServiceRequest{ServiceID: result.Service.ID})
		return errors.Join(err, removeErr)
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
		if a.coordinate {
			if err := a.engine.call(ctx, "DELETE", "/conjet/overlay/services/"+id, nil, nil, http.StatusNoContent); err != nil {
				return err
			}
		}
		if _, err := m.control.RemoveService(ctx, &api.RemoveServiceRequest{ServiceID: id}); err != nil {
			return err
		}
		w.WriteHeader(http.StatusOK)
	case r.Method == "POST" && suffix == "update":
		version, err := strconv.ParseUint(r.URL.Query().Get("version"), 10, 64)
		if err != nil {
			return status.Error(codes.InvalidArgument, "invalid service version")
		}
		spec, err := a.parseService(r)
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

func (a *adapter) parseService(r *http.Request) (*api.ServiceSpec, error) {
	var spec types.ServiceSpec
	if err := decode(r, &spec); err != nil {
		return nil, err
	}
	if a.overlay != nil {
		if err := validateOverlayService(spec); err != nil {
			return nil, err
		}
	} else if spec.EndpointSpec == nil || spec.EndpointSpec.Mode != types.ResolutionModeDNSRR ||
		len(spec.EndpointSpec.Ports) != 0 || len(spec.TaskTemplate.Networks) != 0 {
		return nil, status.Error(codes.Unimplemented, "isolated manager supports DNSRR tasks")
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
