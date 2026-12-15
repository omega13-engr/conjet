package swarm

import (
	"context"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"net"
	"net/http"
	"net/netip"
	"os"
	"path/filepath"
	"strings"
	"time"
)

var nativeBridgeSpace = netip.MustParsePrefix("198.18.0.0/15")

// PeerOptions configures isolated control-only peers. Zero uses SwarmKit defaults.
type PeerOptions struct {
	ElectionTick uint
}

// RunPeer admits a control-only Swarm member on a Linux guest's private links.
// The node's Swarm traffic uses SwarmKit mutual TLS. The separately published
// management endpoint uses a per-peer capability held by the profile owner.
func RunPeer(shutdown context.Context, state, managementInterface string, managementPort uint16,
	member netip.Addr, network netip.Prefix, capability string, enginePort uint16, engineLease string, coordinator bool) error {
	return PeerOptions{}.RunPeer(shutdown, state, managementInterface, managementPort, member, network,
		capability, enginePort, engineLease, coordinator)
}

// RunPeer starts a peer with the supplied Raft settings.
func (options PeerOptions) RunPeer(shutdown context.Context, state, managementInterface string, managementPort uint16,
	member netip.Addr, network netip.Prefix, capability string, enginePort uint16, engineLease string, coordinator bool) error {
	electionTick := options.ElectionTick
	if electionTick != 0 && (enginePort != 0 || electionTick < 2 || electionTick > 10) {
		return errors.New("election ticks must be 2–10 on a control-only Swarm peer")
	}
	if !privatePeers(member, network) || !ownedAddress(member) {
		return errors.New("Swarm member must own an address on its private cluster network")
	}
	data := filepath.Join(state, "conjet-swarm")
	if !filepath.IsAbs(state) || filepath.Clean(state) != state {
		return errors.New("Swarm state volume requires an absolute path")
	}
	if err := os.Mkdir(data, 0700); err != nil && !errors.Is(err, os.ErrExist) {
		return err
	}
	if err := privateState(data); err != nil {
		return err
	}
	address, err := managementAddress(managementInterface)
	if err != nil || managementPort < 1024 || network.Contains(address) {
		return errors.New("Swarm management requires a separate private interface")
	}
	if decoded, err := hex.DecodeString(capability); err != nil || len(decoded) != 32 {
		return errors.New("Swarm management requires a 32-byte profile capability")
	}
	controlDir, err := os.MkdirTemp("", "cjs")
	if err != nil {
		return err
	}
	defer os.RemoveAll(controlDir)
	listener, err := net.Listen("tcp4", netip.AddrPortFrom(address, managementPort).String())
	if err != nil {
		return err
	}
	defer listener.Close()

	var engine *engineClient
	if enginePort != 0 {
		if decoded, err := hex.DecodeString(engineLease); enginePort < 1024 || err != nil || len(decoded) != 32 {
			return errors.New("workload peer requires a scoped engine lease")
		}
		engine = newPeerEngine(enginePort, engineLease)
		defer engine.http.CloseIdleConnections()
	}
	peer := &adapter{
		engine: engine, coordinate: coordinator, electionTick: uint32(electionTick),
		root: data, controlDir: controlDir, cpus: 1, memory: 512 << 20,
		network: controlNetwork{member: member, subnet: network},
		overlay: overlayAllocator(),
	}
	mesh := &MeshRelay{member: member, routes: make(map[string]*tcpRoute)}
	defer mesh.close()
	return serveAdapter(shutdown, listener, peer, peerManagement(peer, capability, mesh))
}

func privatePeers(member netip.Addr, network netip.Prefix) bool {
	return member.Is4() && member.IsPrivate() && network.IsValid() && network == network.Masked() &&
		network.Addr().Is4() && network.Addr().IsPrivate() && network.Contains(member)
}

func ownedAddress(address netip.Addr) bool {
	addrs, err := net.InterfaceAddrs()
	if err != nil {
		return false
	}
	for _, bound := range addrs {
		if endpoint, err := netip.ParsePrefix(bound.String()); err == nil && endpoint.Addr() == address {
			return true
		}
	}
	return false
}

func managementAddress(name string) (netip.Addr, error) {
	iface, err := net.InterfaceByName(name)
	if err != nil {
		return netip.Addr{}, err
	}
	addrs, err := iface.Addrs()
	if err != nil {
		return netip.Addr{}, err
	}
	var address netip.Addr
	for _, bound := range addrs {
		if endpoint, err := netip.ParsePrefix(bound.String()); err == nil && nativeBridgeSpace.Contains(endpoint.Addr()) {
			if address.IsValid() {
				return netip.Addr{}, errors.New("multiple native management addresses")
			}
			address = endpoint.Addr()
		}
	}
	if !address.IsValid() || iface.Flags&net.FlagUp == 0 {
		return netip.Addr{}, errors.New("native management interface is unavailable")
	}
	return address, nil
}

func peerManagement(peer *adapter, capability string, mesh *MeshRelay) http.Handler {
	expected := []byte("Bearer " + capability)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if subtle.ConstantTimeCompare([]byte(r.Header.Get("Authorization")), expected) != 1 {
			writeJSON(w, http.StatusUnauthorized, map[string]string{"message": "Swarm management capability required"})
			return
		}
		path := strings.TrimPrefix(r.URL.Path, "/v1.44")
		switch {
		case strings.HasPrefix(path, "/containers/"), strings.HasPrefix(path, "/exec/"):
			peer.engine.relayContainer(w, r)
		case mesh != nil && peer.engine != nil && strings.HasPrefix(path, "/conjet/overlay/routes/"):
			mesh.ServeHTTP(w, r)
		case r.Method == http.MethodGet && path == "/info":
			writeJSON(w, http.StatusOK, map[string]any{"Swarm": peer.info(r.Context())})
		case path == "/swarm", strings.HasPrefix(path, "/swarm/"),
			path == "/nodes", strings.HasPrefix(path, "/nodes/"),
			path == "/configs", strings.HasPrefix(path, "/configs/"),
			path == "/tasks",
			peer.engine != nil && (strings.HasPrefix(path, "/services/") || strings.HasPrefix(path, "/networks/")):
			if !peer.dispatch(w, r) {
				http.NotFound(w, r)
			}
		default:
			http.NotFound(w, r)
		}
	})
}

func CheckPeer(network netip.Prefix, member, remote netip.Addr) error {
	if !privatePeers(member, network) || !privatePeers(remote, network) || member == remote {
		return errors.New("connection check requires a distinct private cluster endpoint")
	}
	target := netip.AddrPortFrom(remote, peerControlPort)
	connection, err := net.DialTimeout("tcp4", target.String(), 350*time.Millisecond)
	if err != nil {
		return err
	}
	return connection.Close()
}
