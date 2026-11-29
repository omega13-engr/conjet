package main

import (
	"context"
	"flag"
	"fmt"
	"net"
	"os"
	"os/signal"
	"syscall"

	"conjet.dev/swarm"
)

func main() {
	listen := flag.String("listen", "", "fresh private Unix socket")
	native := flag.String("native", "", "profile's native engine Unix socket")
	root := flag.String("state", "", "private profile state directory")
	peers := flag.String("peer-leases", "", "private lease file for a native Swarm peer gateway")
	cpus := flag.Int64("cpus", 4, "number of guest CPUs")
	memory := flag.Int64("memory-mib", 4096, "dynamic guest memory capacity in MiB")
	flag.Parse()
	if *native == "" || flag.NArg() != 0 ||
		(*peers == "" && (*listen == "" || *root == "")) ||
		(*peers != "" && (*listen != "" || *root != "")) {
		flag.Usage()
		os.Exit(64)
	}
	var err error
	if *peers == "" {
		err = run(*listen, *native, *root, *cpus, *memory)
	} else {
		err = runPeerGateway(*native, *peers)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(listen, native, root string, cpus, memory int64) error {
	socket, err := net.ListenUnix("unix", &net.UnixAddr{Name: listen, Net: "unix"})
	if err != nil {
		return err
	}
	defer socket.Close()
	if err := os.Chmod(listen, 0600); err != nil {
		return err
	}
	ctx, cancel := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer cancel()
	return swarm.RunProfile(ctx, socket, native, root, cpus, memory<<20)
}

func runPeerGateway(native, peers string) error {
	listener, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		return err
	}
	defer listener.Close()
	ctx, cancel := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer cancel()
	return swarm.RunPeerGateway(ctx, listener, native, peers, func(port uint16) error {
		_, err := fmt.Fprintln(os.Stdout, port)
		return err
	})
}
