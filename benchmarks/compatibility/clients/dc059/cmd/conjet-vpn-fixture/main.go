package main

import (
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/signal"
	"syscall"

	fixture "conjet.dev/wireguard-fixture"
)

func main() {
	if len(os.Args) != 1 {
		os.Exit(64)
	}
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func run() error {
	routes, err := fixture.NewHTTPRoutes()
	if err != nil {
		return err
	}
	defer routes.Close()
	receipt := json.NewEncoder(os.Stdout)
	if err := receipt.Encode(routes.Ports()); err != nil {
		return err
	}
	interrupt := make(chan os.Signal, 1)
	signal.Notify(interrupt, syscall.SIGINT, syscall.SIGTERM)
	defer signal.Stop(interrupt)
	closed := make(chan struct{})
	go func() {
		_, _ = io.ReadAll(io.LimitReader(os.Stdin, 1))
		close(closed)
	}()
	select {
	case <-interrupt:
	case <-closed:
	}
	return receipt.Encode(routes.Witness())
}
