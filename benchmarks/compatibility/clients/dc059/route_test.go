package fixture

import (
	"bytes"
	"context"
	"io"
	"net"
	"net/netip"
	"testing"
	"time"
)

func TestKernelRouteFreeWireGuardSplitPath(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	pair, err := NewPeerPair()
	if err != nil {
		t.Fatal(err)
	}
	defer pair.Close()
	const marker = "owned encrypted split route\n"
	listener, err := pair.Listen(0)
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	type observed struct {
		from string
		err  error
	}
	received := make(chan observed, 1)
	go func() {
		peer, err := listener.Accept()
		if err != nil {
			received <- observed{err: err}
			return
		}
		defer peer.Close()
		peer.SetDeadline(time.Now().Add(3 * time.Second))
		read := make([]byte, len(marker))
		_, err = io.ReadFull(peer, read)
		if err == nil && bytes.Equal(read, []byte(marker)) {
			_, err = peer.Write(read)
		}
		received <- observed{from: peer.RemoteAddr().String(), err: err}
	}()
	destination := listener.Addr().(*net.TCPAddr).AddrPort()
	connection, err := pair.Dial(ctx, destination)
	if err != nil {
		t.Fatal(err)
	}
	connection.SetDeadline(time.Now().Add(3 * time.Second))
	defer connection.Close()
	if _, err := io.WriteString(connection, marker); err != nil {
		t.Fatal(err)
	}
	data := make([]byte, len(marker))
	if _, err := io.ReadFull(connection, data); err != nil || string(data) != marker {
		t.Fatalf("real VPN marker changed: %q, %v", data, err)
	}
	out := <-received
	address, err := netip.ParseAddrPort(out.from)
	if out.err != nil || err != nil || address.Addr() != vpnClientIP {
		t.Fatalf("service did not receive the expected tunneled source: %v, %v", out, err)
	}
	clientTx, serverRx := pair.clientBind.tx.Load(), pair.serverBind.rx.Load()
	if clientTx == 0 || serverRx == 0 || pair.clientBind.rx.Load() == 0 || pair.serverBind.tx.Load() == 0 {
		t.Fatal("packet counters did not witness real encrypted transport both ways")
	}
	if unexpected, err := pair.Dial(ctx, netip.AddrPortFrom(loopback, destination.Port())); err == nil {
		unexpected.Close()
		t.Fatal("WireGuard used a destination outside the approved /32")
	}
	t.Logf("validated the exact /32 with real WireGuard traffic, tx=%d rx=%d", clientTx, serverRx)
}
