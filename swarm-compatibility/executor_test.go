package swarm

import (
	"context"
	"net/http"
	"testing"
	"time"
)

type canceledEngineTransport struct{}

func (canceledEngineTransport) RoundTrip(request *http.Request) (*http.Response, error) {
	return nil, request.Context().Err()
}

func TestEngineRequestReturnsUnwrappedContextErrors(t *testing.T) {
	engine := &engineClient{http: &http.Client{Transport: canceledEngineTransport{}}}
	canceled, cancel := context.WithCancel(context.Background())
	cancel()
	expired, release := context.WithDeadline(context.Background(), time.Now().Add(-time.Second))
	defer release()

	for _, ctx := range []context.Context{canceled, expired} {
		if err := engine.call(ctx, http.MethodGet, "/containers/task/json", nil, nil, http.StatusOK); err != ctx.Err() {
			t.Errorf("request error = %v, want unwrapped %v", err, ctx.Err())
		}
	}
}
