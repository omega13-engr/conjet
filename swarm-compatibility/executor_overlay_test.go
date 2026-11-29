package swarm

import (
	"context"
	"testing"

	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/manager/scheduler"
)

func TestNetworkSchedulerRequiresAWorkerWithAnOverlayGateway(t *testing.T) {
	var filter scheduler.PluginFilter
	task := &api.Task{Networks: []*api.NetworkAttachment{
		{Network: &api.Network{DriverState: &api.Driver{Name: "overlay"}}},
	}}
	if !filter.SetTask(task) {
		t.Fatal("SwarmKit did not apply the network-driver filter")
	}
	for _, worker := range []struct {
		engine *engineClient
		want   bool
	}{
		{nil, false},
		{&engineClient{}, false},
		{&engineClient{lease: "owned"}, true},
	} {
		executor := &nativeExecutor{engine: worker.engine}
		description, err := executor.Describe(context.Background())
		if err != nil {
			t.Fatal(err)
		}
		if observed := filter.Check(&scheduler.NodeInfo{Node: &api.Node{Description: description}}); observed != worker.want {
			t.Fatalf("overlay worker scheduling result is %v, expected %v", observed, worker.want)
		}
	}
}
