package swarm

import (
	"github.com/moby/moby/v2/daemon/libnetwork/cnmallocator"
	"github.com/moby/swarmkit/v2/manager/allocator/networkallocator"
)

func overlayAllocator() networkallocator.Provider {
	return cnmallocator.NewProvider(nil)
}
