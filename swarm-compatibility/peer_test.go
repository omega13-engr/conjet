package swarm

import (
	"net/http"
	"net/http/httptest"
	"net/netip"
	"strings"
	"testing"
)

func TestPeerManagementRequiresCapabilityAndKeepsWorkloadsOnEngine(t *testing.T) {
	const token = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
	handler := peerManagement(&adapter{}, token, nil)
	for _, test := range []struct {
		method, path, authorization string
		status                      int
	}{
		{"GET", "/v1.44/info", "", http.StatusUnauthorized},
		{"GET", "/v1.44/info", "Bearer " + strings.Repeat("b", 64), http.StatusUnauthorized},
		{"GET", "/v1.44/info", "Bearer " + token, http.StatusOK},
		{"POST", "/v1.44/services/create", "Bearer " + token, http.StatusNotFound},
		{"POST", "/v1.44/containers/create", "Bearer " + token, http.StatusNotFound},
		{"POST", "/v1.44/secrets/create", "Bearer " + token, http.StatusNotFound},
	} {
		request := httptest.NewRequest(test.method, test.path, nil)
		request.Header.Set("Authorization", test.authorization)
		response := httptest.NewRecorder()
		handler.ServeHTTP(response, request)
		if response.Code != test.status {
			t.Errorf("%s %s returned %d, expected %d", test.method, test.path, response.Code, test.status)
		}
	}
}

func TestPeerAdmitsOnlyItsOwnedAddressAndClusterSubnet(t *testing.T) {
	peer := controlNetwork{member: netip.MustParseAddr("10.247.15.11"),
		subnet: netip.MustParsePrefix("10.247.15.0/24")}
	address, ok := peer.listen("0.0.0.0:2377", "10.247.15.11:2377")
	if !ok || address != "10.247.15.11:2377" || !peer.owns(address) {
		t.Fatal("peer did not bind its admitted IPv4 address")
	}
	if !peer.permits("10.247.15.12:2377") || peer.owns("10.247.15.12:2377") {
		t.Fatal("private sibling lease was not distinguished from node ownership")
	}
	for _, remote := range []string{"10.247.16.12:2377", "127.0.0.1:2377", "10.247.15.12:2378", "0.0.0.0:2377"} {
		if peer.permits(remote) {
			t.Errorf("out-of-scope control destination admitted: %s", remote)
		}
	}
}
