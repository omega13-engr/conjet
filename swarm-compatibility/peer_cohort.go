package swarm

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"strconv"
	"strings"
)

type peerOverlay struct {
	name       string
	vni        uint32
	subnet     netip.Prefix
	members    [3]string
	nextClient byte
}

type peerMesh struct {
	overlay string
	release []func(context.Context) error
}

type peerOverlayPlan struct {
	VNI    uint32
	Subnet netip.Prefix
	Name   string
}

type peerServicePlan struct {
	Network       string
	Name          string
	VIP           netip.Addr
	Backends      []netip.Addr
	TargetPort    uint16
	PublishedPort uint16
}

func (g *peerGateway) coordinate(w http.ResponseWriter, r *http.Request, node int, route string, body []byte) {
	if node != 0 {
		w.WriteHeader(http.StatusForbidden)
		return
	}
	const prefix = "/conjet/overlay/"
	group, id, ok := strings.Cut(strings.TrimPrefix(route, prefix), "/")
	if !ok || !taskID.MatchString(id) || r.URL.RawQuery != "" || (group != "networks" && group != "services") {
		w.WriteHeader(http.StatusNotFound)
		return
	}
	ctx := r.Context()
	var err error
	code := http.StatusNoContent
	switch {
	case r.Method == "POST" && group == "networks":
		var plan peerOverlayPlan
		if !readPeerPlan(body, &plan) {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		err = g.addOverlay(ctx, id, plan)
		code = http.StatusCreated
	case r.Method == "POST":
		var plan peerServicePlan
		if !readPeerPlan(body, &plan) {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		err = g.addMesh(ctx, id, plan)
		code = http.StatusCreated
	case r.Method == "DELETE" && len(body) == 0 && group == "networks":
		err = g.removeOverlay(ctx, id)
	case r.Method == "DELETE" && len(body) == 0:
		err = g.removeMesh(ctx, id)
	default:
		w.WriteHeader(http.StatusMethodNotAllowed)
		return
	}
	if err != nil {
		code = http.StatusConflict
	}
	w.WriteHeader(code)
}

func readPeerPlan(body []byte, plan any) bool {
	decoder := json.NewDecoder(bytes.NewReader(body))
	decoder.DisallowUnknownFields()
	return decoder.Decode(plan) == nil && decoder.Decode(new(any)) == io.EOF
}

func (g *peerGateway) addOverlay(ctx context.Context, id string, plan peerOverlayPlan) error {
	if _, exists := g.networks[id]; exists || len(g.networks) >= 4 || plan.VNI < 4096 || plan.VNI >= 1<<24 ||
		!networkName.MatchString(plan.Name) || !plan.Subnet.Addr().Is4() || !plan.Subnet.Addr().IsPrivate() ||
		plan.Subnet != plan.Subnet.Masked() || plan.Subnet.Bits() != 24 {
		return errors.New("unavailable private overlay network")
	}
	for _, overlay := range g.networks {
		if overlay.name == plan.Name || overlay.vni == plan.VNI || overlay.subnet.Overlaps(plan.Subnet) {
			return errors.New("private overlay overlaps an owned network")
		}
	}
	overlay := &peerOverlay{name: plan.Name, vni: plan.VNI, subnet: plan.Subnet, nextClient: 244}
	type member struct {
		Name    string     `json:"name"`
		Gateway netip.Addr `json:"gateway"`
	}
	var members [3]member
	for index := range overlay.members {
		bridge := "cjov-" + id + "-" + strconv.Itoa(index)
		overlay.members[index] = bridge
		members[index] = member{bridge, overlay.address(254 - byte(index))}
	}
	if err := g.engine.call(ctx, "POST", overlay.route(), map[string]any{"subnet": plan.Subnet.String(), "members": members},
		nil, http.StatusCreated); err != nil {
		return fmt.Errorf("allocate native overlay: %w", err)
	}
	g.networks[id] = overlay
	return nil
}

func (o *peerOverlay) address(last byte) netip.Addr {
	ip := o.subnet.Addr().As4()
	ip[3] = last
	return netip.AddrFrom4(ip)
}

func (o *peerOverlay) route() string {
	return "/conjet/swarm/overlay/" + strconv.FormatUint(uint64(o.vni), 10)
}

func (o *peerOverlay) workload(ip netip.Addr) bool {
	return o.subnet.Contains(ip) && ip.Is4() && ip.As4()[3] > 1 && ip.As4()[3] < 244
}

func (g *peerGateway) taskPlacement(node int, name, requested string, labels map[string]string) (string, map[string]any, error) {
	var overlay *peerOverlay
	var address netip.Addr
	alias := name
	if task, found := strings.CutPrefix(name, "conjet-task-"); found {
		overlay = g.networks[labels[overlayLabel]]
		address, _ = netip.ParseAddr(labels[overlayAddress])
		if overlay == nil || !taskID.MatchString(task) || labels[taskLabel] != task ||
			!taskID.MatchString(labels[profileLabel]) || !networkName.MatchString(labels[overlayService]) ||
			!overlay.workload(address) {
			return "", nil, errors.New("invalid Swarm overlay task placement")
		}
		alias = "tasks." + labels[overlayService]
	} else if node == 0 {
		for _, candidate := range g.networks {
			if candidate.name == requested && candidate.nextClient < 248 {
				overlay = candidate
				address = candidate.address(candidate.nextClient)
				candidate.nextClient++
				break
			}
		}
	}
	if overlay == nil {
		return "", nil, errors.New("no owned overlay workload endpoint")
	}
	return overlay.members[node], map[string]any{"Aliases": []string{alias}, "IPAMConfig": map[string]string{
		"IPv4Address": address.String(),
	}}, nil
}

func (g *peerGateway) addMesh(ctx context.Context, id string, plan peerServicePlan) error {
	overlay := g.networks[plan.Network]
	if _, exists := g.services[id]; exists || len(g.services) >= 4 || overlay == nil ||
		!networkName.MatchString(plan.Name) || !overlay.workload(plan.VIP) ||
		plan.TargetPort < 1024 || plan.PublishedPort < 1024 || len(plan.Backends) == 0 || len(plan.Backends) > 8 {
		return errors.New("invalid private mesh allocation")
	}
	targets := make([]string, 0, len(plan.Backends))
	seen := map[netip.Addr]bool{plan.VIP: true}
	for _, address := range plan.Backends {
		if !overlay.workload(address) || seen[address] {
			return errors.New("invalid or duplicate private mesh destination")
		}
		seen[address] = true
		targets = append(targets, netip.AddrPortFrom(address, plan.TargetPort).String())
	}
	mesh := &peerMesh{overlay: plan.Network}
	g.services[id] = mesh
	if err := g.attachMesh(ctx, id, plan, overlay, mesh, targets); err != nil {
		return errors.Join(err, g.removeMesh(ctx, id))
	}
	return nil
}

func (g *peerGateway) attachMesh(ctx context.Context, id string, plan peerServicePlan, overlay *peerOverlay,
	mesh *peerMesh, targets []string) error {
	for index, lease := range g.config.Peers {
		identity, host, err := g.inspectPeer(ctx, lease)
		if err != nil {
			return err
		}
		bridge := "/networks/" + overlay.members[index]
		address := overlay.address(248 + byte(index))
		var aliases []string
		if index == 0 {
			address = plan.VIP
			aliases = []string{plan.Name}
		}
		endpoint := map[string]any{"IPAMConfig": map[string]string{"IPv4Address": address.String()}}
		if len(aliases) != 0 {
			endpoint["Aliases"] = aliases
		}
		if err := g.engine.call(ctx, "POST", bridge+"/connect", map[string]any{
			"Container": identity, "EndpointConfig": endpoint,
		}, nil, http.StatusOK); err != nil {
			return err
		}
		mesh.release = append(mesh.release, func(ctx context.Context) error {
			return g.engine.call(ctx, "POST", bridge+"/disconnect", map[string]any{"Container": identity}, nil,
				http.StatusOK, http.StatusNotFound)
		})
		if index == 0 {
			address := netip.AddrPortFrom(plan.VIP, plan.TargetPort)
			if err := g.publishPeer(ctx, mesh, host, lease, id, overlay, address, targets); err != nil {
				return err
			}
		}
		sum := sha256.Sum256([]byte(id + "/published"))
		key := hex.EncodeToString(sum[:])[:25]
		addressPort := netip.AddrPortFrom(lease.Address, plan.PublishedPort)
		if err := g.publishPeer(ctx, mesh, host, lease, key, overlay, addressPort, targets); err != nil {
			return err
		}
	}
	return nil
}

func (g *peerGateway) inspectPeer(ctx context.Context, lease peerLease) (string, string, error) {
	var peer struct {
		ID              string
		State           struct{ Running bool }
		Config          struct{ Labels map[string]string }
		NetworkSettings struct {
			Ports    map[string][]struct{ HostIP, HostPort string }
			Networks map[string]struct{ IPAddress string }
		}
	}
	err := g.engine.call(ctx, "GET", "/containers/"+lease.Name+"/json", nil, &peer, http.StatusOK)
	if err != nil {
		return "", "", err
	}
	ports := peer.NetworkSettings.Ports[peerManagementPort]
	if !containerID.MatchString(peer.ID) || !peer.State.Running ||
		peer.Config.Labels[peerLabel] != lease.Name || len(ports) != 1 || ports[0].HostIP != "127.0.0.1" {
		return "", "", errors.New("Swarm management listener is not owned by the admitted peer")
	}
	matches := 0
	for _, network := range peer.NetworkSettings.Networks {
		if network.IPAddress == lease.Address.String() {
			matches++
		}
	}
	port, err := strconv.ParseUint(ports[0].HostPort, 10, 16)
	if err != nil || port < 1024 || matches != 1 {
		return "", "", errors.New("Swarm management listener does not own its cluster address")
	}
	return peer.ID, net.JoinHostPort("127.0.0.1", ports[0].HostPort), nil
}

func (g *peerGateway) publishPeer(ctx context.Context, mesh *peerMesh, host string, lease peerLease, id string,
	overlay *peerOverlay, address netip.AddrPort, targets []string) error {
	url := "http://" + host + peerVersion + "/conjet/overlay/routes/" + id
	body, err := json.Marshal(map[string]any{"Listen": address.String(), "Network": overlay.subnet.String(), "Targets": targets})
	if err != nil {
		return err
	}
	if err := g.managePeer(ctx, "POST", url, lease.Management, body, http.StatusCreated); err != nil {
		return err
	}
	mesh.release = append(mesh.release, func(ctx context.Context) error {
		return g.managePeer(ctx, "DELETE", url, lease.Management, nil, http.StatusNoContent)
	})
	return nil
}

func (g *peerGateway) managePeer(ctx context.Context, method, url, token string, data []byte, expected int) error {
	req, err := http.NewRequestWithContext(ctx, method, url, bytes.NewReader(data))
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+token)
	if data != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	reply, err := g.management.Do(req)
	if err != nil {
		return err
	}
	defer reply.Body.Close()
	if _, err := io.Copy(io.Discard, io.LimitReader(reply.Body, 4096)); err != nil {
		return err
	}
	if reply.StatusCode != expected {
		return engineHTTPError{reply.StatusCode}
	}
	return nil
}

func (g *peerGateway) removeMesh(ctx context.Context, id string) error {
	mesh := g.services[id]
	if mesh == nil {
		return nil
	}
	var failures []error
	var pending []func(context.Context) error
	for index := len(mesh.release) - 1; index >= 0; index-- {
		if err := mesh.release[index](ctx); err != nil {
			failures = append(failures, err)
			pending = append(pending, mesh.release[index])
		}
	}
	if len(pending) == 0 {
		delete(g.services, id)
	} else {
		for begin, end := 0, len(pending)-1; begin < end; begin, end = begin+1, end-1 {
			pending[begin], pending[end] = pending[end], pending[begin]
		}
		mesh.release = pending
	}
	return errors.Join(failures...)
}

func (g *peerGateway) removeOverlay(ctx context.Context, id string) error {
	overlay := g.networks[id]
	if overlay == nil {
		return nil
	}
	for _, mesh := range g.services {
		if mesh.overlay == id {
			return errors.New("native overlay still owns a service")
		}
	}
	if err := g.engine.call(ctx, "DELETE", overlay.route(), nil, nil, http.StatusNoContent, http.StatusNotFound); err != nil {
		return err
	}
	delete(g.networks, id)
	return nil
}

func (g *peerGateway) cleanup(ctx context.Context) error {
	var failures []error
	for service := range g.services {
		if err := g.removeMesh(ctx, service); err != nil {
			failures = append(failures, err)
		}
	}
	for key, task := range g.tasks {
		if key != task.id {
			continue
		}
		if err := g.engine.call(ctx, "DELETE", "/containers/"+task.id+"?force=true", nil, nil,
			http.StatusNoContent, http.StatusNotFound); err != nil {
			failures = append(failures, err)
		}
	}
	for overlay := range g.networks {
		if err := g.removeOverlay(ctx, overlay); err != nil {
			failures = append(failures, err)
		}
	}
	return errors.Join(failures...)
}
