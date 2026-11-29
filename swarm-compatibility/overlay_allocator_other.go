//go:build !linux

package swarm

import "github.com/moby/swarmkit/v2/manager/allocator/networkallocator"

func overlayAllocator() networkallocator.Provider {
	return nil
}
