package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"time"

	"github.com/testcontainers/testcontainers-go"
	tcexec "github.com/testcontainers/testcontainers-go/exec"
	"github.com/testcontainers/testcontainers-go/wait"
)

func run(image, prefix, startup, check string) (result error) {
	ctx, cancel := context.WithTimeout(context.Background(), 25*time.Second)
	defer cancel()
	cleanup := func(fn func(context.Context) error) {
		closeCtx, done := context.WithTimeout(context.Background(), 10*time.Second)
		defer done()
		result = errors.Join(result, fn(closeCtx))
	}

	name := prefix + "-net"
	network, err := testcontainers.GenericNetwork(ctx, testcontainers.GenericNetworkRequest{
		NetworkRequest: testcontainers.NetworkRequest{Driver: "bridge", Name: name},
	})
	if err != nil {
		return err
	}
	defer cleanup(network.Remove)

	launch := func(role string, cmd []string, strategy wait.Strategy, aliases ...string) (testcontainers.Container, error) {
		return testcontainers.GenericContainer(ctx, testcontainers.GenericContainerRequest{
			ContainerRequest: testcontainers.ContainerRequest{
				Image: image, Name: prefix + "-" + role, Cmd: cmd, Networks: []string{name},
				NetworkAliases: map[string][]string{name: aliases}, WaitingFor: strategy,
			},
			Started: true,
		})
	}
	terminate := func(workload testcontainers.Container) func(context.Context) error {
		return func(ctx context.Context) error {
			return workload.Terminate(ctx, testcontainers.StopTimeout(time.Second))
		}
	}
	server, err := launch("server", []string{"/bin/sh", "-ec", startup},
		wait.ForLog("conjet-fixture-ready").WithStartupTimeout(8*time.Second), "fixture-peer")
	if server != nil {
		defer cleanup(terminate(server))
	}
	if err != nil {
		return err
	}
	client, err := launch("client", []string{"/bin/sleep", "45"}, nil)
	if client != nil {
		defer cleanup(terminate(client))
	}
	if err != nil {
		return err
	}
	code, stream, err := client.Exec(ctx, []string{"/bin/sh", "-ec", check}, tcexec.Multiplexed())
	if err != nil {
		return err
	}
	output, err := io.ReadAll(io.LimitReader(stream, 256))
	if err != nil {
		return err
	}
	if code != 19 || string(output) != "conjet-sdk-canary\n" {
		return fmt.Errorf("unexpected Testcontainers exec: %d %q", code, output)
	}
	return nil
}

func main() {
	if len(os.Args) != 5 {
		fmt.Fprintln(os.Stderr, "expected image, prefix and two fixture commands")
		os.Exit(2)
	}
	if err := run(os.Args[1], os.Args[2], os.Args[3], os.Args[4]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	fmt.Println("fixture-complete")
}
