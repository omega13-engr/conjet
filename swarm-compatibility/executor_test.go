package swarm

import (
	"context"
	"net/http"
	"testing"
	"time"

	"github.com/gogo/protobuf/types"
	"github.com/moby/swarmkit/v2/api"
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

func TestTaskInitAndFileCleanup(t *testing.T) {
	if _, present := taskHostConfig(&api.ContainerSpec{})["Init"]; present {
		t.Fatal("an omitted init must retain the engine default")
	}
	for _, enabled := range []bool{false, true} {
		host := taskHostConfig(&api.ContainerSpec{
			Init:    &types.BoolValue{Value: enabled},
			Configs: []*api.ConfigReference{{}},
		})
		if host["NetworkMode"] != "none" || host["Init"] != enabled || host["AutoRemove"] != true {
			t.Fatalf("unexpected task configuration: %v", host)
		}
	}
}
