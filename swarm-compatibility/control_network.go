package swarm

import "net/netip"

const peerControlPort = 2377

var loopback = netip.AddrFrom4([4]byte{127, 0, 0, 1})

type controlNetwork struct {
	member netip.Addr
	subnet netip.Prefix
}

func (n controlNetwork) permits(value string) bool {
	endpoint, err := netip.ParseAddrPort(value)
	if err != nil {
		return false
	}
	if !n.member.IsValid() {
		return endpoint.Addr() == loopback && endpoint.Port() >= 1024
	}
	return endpoint.Port() == peerControlPort && endpoint.Addr().IsPrivate() && n.subnet.Contains(endpoint.Addr())
}

func (n controlNetwork) owns(value string) bool {
	if !n.member.IsValid() {
		return n.permits(value)
	}
	return value == netip.AddrPortFrom(n.member, peerControlPort).String()
}

func (n controlNetwork) listen(listen, advertise string) (string, bool) {
	if !n.member.IsValid() {
		return listen, listen == advertise && (n.owns(listen) || listen == "127.0.0.1:0")
	}
	return advertise, (listen == "0.0.0.0:2377" || listen == advertise) && n.owns(advertise)
}
