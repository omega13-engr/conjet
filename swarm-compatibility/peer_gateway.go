package swarm

import (
	"bytes"
	"context"
	"crypto/subtle"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/http"
	"net/netip"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
)

const (
	peerLimit          = 12
	peerVersion        = "/v1.44"
	peerLabel          = "dev.conjet.swarm.peer"
	overlayLabel       = "dev.conjet.swarm.overlay-id"
	overlayAddress     = "dev.conjet.swarm.overlay-address"
	overlayService     = "dev.conjet.swarm.service-name"
	peerManagementPort = "18081/tcp"
	peerMaxBody        = 16 << 10
	peerMaxResponse    = 1 << 20
)

var peerContainerPath = regexp.MustCompile(`^/containers/([a-zA-Z0-9_.-]+)(?:/(json|start|stop|kill|exec))?$`)
var peerExecPath = regexp.MustCompile(`^/exec/([0-9a-f]{64})/(json|start)$`)

type peerGatewayConfig struct {
	Image string
	Peers [3]peerLease
}

type peerLease struct {
	Name       string
	Address    netip.Addr
	Lease      string
	Management string
}

type peerTask struct {
	node int
	id   string
	name string
}

type peerGateway struct {
	engine     *engineClient
	config     peerGatewayConfig
	management *http.Client

	mutex    sync.Mutex
	tasks    map[string]peerTask
	execs    map[string]peerTask
	networks map[string]*peerOverlay
	services map[string]*peerMesh
}

func readPeerGatewayConfig(file string) (peerGatewayConfig, error) {
	var config peerGatewayConfig
	info, err := os.Lstat(file)
	if err != nil || !info.Mode().IsRegular() || info.Mode().Perm() != 0600 || info.Size() > peerMaxBody {
		return config, errors.New("Swarm peers require a private lease file")
	}
	source, err := os.Open(file)
	if err != nil {
		return config, err
	}
	defer source.Close()
	opened, err := source.Stat()
	if err != nil || !os.SameFile(info, opened) {
		return config, errors.New("Swarm peer lease file changed during admission")
	}
	input := json.NewDecoder(io.LimitReader(source, peerMaxBody))
	input.DisallowUnknownFields()
	if err := input.Decode(&config); err != nil || input.Decode(new(any)) != io.EOF ||
		config.Image == "" || len(config.Image) > 255 {
		return config, errors.New("invalid private Swarm leases")
	}
	pool := netip.PrefixFrom(config.Peers[0].Address, 24).Masked()
	secrets := make(map[string]bool, 6)
	for index, peer := range config.Peers {
		if !networkName.MatchString(peer.Name) || !privatePeers(peer.Address, pool) ||
			pool.Addr() == peer.Address || peer.Address.As4()[3] == 255 {
			return config, errors.New("invalid Swarm peer identity or address")
		}
		for _, key := range []string{peer.Lease, peer.Management} {
			decoded, err := hex.DecodeString(key)
			if err != nil || len(decoded) != 32 || secrets[key] {
				return config, errors.New("invalid or repeated Swarm peer capability")
			}
			secrets[key] = true
		}
		for _, previous := range config.Peers[:index] {
			if previous.Name == peer.Name || previous.Address == peer.Address {
				return config, errors.New("repeated Swarm peer identity or address")
			}
		}
	}
	return config, nil
}

// RunPeerGateway connects owned Linux Swarm workers to one private native
// engine. Each worker lease can operate only on tasks the gateway assigned it.
func RunPeerGateway(shutdown context.Context, listener net.Listener, native, leaseFile string, ready func(uint16) error) error {
	address, ok := listener.Addr().(*net.TCPAddr)
	if !ok || !address.AddrPort().Addr().Unmap().IsLoopback() || address.Port < 1024 {
		return errors.New("Swarm peer gateway requires a private loopback listener")
	}
	parent := filepath.Dir(native)
	if err := privateState(parent); err != nil || filepath.Dir(leaseFile) != parent {
		return errors.New("Swarm peer gateway requires one private engine directory")
	}
	config, err := readPeerGatewayConfig(leaseFile)
	if err != nil {
		return err
	}
	engine, err := newEngineClient(native)
	if err != nil {
		return err
	}
	defer engine.http.CloseIdleConnections()
	management := &http.Client{Timeout: 4 * time.Second, Transport: &http.Transport{MaxIdleConns: 4}}
	defer management.CloseIdleConnections()
	management.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	gateway := &peerGateway{engine: engine, config: config, management: management,
		tasks: make(map[string]peerTask), execs: make(map[string]peerTask),
		networks: make(map[string]*peerOverlay), services: make(map[string]*peerMesh)}
	server := &http.Server{Handler: gateway, BaseContext: func(net.Listener) context.Context { return shutdown },
		ReadHeaderTimeout: 3 * time.Second, MaxHeaderBytes: 8 << 10,
		ReadTimeout: 8 * time.Second, WriteTimeout: 30 * time.Second}
	if err := ready(uint16(address.Port)); err != nil {
		return err
	}
	stop := context.AfterFunc(shutdown, func() { _ = server.Close() })
	defer stop()
	err = server.Serve(listener)
	ctx, finish := context.WithTimeout(context.Background(), 20*time.Second)
	defer finish()
	gateway.mutex.Lock()
	defer gateway.mutex.Unlock()
	cleanup := gateway.cleanup(ctx)
	if errors.Is(err, http.ErrServerClosed) {
		return cleanup
	}
	return errors.Join(err, cleanup)
}

func (g *peerGateway) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	auth := r.Header.Get("Authorization")
	node := -1
	for index, peer := range g.config.Peers {
		if subtle.ConstantTimeCompare([]byte(auth), []byte("Bearer "+peer.Lease)) == 1 {
			node = index
		}
	}
	if node == -1 {
		w.WriteHeader(http.StatusUnauthorized)
		return
	}
	route, versioned := strings.CutPrefix(r.URL.Path, peerVersion)
	if !versioned || !strings.HasPrefix(route, "/") || r.URL.RawPath != "" ||
		r.URL.IsAbs() || r.URL.Fragment != "" || len(r.TransferEncoding) != 0 {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, peerMaxBody))
	if err != nil {
		w.WriteHeader(http.StatusRequestEntityTooLarge)
		return
	}
	g.mutex.Lock()
	defer g.mutex.Unlock()
	if r.Context().Err() != nil {
		return
	}
	switch {
	case r.Method == "POST" && route == "/containers/create":
		g.createTask(w, r, node, body)
	case strings.HasPrefix(route, "/conjet/overlay/"):
		g.coordinate(w, r, node, route, body)
	default:
		g.forwardTask(w, r, node, route, body)
	}
}

func (g *peerGateway) createTask(w http.ResponseWriter, r *http.Request, node int, body []byte) {
	query := r.URL.Query()
	name := query.Get("name")
	if !networkName.MatchString(name) || len(query) != 1 || len(query["name"]) != 1 ||
		r.URL.RawQuery != query.Encode() || len(g.tasks) >= 2*peerLimit {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	if _, exists := g.tasks[name]; exists {
		w.WriteHeader(http.StatusConflict)
		return
	}
	var model struct {
		Image            string
		Labels           map[string]string
		HostConfig       struct{ NetworkMode string }
		NetworkingConfig json.RawMessage
		Entrypoint       []string
		Cmd              []string
		Env              []string
		WorkingDir       string
		User             string
	}
	input := json.NewDecoder(bytes.NewReader(body))
	input.DisallowUnknownFields()
	if err := input.Decode(&model); err != nil || input.Decode(new(any)) != io.EOF || model.Image != g.config.Image {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	network, endpoint, err := g.taskPlacement(node, name, model.HostConfig.NetworkMode, model.Labels)
	if err != nil {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	if model.Labels == nil {
		model.Labels = make(map[string]string)
	}
	model.Labels[peerLabel] = g.config.Peers[node].Name
	request := map[string]any{"Image": model.Image, "Labels": model.Labels,
		"HostConfig":       map[string]any{"NetworkMode": network, "AutoRemove": true},
		"NetworkingConfig": map[string]any{"EndpointsConfig": map[string]any{network: endpoint}}}
	for name, value := range map[string][]string{"Entrypoint": model.Entrypoint, "Cmd": model.Cmd, "Env": model.Env} {
		if value != nil {
			request[name] = value
		}
	}
	if model.WorkingDir != "" {
		request["WorkingDir"] = model.WorkingDir
	}
	if model.User != "" {
		request["User"] = model.User
	}
	data, err := json.Marshal(request)
	if err != nil {
		w.WriteHeader(http.StatusBadRequest)
		return
	}
	status, media, raw, err := g.request(r.Context(), r.Method, "/containers/create?"+query.Encode(), "application/json", data)
	if err != nil {
		w.WriteHeader(http.StatusBadGateway)
		return
	}
	if status == http.StatusCreated {
		var response struct{ ID string }
		if json.Unmarshal(raw, &response) != nil || !containerID.MatchString(response.ID) {
			w.WriteHeader(http.StatusBadGateway)
			return
		}
		task := peerTask{node: node, id: response.ID, name: name}
		g.tasks[name], g.tasks[task.id] = task, task
	}
	writePeerReply(w, status, media, raw)
}

func (g *peerGateway) forwardTask(w http.ResponseWriter, r *http.Request, node int, route string, body []byte) {
	var task peerTask
	var found bool
	var execCreate bool
	if captures := peerExecPath.FindStringSubmatch(route); captures != nil {
		task, found = g.execs[captures[1]]
		if r.URL.RawQuery != "" || !(r.Method == "POST" && captures[2] == "start" ||
			r.Method == "GET" && captures[2] == "json" && len(body) == 0) {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
	} else if captures := peerContainerPath.FindStringSubmatch(route); captures != nil {
		task, found = g.tasks[captures[1]]
		operation := captures[2]
		if !validPeerTaskRequest(r.Method, operation, r.URL.RawQuery, body) {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		execCreate = operation == "exec"
		if found {
			route = "/containers/" + task.id
			if operation != "" {
				route += "/" + operation
			}
		}
	}
	if !found || task.node != node {
		w.WriteHeader(http.StatusNotFound)
		return
	}
	if r.URL.RawQuery != "" {
		route += "?" + r.URL.RawQuery
	}
	status, media, raw, err := g.request(r.Context(), r.Method, route, r.Header.Get("Content-Type"), body)
	if err != nil {
		w.WriteHeader(http.StatusBadGateway)
		return
	}
	if status == http.StatusCreated && execCreate {
		var receipt struct{ ID string }
		if len(g.execs) >= 64 || json.Unmarshal(raw, &receipt) != nil || !containerID.MatchString(receipt.ID) {
			w.WriteHeader(http.StatusBadGateway)
			return
		}
		g.execs[receipt.ID] = task
	}
	removed := r.Method == "DELETE" && status == http.StatusNoContent
	missing := r.Method == "GET" && strings.HasSuffix(route, "/json") &&
		strings.HasPrefix(route, "/containers/") && status == http.StatusNotFound
	if removed || missing || r.Method == "DELETE" && status == http.StatusNotFound {
		delete(g.tasks, task.id)
		delete(g.tasks, task.name)
		for id, owner := range g.execs {
			if owner.id == task.id {
				delete(g.execs, id)
			}
		}
	}
	writePeerReply(w, status, media, raw)
}

func validPeerTaskRequest(method, action, query string, body []byte) bool {
	if len(body) != 0 && action != "exec" {
		return false
	}
	switch action {
	case "json":
		return method == "GET" && query == ""
	case "start", "exec":
		return method == "POST" && query == ""
	case "stop":
		if query == "" {
			return method == "POST"
		}
		seconds, ok := strings.CutPrefix(query, "t=")
		duration, err := strconv.ParseUint(seconds, 10, 8)
		return method == "POST" && ok && err == nil && strconv.FormatUint(duration, 10) == seconds && duration < 100
	case "kill":
		return method == "POST" && (query == "" || query == "signal=SIGKILL")
	case "":
		return method == "DELETE" && (query == "force=true" || query == "force=1")
	default:
		return false
	}
}

func (g *peerGateway) request(ctx context.Context, method, route, media string, payload []byte) (int, string, []byte, error) {
	req, err := http.NewRequestWithContext(ctx, method, "http://conjet-native"+peerVersion+route, bytes.NewReader(payload))
	if err != nil {
		return 0, "", nil, err
	}
	if media != "" {
		req.Header.Set("Content-Type", media)
	}
	reply, err := g.engine.http.Do(req)
	if err != nil {
		return 0, "", nil, err
	}
	defer reply.Body.Close()
	body, err := io.ReadAll(io.LimitReader(reply.Body, peerMaxResponse+1))
	if len(body) > peerMaxResponse {
		err = errors.New("native peer reply exceeded its bound")
	}
	return reply.StatusCode, reply.Header.Get("Content-Type"), body, err
}

func writePeerReply(w http.ResponseWriter, status int, media string, body []byte) {
	if media != "" {
		w.Header().Set("Content-Type", media)
	}
	w.WriteHeader(status)
	if len(body) != 0 {
		_, _ = w.Write(body)
	}
}
