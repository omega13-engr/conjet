package swarm

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"os"
	"regexp"
	"runtime"
	"strings"
	"time"

	"github.com/gogo/protobuf/proto"
	"github.com/gogo/protobuf/types"
	"github.com/moby/swarmkit/v2/agent"
	"github.com/moby/swarmkit/v2/agent/exec"
	"github.com/moby/swarmkit/v2/api"
)

const taskLabel = "com.docker.swarm.task.id"
const profileLabel = "dev.conjet.swarm.profile"

var taskID = regexp.MustCompile(`^[a-z0-9]{25}$`)
var containerID = regexp.MustCompile(`^[0-9a-f]{64}$`)

type engineHTTPError struct{ code int }

func (e engineHTTPError) Error() string { return "native Docker returned " + http.StatusText(e.code) }

type engineClient struct {
	http  *http.Client
	lease string
}

func newEngineClient(address string) (*engineClient, error) {
	stat, err := os.Lstat(address)
	if err != nil || stat.Mode()&os.ModeSocket == 0 {
		return nil, errors.New("expected a private native engine Unix socket")
	}
	client := &http.Client{Timeout: 12 * time.Second, Transport: &http.Transport{
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			return (&net.Dialer{}).DialContext(ctx, "unix", address)
		},
		MaxIdleConns: 4, MaxIdleConnsPerHost: 4,
	}}
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	return &engineClient{http: client}, nil
}

func newPeerEngine(port uint16, lease string) *engineClient {
	address := netip.AddrPortFrom(netip.AddrFrom4([4]byte{198, 18, 1, 10}), port)
	client := &http.Client{Timeout: 12 * time.Second, Transport: &http.Transport{
		DialContext: func(ctx context.Context, _, _ string) (net.Conn, error) {
			return (&net.Dialer{}).DialContext(ctx, "tcp4", address.String())
		},
		MaxIdleConns: 2, MaxIdleConnsPerHost: 2,
	}}
	client.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	return &engineClient{http: client, lease: lease}
}

func (e *engineClient) call(ctx context.Context, method, route string, in, out any, accept ...int) error {
	var body io.Reader
	if in != nil {
		data, err := json.Marshal(in)
		if err != nil {
			return err
		}
		body = bytes.NewReader(data)
	}
	return e.send(ctx, method, route, "application/json", body, out, accept...)
}

func (e *engineClient) send(ctx context.Context, method, route, contentType string,
	body io.Reader, out any, accept ...int) error {
	req, err := http.NewRequestWithContext(ctx, method, "http://conjet-native/v1.44"+route, body)
	if err != nil {
		return err
	}
	if body != nil {
		req.Header.Set("Content-Type", contentType)
	}
	if e.lease != "" {
		req.Header.Set("Authorization", "Bearer "+e.lease)
	}
	response, err := e.http.Do(req)
	if err != nil {
		// SwarmKit recognizes the context sentinel when it cancels a task
		// operation. net/http wraps it in a URL error, which the agent would
		// otherwise report as a fatal workload failure.
		if canceled := ctx.Err(); canceled != nil && errors.Is(err, canceled) {
			return canceled
		}
		return err
	}
	defer response.Body.Close()
	for _, code := range accept {
		if response.StatusCode != code {
			continue
		}
		if out != nil {
			return json.NewDecoder(io.LimitReader(response.Body, 1<<20)).Decode(out)
		}
		_, err := io.Copy(io.Discard, io.LimitReader(response.Body, 1<<16))
		return err
	}
	return engineHTTPError{response.StatusCode}
}

type nativeExecutor struct {
	engine       *engineClient
	name         string
	profile      string
	cpus         int64
	memory       int64
	dependencies exec.DependencyManager
}

var _ exec.Executor = (*nativeExecutor)(nil)

func (e *nativeExecutor) Describe(context.Context) (*api.NodeDescription, error) {
	engine := &api.EngineDescription{EngineVersion: "conjet-native"}
	if e.engine != nil && e.engine.lease != "" {
		engine.Plugins = []api.PluginDescription{{Type: "Network", Name: "overlay"}}
	}
	return &api.NodeDescription{
		Hostname: e.name,
		Platform: &api.Platform{OS: "linux", Architecture: runtime.GOARCH},
		Engine:   engine,
		Resources: &api.Resources{
			NanoCPUs: e.cpus * 1e9, MemoryBytes: e.memory,
		},
	}, nil
}

func (e *nativeExecutor) Configure(context.Context, *api.Node) error { return nil }

func (e *nativeExecutor) SetNetworkBootstrapKeys([]*api.EncryptionKey) error {
	// Single-node isolated tasks never allocate overlay endpoints.
	return nil
}

func (e *nativeExecutor) Controller(task *api.Task) (exec.Controller, error) {
	if e.engine == nil {
		return nil, errors.New("Swarm control peer cannot execute workload tasks")
	}
	spec := task.Spec.GetContainer()
	if !taskID.MatchString(task.ID) || spec == nil || spec.Image == "" {
		return nil, errors.New("invalid native Swarm task identity or image")
	}
	if len(task.Volumes) != 0 || len(spec.Mounts) != 0 {
		return nil, errors.New("isolated native Swarm tasks cannot allocate external dependencies")
	}
	var assigned, overlay, serviceName string
	if e.engine.lease != "" {
		if len(spec.Configs) != 0 || len(spec.Secrets) != 0 {
			return nil, errors.New("networked peer cannot project native task data")
		}
		for _, network := range task.Networks {
			if network == nil || network.Network == nil {
				return nil, errors.New("native peer received incomplete network allocation")
			}
			if network.Network.Spec.Ingress {
				continue
			}
			if assigned != "" || len(network.Addresses) != 1 {
				return nil, errors.New("native peer requires one allocated application overlay address")
			}
			address, invalid := netip.ParsePrefix(network.Addresses[0])
			if invalid != nil || !address.Addr().Is4() || !address.Addr().IsPrivate() {
				return nil, errors.New("native peer received an invalid overlay address")
			}
			assigned = address.Addr().String()
			overlay = network.Network.ID
		}
		serviceName = task.ServiceAnnotations.Name
		if !taskID.MatchString(overlay) || !networkName.MatchString(serviceName) {
			return nil, errors.New("task network or service does not have an owned identity")
		}
		if assigned == "" {
			return nil, errors.New("native peer task has no allocated overlay endpoint")
		}
	} else if len(task.Networks) != 0 || len(task.Spec.Networks) != 0 {
		return nil, errors.New("isolated native Swarm tasks cannot allocate overlay dependencies")
	}
	return &controller{engine: e.engine, task: task.Copy(), profile: e.profile, assigned: assigned, overlay: overlay, serviceName: serviceName,
		data: agent.Restrict(e.dependencies, task)}, nil
}

func (e *nativeExecutor) Secrets() exec.SecretsManager { return e.dependencies.Secrets() }
func (e *nativeExecutor) Configs() exec.ConfigsManager { return e.dependencies.Configs() }

type containerState struct {
	ID     string
	Config struct{ Labels map[string]string }
	State  struct {
		Running  bool
		Pid      int
		ExitCode int
		Status   string
	}
}

type controller struct {
	engine      *engineClient
	task        *api.Task
	profile     string
	assigned    string
	overlay     string
	serviceName string
	data        exec.DependencyGetter
}

var _ exec.Controller = (*controller)(nil)
var _ exec.ContainerStatuser = (*controller)(nil)

func (c *controller) name() string { return "conjet-task-" + c.task.ID }

func (c *controller) inspect(ctx context.Context) (*containerState, error) {
	var container containerState
	err := c.engine.call(ctx, "GET", "/containers/"+c.name()+"/json", nil, &container, http.StatusOK)
	if err != nil {
		return nil, err
	}
	if !containerID.MatchString(container.ID) || container.Config.Labels[taskLabel] != c.task.ID ||
		container.Config.Labels[profileLabel] != c.profile {
		return nil, errors.New("native container does not belong to this Swarm task")
	}
	return &container, nil
}

func (c *controller) Update(_ context.Context, task *api.Task) error {
	// The manager creates a new task identity for changes to a workload spec.
	if c.task.ID != task.ID || !proto.Equal(&c.task.Spec, &task.Spec) {
		return exec.ErrTaskUpdateRejected
	}
	return nil
}

func taskHostConfig(spec *api.ContainerSpec) map[string]any {
	host := map[string]any{"NetworkMode": "none"}
	if spec.Init != nil {
		host["Init"] = spec.Init.Value
	}
	if len(spec.Secrets) != 0 || len(spec.Configs) != 0 {
		// Task file contents must never be saved in retained container metadata.
		host["AutoRemove"] = true
	}
	return host
}

// Docker Engine accepts whole seconds. Round a fractional grace period up
// so the task receives at least the requested time to exit.
func stopGraceSeconds(spec *api.ContainerSpec) (int, error) {
	if spec.StopGracePeriod == nil {
		return 5, nil
	}
	grace, err := types.DurationFromProto(spec.StopGracePeriod)
	if err != nil || grace < 0 || grace > 30*time.Second {
		return 0, errors.New("native task stop grace period must be between 0 and 30 seconds")
	}
	return int((grace + time.Second - 1) / time.Second), nil
}

func (c *controller) Prepare(ctx context.Context) error {
	spec := c.task.Spec.GetContainer()
	label := map[string]string{
		taskLabel: c.task.ID, profileLabel: c.profile,
		"com.docker.swarm.service.id": c.task.ServiceID,
	}
	for key, value := range spec.Labels {
		if !strings.HasPrefix(key, "com.docker.swarm.") && key != profileLabel {
			label[key] = value
		}
	}
	model := map[string]any{
		"Image": spec.Image, "Labels": label,
		"HostConfig": taskHostConfig(spec),
	}
	if spec.StopGracePeriod != nil {
		seconds, err := stopGraceSeconds(spec)
		if err != nil {
			return err
		}
		model["StopTimeout"] = seconds
	}
	if c.assigned != "" {
		label["dev.conjet.swarm.overlay-address"] = c.assigned
		label["dev.conjet.swarm.overlay-id"] = c.overlay
		label["dev.conjet.swarm.service-name"] = c.serviceName
	}
	files := len(spec.Secrets) != 0 || len(spec.Configs) != 0
	if spec.StopSignal != "" {
		model["StopSignal"] = spec.StopSignal
	}
	if len(spec.Command) != 0 {
		model["Entrypoint"] = spec.Command
	}
	if len(spec.Args) != 0 {
		model["Cmd"] = spec.Args
	}
	if len(spec.Env) != 0 {
		model["Env"] = spec.Env
	}
	if spec.Dir != "" {
		model["WorkingDir"] = spec.Dir
	}
	if spec.User != "" {
		model["User"] = spec.User
	}
	err := c.engine.call(ctx, "POST", "/containers/create?name="+url.QueryEscape(c.name()),
		model, nil, http.StatusCreated)
	already := errors.Is(err, engineHTTPError{http.StatusConflict})
	if err != nil && !already {
		return err
	}
	owned, err := c.inspect(ctx)
	if already && errors.Is(err, engineHTTPError{http.StatusNotFound}) {
		// Capacity conflicts also return 409. Only a matching container
		// proves an earlier prepare succeeded.
		return engineHTTPError{http.StatusConflict}
	}
	if err != nil {
		return err
	}
	if files && owned.State.Status == "created" {
		if err := c.stageData(ctx, owned.ID, spec); err != nil {
			return err
		}
	}
	if already {
		return exec.ErrTaskPrepared
	}
	return nil
}

func (c *controller) Start(ctx context.Context) error {
	container, err := c.inspect(ctx)
	if err != nil {
		return err
	}
	if container.State.Running {
		return exec.ErrTaskStarted
	}
	return c.engine.call(ctx, "POST", "/containers/"+container.ID+"/start",
		nil, nil, http.StatusNoContent, http.StatusNotModified)
}

type taskExit int

func (e taskExit) Error() string { return fmt.Sprintf("native task exited with status %d", e) }
func (e taskExit) ExitCode() int { return int(e) }

func (c *controller) Wait(ctx context.Context) error {
	ticker := time.NewTicker(200 * time.Millisecond)
	defer ticker.Stop()
	for {
		container, err := c.inspect(ctx)
		if err != nil {
			return err
		}
		if container.State.Status == "exited" || container.State.Status == "dead" {
			if code := container.State.ExitCode; code != 0 {
				return taskExit(code)
			}
			return nil
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-ticker.C:
		}
	}
}

func (c *controller) Shutdown(ctx context.Context) error {
	container, err := c.inspect(ctx)
	if errors.Is(err, engineHTTPError{http.StatusNotFound}) {
		return nil
	}
	if err != nil {
		return err
	}
	seconds, err := stopGraceSeconds(c.task.Spec.GetContainer())
	if err != nil {
		return err
	}
	// Keep the ordinary request timeout for other engine operations.
	engine := *c.engine
	client := *engine.http
	client.Timeout = max(client.Timeout, time.Duration(seconds)*time.Second+2*time.Second)
	engine.http = &client
	return engine.call(ctx, "POST", fmt.Sprintf("/containers/%s/stop?t=%d", container.ID, seconds),
		nil, nil, http.StatusNoContent, http.StatusNotModified, http.StatusNotFound)
}

func (c *controller) Terminate(ctx context.Context) error {
	container, err := c.inspect(ctx)
	if errors.Is(err, engineHTTPError{http.StatusNotFound}) {
		return nil
	}
	if err != nil {
		return err
	}
	if !container.State.Running {
		return nil
	}
	return c.engine.call(ctx, "POST", "/containers/"+container.ID+"/kill?signal=SIGKILL",
		nil, nil, http.StatusNoContent, http.StatusConflict, http.StatusNotFound)
}

func (c *controller) Remove(ctx context.Context) error {
	container, err := c.inspect(ctx)
	if errors.Is(err, engineHTTPError{http.StatusNotFound}) {
		return nil
	}
	if err != nil {
		return err
	}
	return c.engine.call(ctx, "DELETE", "/containers/"+container.ID+"?force=1",
		nil, nil, http.StatusNoContent, http.StatusNotFound)
}

func (c *controller) Close() error { return nil }

func (c *controller) ContainerStatus(ctx context.Context) (*api.ContainerStatus, error) {
	container, err := c.inspect(ctx)
	if errors.Is(err, engineHTTPError{http.StatusNotFound}) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return &api.ContainerStatus{ContainerID: container.ID, PID: int32(container.State.Pid),
		ExitCode: int32(container.State.ExitCode)}, nil
}
