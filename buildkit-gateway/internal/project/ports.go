package project

import (
	"context"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"time"
)

// A port is never shared by two grants. Hold the lock from socket
// acquisition until the guest has closed the previous FUSE mount.
type port struct {
	sync.Mutex
	index   int
	cancel  context.CancelFunc
	control io.WriteCloser
	ack     io.ReadCloser
	expiry  *time.Timer
}

// Only the first successful Docker info response prepares a worker. If container
// creation wins the race, it uses the normal on-demand path.
// No client descriptor, mount key or host source is passed to the worker here.
type warmup struct {
	once sync.Once
	done chan struct{}
}

func (w *warmup) begin(prepare func()) {
	w.once.Do(func() {
		w.done = make(chan struct{})
		go func() {
			defer close(w.done)
			prepare()
		}()
	})
}

func (w *warmup) claim(ctx context.Context) error {
	w.once.Do(func() {}) // Skip speculative setup if real work arrived first.
	if w.done == nil {
		return ctx.Err()
	}
	select {
	case <-w.done:
	case <-ctx.Done():
	}
	return ctx.Err()
}

func (p *proxy) prepareWorker() {
	// Profiles with no private virtio transport stay entirely on demand.
	info, err := os.Lstat(filepath.Join(p.home, "b0.sock"))
	if err != nil || info.Mode()&os.ModeSocket == 0 || p.ctx.Err() != nil {
		return
	}
	slot := &p.ports[0]
	slot.Lock()
	defer slot.Unlock()
	ctx, cancel := context.WithTimeout(p.ctx, 5*time.Second)
	defer cancel()
	// A failed transfer leaves p.ready false. Retry from the first
	// authorized mount, with its own request deadline.
	if p.prepare(ctx, slot) == nil && slot.cancel != nil {
		slot.retireAfter(time.Minute)
	}
}

func (p *proxy) reserve() (*port, *os.File) {
	for i := range p.ports {
		slot := &p.ports[i]
		if !slot.TryLock() {
			continue
		}
		name := filepath.Join(p.home, fmt.Sprintf("b%d.sock", i))
		conn, err := net.DialUnix("unix", nil, &net.UnixAddr{Name: name, Net: "unix"})
		if err == nil {
			file, err := conn.File()
			conn.Close()
			if err == nil {
				slot.index = i
				return slot, file
			}
		}
		slot.Unlock()
	}
	return nil, nil
}

func (s *port) stop() {
	if s.cancel != nil {
		s.cancel()
		s.control.Close()
		s.ack.Close()
		s.cancel = nil
	}
}

func (s *port) launch(ctx context.Context, p *proxy, script string, guest io.Reader) error {
	life, cancel := context.WithCancel(p.ctx)
	command := "exec sudo -n " + guestRoot + "relay port " + strconv.Itoa(s.index)
	if guest != nil {
		command = script + " && " + command
	}
	worker := p.ssh(life, command)
	worker.Stderr = os.Stderr
	control, err := worker.StdinPipe()
	if err != nil {
		cancel()
		return err
	}
	ack, err := worker.StdoutPipe()
	if err != nil {
		cancel()
		control.Close()
		return err
	}
	if err = worker.Start(); err != nil {
		cancel()
		return err
	}
	s.control, s.ack, s.cancel = control, ack, cancel
	go func() { _ = worker.Wait() }()
	stop := context.AfterFunc(ctx, cancel)
	if guest != nil {
		_, err = io.Copy(control, guest)
	}
	var ready [1]byte
	if err == nil {
		_, err = io.ReadFull(ack, ready[:])
	}
	if !stop() || err != nil || ready[0] != 'Y' {
		s.stop()
		return fmt.Errorf("guest mount helper did not confirm readiness")
	}
	return nil
}

func (s *port) attach(ctx context.Context, p *proxy, key, mode string) error {
	if s.expiry != nil && !s.expiry.Stop() {
		s.stop()
	}
	s.expiry = nil
	// An idle SSH session can have ended. Retry only if no part of the
	// lease was delivered. Never replay a partially accepted mount.
	for {
		reused := s.cancel != nil
		if !reused {
			if err := s.launch(ctx, p, "", nil); err != nil {
				return err
			}
		}
		n, err := fmt.Fprintln(s.control, key, mode)
		if err == nil {
			break
		}
		s.stop()
		if !reused || n != 0 {
			return err
		}
	}
	go func() {
		defer s.Unlock()
		var b [1]byte
		if _, err := io.ReadFull(s.ack, b[:]); err != nil || b[0] != 'D' {
			s.stop()
			return
		}
		s.retireAfter(10 * time.Second)
	}()
	return nil
}

// Called with the port locked. An expired timer cannot retire a new lease.
func (s *port) retireAfter(delay time.Duration) {
	var expiry *time.Timer
	expiry = time.AfterFunc(delay, func() {
		s.Lock()
		defer s.Unlock()
		if s.expiry == expiry {
			s.stop()
		}
	})
	s.expiry = expiry
}
