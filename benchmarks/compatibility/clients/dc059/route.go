package fixture

import (
	"context"
	"crypto/ecdh"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"net/netip"

	"golang.zx2c4.com/wireguard/device"
	"golang.zx2c4.com/wireguard/tun/netstack"
)

var vpnClientIP = netip.MustParseAddr("198.19.254.101")
var vpnServiceIP = netip.MustParseAddr("198.19.254.202")

type PeerPair struct {
	client, server         *device.Device
	clientNet, serverNet   *netstack.Net
	clientBind, serverBind *loopBind
}

func newPeer(ip netip.Addr, bind *loopBind) (*device.Device, *netstack.Net, error) {
	tun, network, err := netstack.CreateNetTUN([]netip.Addr{ip}, nil, 1280)
	if err != nil {
		return nil, nil, err
	}
	peer := device.NewDevice(tun, bind, device.NewLogger(device.LogLevelSilent, ""))
	return peer, network, nil
}

func NewPeerPair() (*PeerPair, error) {
	pair := &PeerPair{clientBind: &loopBind{}, serverBind: &loopBind{}}
	clientKey, err := ecdh.X25519().GenerateKey(rand.Reader)
	if err != nil {
		return nil, err
	}
	serverKey, err := ecdh.X25519().GenerateKey(rand.Reader)
	if err != nil {
		return nil, err
	}
	complete := false
	defer func() {
		if !complete {
			pair.Close()
		}
	}()
	pair.client, pair.clientNet, err = newPeer(vpnClientIP, pair.clientBind)
	if err != nil {
		return nil, err
	}
	pair.server, pair.serverNet, err = newPeer(vpnServiceIP, pair.serverBind)
	if err != nil {
		return nil, err
	}
	if err := configure(pair.server, serverKey, clientKey.PublicKey(), vpnClientIP, netip.AddrPort{}); err != nil {
		return nil, err
	}
	if err := pair.server.Up(); err != nil {
		return nil, err
	}
	if err := configure(pair.client, clientKey, serverKey.PublicKey(), vpnServiceIP, pair.serverBind.endpoint()); err != nil {
		return nil, err
	}
	if err := pair.client.Up(); err != nil {
		return nil, err
	}
	complete = true
	return pair, nil
}

func configure(d *device.Device, self *ecdh.PrivateKey, peer *ecdh.PublicKey,
	allowed netip.Addr, endpoint netip.AddrPort) error {
	config := fmt.Sprintf("private_key=%s\npublic_key=%s\nallowed_ip=%s/32\n",
		hex.EncodeToString(self.Bytes()), hex.EncodeToString(peer.Bytes()), allowed)
	if endpoint.IsValid() {
		config += "endpoint=" + endpoint.String() + "\n"
	}
	if d.IpcSet(config) != nil {
		return errors.New("failed to configure the local ephemeral WireGuard peer")
	}
	return nil
}

func (p *PeerPair) Close() {
	if p.client != nil {
		p.client.Close()
	}
	if p.server != nil {
		p.server.Close()
	}
}

func (p *PeerPair) Listen(port uint16) (net.Listener, error) {
	return p.serverNet.ListenTCPAddrPort(netip.AddrPortFrom(vpnServiceIP, port))
}

func (p *PeerPair) Dial(ctx context.Context, dest netip.AddrPort) (net.Conn, error) {
	if dest.Addr() != vpnServiceIP || dest.Port() == 0 {
		return nil, errors.New("destination is outside the allowed /32 split route")
	}
	return p.clientNet.DialContextTCPAddrPort(ctx, dest)
}
