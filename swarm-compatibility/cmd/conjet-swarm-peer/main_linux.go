package main

import (
	"context"
	"flag"
	"fmt"
	"net/netip"
	"os"
	"os/signal"
	"syscall"

	swarm "conjet.dev/swarm"
)

func main() {
	state := flag.String("state", "", "private node state volume")
	memberValue := flag.String("member", "", "owned IPv4 cluster address")
	subnetValue := flag.String("subnet", "", "private cluster subnet")
	management := flag.String("management-interface", "", "separate native management bridge interface")
	port := flag.Uint("management-port", 0, "management TCP port")
	check := flag.String("check-peer", "", "check one private cluster peer's control listener")
	workerPort := flag.Uint("worker-port", 0, "owned Linux-to-native engine relay")
	coordinator := flag.Bool("coordinator", false, "own the private overlay data plane")
	election := flag.Uint("election-tick", 0, "control-only Raft election ticks (2–10, 0 uses SwarmKit default)")
	flag.Parse()

	member, badMember := netip.ParseAddr(*memberValue)
	subnet, badSubnet := netip.ParsePrefix(*subnetValue)
	if badMember != nil || badSubnet != nil || flag.NArg() != 0 {
		flag.Usage()
		os.Exit(64)
	}
	if *check != "" {
		if *state != "" || *management != "" || *port != 0 || *election != 0 {
			flag.Usage()
			os.Exit(64)
		}
		remote, invalid := netip.ParseAddr(*check)
		if invalid != nil {
			flag.Usage()
			os.Exit(64)
		}
		if err := swarm.CheckPeer(subnet, member, remote); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
	if *state == "" || *management == "" || *port < 1024 || *port > 65535 || *workerPort > 65535 || (*coordinator && *workerPort == 0) {
		flag.Usage()
		os.Exit(64)
	}
	ctx, cancel := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer cancel()
	options := swarm.PeerOptions{ElectionTick: *election}
	if err := options.RunPeer(ctx, *state, *management, uint16(*port), member, subnet,
		os.Getenv("CONJET_SWARM_PEER_CONTROL"), uint16(*workerPort), os.Getenv("CONJET_SWARM_PEER_ENGINE"), *coordinator); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
