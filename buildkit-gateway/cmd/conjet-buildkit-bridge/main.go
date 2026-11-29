package main

import (
	"context"
	"flag"
	"fmt"
	"net"
	"os"
	"os/signal"
	"syscall"

	bridge "conjet.dev/buildkit-gateway"
)

func main() {
	var options bridge.EndpointOptions
	var address string
	flag.StringVar(&address, "listen", "", "fresh private Unix socket for this process")
	flag.StringVar(&options.NativeSocket, "native", "", "existing private native Docker socket")
	flag.StringVar(&options.Docker, "docker", "", "verified Docker CLI path")
	flag.StringVar(&options.DockerConfig, "docker-config", "", "private Docker CLI configuration")
	flag.StringVar(&options.Worker, "worker", "", "profile-owned pinned BuildKit worker")
	flag.StringVar(&options.ArchiveRoot, "archive-root", "", "private temporary export directory")
	flag.Parse()
	if address == "" || flag.NArg() != 0 {
		flag.Usage()
		os.Exit(64)
	}
	if err := run(address, options); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run(address string, options bridge.EndpointOptions) error {
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: address, Net: "unix"})
	if err != nil {
		return err
	}
	defer listener.Close()
	if err := os.Chmod(address, 0600); err != nil {
		return err
	}
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	return bridge.RunEndpoint(ctx, listener, options)
}
