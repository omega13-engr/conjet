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
	cpus := flag.Int64("cpus", 4, "number of guest CPUs")
	memory := flag.Int64("memory-mib", 4096, "dynamic guest memory capacity in MiB")
	flag.Parse()
	if *listen == "" || *native == "" || *root == "" || flag.NArg() != 0 {
		flag.Usage()
		os.Exit(64)
	}
	err := run(*listen, *native, *root, *cpus, *memory)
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
