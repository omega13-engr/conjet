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

func TestTaskStopGraceSeconds(t *testing.T) {
	if seconds, err := stopGraceSeconds(&api.ContainerSpec{}); err != nil || seconds != 5 {
		t.Fatalf("unspecified stop grace changed: %d %v", seconds, err)
	}
	for _, test := range []struct {
		duration time.Duration
		seconds  int
		valid    bool
	}{
		{0, 0, true}, {time.Millisecond, 1, true}, {2 * time.Second, 2, true},
		{30 * time.Second, 30, true}, {-time.Second, 0, false}, {31 * time.Second, 0, false},
	} {
		seconds, err := stopGraceSeconds(&api.ContainerSpec{StopGracePeriod: types.DurationProto(test.duration)})
		if (err == nil) != test.valid || seconds != test.seconds {
			t.Errorf("grace %v: got %d, %v", test.duration, seconds, err)
		}
	}
}

type capacityTransport struct{}

func (capacityTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	code := http.StatusConflict
	if req.Method == http.MethodGet {
		code = http.StatusNotFound
	}
	return &http.Response{StatusCode: code, Body: http.NoBody}, nil
}

func TestPreparePreservesCapacityConflict(t *testing.T) {
	c := controller{
		engine: &engineClient{http: &http.Client{Transport: capacityTransport{}}},
		task: &api.Task{ID: "fixture", Spec: api.TaskSpec{
			Runtime: &api.TaskSpec_Container{Container: &api.ContainerSpec{Image: "fixture"}},
		}},
	}
	if err := c.Prepare(context.Background()); err != (engineHTTPError{http.StatusConflict}) {
		t.Fatalf("prepare error = %v, want capacity conflict", err)
	}
}
