package fixture

import (
	"errors"
	"net"
	"net/netip"
	"sync"
	"sync/atomic"

	"golang.zx2c4.com/wireguard/conn"
)

var loopback = netip.MustParseAddr("127.0.0.1")

// The test owns only loopback UDP. Neither peer installs an OS route.
type loopBind struct {
	mu    sync.Mutex
	udp   *net.UDPConn
	local netip.AddrPort
	tx    atomic.Uint64
	rx    atomic.Uint64
}

type peerEndpoint struct{ netip.AddrPort }

func (e peerEndpoint) ClearSrc()           {}
func (e peerEndpoint) SrcToString() string { return "" }
func (e peerEndpoint) DstToString() string { return e.String() }
func (e peerEndpoint) DstToBytes() []byte {
	out, _ := e.MarshalBinary()
	return out
}
func (e peerEndpoint) SrcIP() netip.Addr { return netip.Addr{} }
func (e peerEndpoint) DstIP() netip.Addr { return e.Addr() }

func (b *loopBind) Open(port uint16) ([]conn.ReceiveFunc, uint16, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.udp != nil {
		return nil, 0, conn.ErrBindAlreadyOpen
	}
	listener, err := net.ListenUDP("udp4", net.UDPAddrFromAddrPort(netip.AddrPortFrom(loopback, port)))
	if err != nil {
		return nil, 0, err
	}
	b.udp = listener
	b.local = listener.LocalAddr().(*net.UDPAddr).AddrPort()
	receive := func(packets [][]byte, sizes []int, peers []conn.Endpoint) (int, error) {
		count, remote, err := listener.ReadFromUDPAddrPort(packets[0])
		if err != nil {
			return 0, err
		}
		if remote.Addr() != loopback {
			return 0, errors.New("non-loopback WireGuard fixture packet")
		}
		b.rx.Add(1)
		sizes[0], peers[0] = count, peerEndpoint{remote}
		return 1, nil
	}
	return []conn.ReceiveFunc{receive}, b.local.Port(), nil
}

func (b *loopBind) Close() error {
	b.mu.Lock()
	defer b.mu.Unlock()
	if b.udp == nil {
		return nil
	}
	err := b.udp.Close()
	b.udp = nil
	b.local = netip.AddrPort{}
	return err
}

func (*loopBind) SetMark(mark uint32) error {
	if mark != 0 {
		return errors.New("the WireGuard fixture never sets kernel routing marks")
	}
	return nil
}

func (b *loopBind) endpoint() netip.AddrPort {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.local
}

func (b *loopBind) Send(packets [][]byte, addr conn.Endpoint) error {
	endpoint, ok := addr.(peerEndpoint)
	if !ok || endpoint.Addr() != loopback {
		return conn.ErrWrongEndpointType
	}
	b.mu.Lock()
	listener := b.udp
	b.mu.Unlock()
	if listener == nil {
		return net.ErrClosed
	}
	for _, packet := range packets {
		if _, err := listener.WriteToUDPAddrPort(packet, endpoint.AddrPort); err != nil {
			return err
		}
		b.tx.Add(1)
	}
	return nil
}

func (*loopBind) ParseEndpoint(raw string) (conn.Endpoint, error) {
	endpoint, err := netip.ParseAddrPort(raw)
	if err != nil || endpoint.Addr() != loopback || endpoint.Port() == 0 {
		return nil, errors.New("expected the owned loopback WireGuard peer")
	}
	return peerEndpoint{endpoint}, nil
}

func (*loopBind) BatchSize() int { return 1 }
