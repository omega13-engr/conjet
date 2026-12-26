package main

import (
	"context"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"os/signal"
	"syscall"

	bridge "conjet.dev/buildkit-gateway"
)

func main() {
	var options bridge.EndpointOptions
	var address, watch string
	flag.StringVar(&watch, "watch", "", "watch live solves on the profile's Docker socket")
	flag.StringVar(&address, "listen", "", "fresh private Unix socket for this process")
	flag.StringVar(&options.NativeSocket, "native", "", "existing private native Docker socket")
	flag.StringVar(&options.Docker, "docker", "", "verified Docker CLI path")
	flag.StringVar(&options.DockerConfig, "docker-config", "", "private Docker CLI configuration")
	flag.StringVar(&options.Worker, "worker", "", "profile-owned pinned BuildKit worker")
	flag.StringVar(&options.ArchiveRoot, "archive-root", "", "private temporary export directory")
	flag.Parse()
	if watch != "" && flag.NFlag() == 1 && flag.NArg() == 0 {
		ctx, cancel := context.WithCancel(context.Background())
		defer cancel()
		// conjetd holds the write end only while this VM is running.
		go func() {
			_, _ = io.Copy(io.Discard, os.Stdin)
			cancel()
		}()
		if err := bridge.WatchBuildExits(ctx, watch, os.Stdout); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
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
