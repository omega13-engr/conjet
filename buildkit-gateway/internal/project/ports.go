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

func (s *port) launch(p *proxy, prefix string) error {
	ctx, cancel := context.WithCancel(p.ctx)
	worker := p.ssh(ctx, prefix+"exec sudo -n "+guestRoot+"relay port "+strconv.Itoa(s.index))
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
	return nil
}

func (s *port) bootstrap(ctx context.Context, p *proxy, script string, guest io.Reader) error {
	if err := s.launch(p, script+" && printf Y && "); err != nil {
		return err
	}
	stop := context.AfterFunc(ctx, s.cancel)
	_, err := io.Copy(s.control, guest)
	var ready [1]byte
	if err == nil {
		_, err = io.ReadFull(s.ack, ready[:])
	}
	if !stop() || err != nil || ready[0] != 'Y' {
		s.stop()
		return fmt.Errorf("failed to stage the guest mount helper")
	}
	return nil
}

func (s *port) attach(p *proxy, key, mode string) error {
	if s.expiry != nil && !s.expiry.Stop() {
		s.stop()
	}
	s.expiry = nil
	if s.cancel == nil {
		if err := s.launch(p, ""); err != nil {
			return err
		}
	}
	if _, err := fmt.Fprintln(s.control, key, mode); err != nil {
		s.stop()
		return err
	}
	go func() {
		defer s.Unlock()
		var b [1]byte
		if _, err := io.ReadFull(s.ack, b[:]); err != nil || b[0] != 'D' {
			s.stop()
			return
		}
		var expiry *time.Timer
		expiry = time.AfterFunc(10*time.Second, func() {
			s.Lock()
			defer s.Unlock()
			if s.expiry == expiry {
				s.stop()
			}
		})
		s.expiry = expiry
	}()
	return nil
}
