package fixture

import (
	"fmt"
	"io"
	"net/http"
	"net/url"
	"testing"
	"time"
)

func TestHTTPProxyAndDirectRoutesShareOnlyTheIntendedTunnel(t *testing.T) {
	routes, err := NewHTTPRoutes()
	if err != nil {
		t.Fatal(err)
	}
	defer routes.Close()
	ports := routes.Ports()
	regular := &http.Client{Timeout: 2 * time.Second, Transport: &http.Transport{DisableKeepAlives: true}}
	defer regular.CloseIdleConnections()
	proxy := &http.Client{Timeout: 2 * time.Second, Transport: &http.Transport{
		DisableKeepAlives: true,
		Proxy:             http.ProxyURL(&url.URL{Scheme: "http", Host: fmt.Sprintf("127.0.0.1:%d", ports.HTTPProxy)}),
	}}
	defer proxy.CloseIdleConnections()
	check := func(client *http.Client, address string, status int, proof string) {
		t.Helper()
		response, err := client.Get(address)
		if err != nil {
			t.Fatal(err)
		}
		defer response.Body.Close()
		body, err := io.ReadAll(io.LimitReader(response.Body, 129))
		if err != nil || response.StatusCode != status || string(body) != proof {
			t.Fatalf("unexpected bounded response: %d %q %v", response.StatusCode, body, err)
		}
	}
	check(regular, fmt.Sprintf("http://127.0.0.1:%d/owned-proof", ports.VPNIngress), 200, VPNProof)
	check(proxy, "http://"+vpnName+"/owned-proof", 200, VPNProof)
	check(proxy, "http://not-allowed.conjet.test/owned-proof", 403, "unapproved proxy origin\n")
	check(regular, fmt.Sprintf("http://127.0.0.1:%d/owned-proof", ports.OrdinaryDirect), 200, DirectProof)
	witness := routes.Witness()
	if witness.VPNRequests != 2 || witness.ProxyRequests != 1 || witness.DirectRequests != 1 ||
		witness.ClientFrames == 0 || witness.ServerFrames == 0 {
		t.Fatalf("route witness differs: %+v", witness)
	}
}
