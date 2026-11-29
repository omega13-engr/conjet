package swarm

import (
	"bytes"
	"io"
	"net/http"
	"strings"
)

func (e *engineClient) relayContainer(w http.ResponseWriter, r *http.Request) {
	if e == nil || e.lease == "" {
		http.NotFound(w, r)
		return
	}
	const maxBody = 16 << 10
	data, err := io.ReadAll(io.LimitReader(r.Body, maxBody+1))
	if err != nil || len(data) > maxBody {
		http.Error(w, "invalid private peer workload request", http.StatusBadRequest)
		return
	}
	route := strings.TrimPrefix(r.URL.EscapedPath(), "/v1.44")
	target := "http://conjet-native/v1.44" + route
	if r.URL.RawQuery != "" {
		target += "?" + r.URL.RawQuery
	}
	outbound, err := http.NewRequestWithContext(r.Context(), r.Method, target, bytes.NewReader(data))
	if err != nil {
		http.Error(w, "invalid private peer workload target", http.StatusBadRequest)
		return
	}
	outbound.Header.Set("Authorization", "Bearer "+e.lease)
	outbound.Header.Set("Content-Type", r.Header.Get("Content-Type"))
	reply, err := e.http.Do(outbound)
	if err != nil {
		http.Error(w, "private peer workload engine is unavailable", http.StatusServiceUnavailable)
		return
	}
	defer reply.Body.Close()
	const maxResponse = 1 << 20
	body, err := io.ReadAll(io.LimitReader(reply.Body, maxResponse+1))
	if err != nil || len(body) > maxResponse {
		http.Error(w, "invalid private peer workload reply", http.StatusBadGateway)
		return
	}
	if header := reply.Header.Get("Content-Type"); header != "" {
		w.Header().Set("Content-Type", header)
	}
	w.WriteHeader(reply.StatusCode)
	if len(body) != 0 {
		_, _ = w.Write(body)
	}
}
