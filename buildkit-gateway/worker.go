package gateway

import (
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"
)

type localAddress string

func (a localAddress) Network() string { return "unix" }
func (a localAddress) String() string  { return string(a) }

// The Docker CLI already demultiplexes the approved worker exec transport.
// Closing this connection cancels and reaps the CLI in its companion's process group.
type workerConnection struct {
	input, output *os.File
	cancel        context.CancelFunc
	result        chan error
	once          sync.Once
}

func (c *workerConnection) Read(p []byte) (int, error)  { return c.output.Read(p) }
func (c *workerConnection) Write(p []byte) (int, error) { return c.input.Write(p) }
func (c *workerConnection) LocalAddr() net.Addr         { return localAddress("conjet-buildkit-bridge") }
func (c *workerConnection) RemoteAddr() net.Addr        { return localAddress("conjet-buildkit-worker") }
func (c *workerConnection) SetReadDeadline(t time.Time) error {
	return c.output.SetReadDeadline(t)
}
func (c *workerConnection) SetWriteDeadline(t time.Time) error {
	return c.input.SetWriteDeadline(t)
}
func (c *workerConnection) SetDeadline(t time.Time) error {
	return errors.Join(c.SetReadDeadline(t), c.SetWriteDeadline(t))
}

func (c *workerConnection) Close() error {
	c.once.Do(func() {
		c.cancel()
		c.input.Close()
		c.output.Close()
		<-c.result
	})
	return nil
}

type workerConfig struct {
	docker, config, socket, name string
}

func (w workerConfig) dial(profile context.Context) (net.Conn, error) {
	ctx, cancel := context.WithCancel(profile)
	command := exec.CommandContext(ctx, w.docker, "--config", w.config, "--host", "unix://"+w.socket,
		"container", "exec", "-i", w.name, "buildctl", "dial-stdio")
	command.Dir = w.config
	command.Env = []string{"HOME=" + w.config, "DOCKER_CONFIG=" + w.config, "PATH=/usr/bin:/bin"}
	command.WaitDelay = 3 * time.Second
	inputR, inputW, err := os.Pipe()
	if err != nil {
		cancel()
		return nil, err
	}
	outputR, outputW, err := os.Pipe()
	if err != nil {
		cancel()
		inputR.Close()
		inputW.Close()
		return nil, err
	}
	command.Stdin, command.Stdout, command.Stderr = inputR, outputW, io.Discard
	err = command.Start()
	inputR.Close()
	outputW.Close()
	if err != nil {
		cancel()
		inputW.Close()
		outputR.Close()
		return nil, fmt.Errorf("start pinned BuildKit worker stream: %w", err)
	}
	connection := &workerConnection{
		input: inputW, output: outputR, cancel: cancel, result: make(chan error, 1),
	}
	go func() {
		connection.result <- command.Wait()
	}()
	return connection, nil
}

func validateWorkerName(name string) bool {
	if !strings.HasPrefix(name, "buildx_buildkit_conjet-") || len(name) > 76 {
		return false
	}
	for _, c := range name {
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '_' || c == '-') {
			return false
		}
	}
	return true
}
