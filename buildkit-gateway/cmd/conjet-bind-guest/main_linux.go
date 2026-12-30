// Command conjet-bind-guest relays FUSE requests over a private virtio
// port or the VM's management stream. It never receives host paths.
package main

import (
	"bufio"
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"golang.org/x/sys/unix"
)

var le = binary.LittleEndian

// The native host service uses the mapped root of the ARM64 guest. Docker
// inside this guest uses an ordinary Linux UID and GID instead.
const idBase = 100000
const limit = 68 * 1024

// Bound a complete exchange, including partial reads. A disconnected host
// must release pending guest I/O even if only a header made it through.
func receive(input, output *os.File, frame []byte, unique uint64) (int, error) {
	fd := int(input.Fd())
	deadline := time.Now().Add(5 * time.Second)
	poll := []unix.PollFd{{Fd: int32(fd), Events: unix.POLLIN}}
	// There is exactly one outstanding request. Read the header and payload
	// together. A virtio port is not a pipe and may split a page on reads.
	used, size := 0, 16
	for used < size {
		left := time.Until(deadline)
		if left <= 0 {
			return 0, fmt.Errorf("%w after %d of %d bytes", os.ErrDeadlineExceeded, used, size)
		}
		count, err := unix.Poll(poll, min(25, int(left.Milliseconds())+1))
		if err == unix.EINTR {
			continue
		}
		if err != nil {
			return 0, err
		}
		if count == 0 {
			continue
		}
		n, err := unix.Read(fd, frame[used:(used/4096+1)*4096])
		if err == unix.EINTR || err == unix.EAGAIN {
			continue
		}
		if err != nil {
			return 0, err
		}
		if n == 0 {
			return 0, io.EOF
		}
		used += n
		if used >= 16 {
			size = int(le.Uint32(frame))
			if size < used || size > len(frame) || le.Uint64(frame[8:]) != unique {
				return 0, fmt.Errorf("bad FUSE reply")
			}
		}
		if used < size && used%4096 == 0 {
			if _, err = output.Write([]byte("+")); err != nil {
				return 0, err
			}
		}
	}
	return size, nil
}

func relay(dev int, input, output *os.File, readOnly bool) error {
	poll := []unix.PollFd{{Fd: int32(input.Fd()), Events: unix.POLLIN}, {Fd: int32(dev), Events: unix.POLLIN}}
	frame := make([]byte, limit)
	if _, err := output.Write([]byte("R")); err != nil {
		return err
	}
	for {
		if _, err := unix.Poll(poll, -1); err == unix.EINTR {
			continue
		} else if err != nil {
			return err
		}
		if poll[0].Revents != 0 {
			return nil
		}
		n, err := unix.Read(dev, frame)
		if err == unix.EINTR || err == unix.EAGAIN {
			continue
		}
		if err != nil {
			return err
		}
		if n < 40 || int(le.Uint32(frame)) != n {
			return fmt.Errorf("bad FUSE request")
		}
		op := le.Uint32(frame[4:])
		// Neither operation needs a reply or updates the host's bounded node table.
		if op == 2 || op == 42 {
			continue
		}
		unique := le.Uint64(frame[8:])
		for _, pos := range []int{24, 28} {
			id := le.Uint32(frame[pos:])
			if id < 65536 {
				id += idBase
			} else {
				id = ^uint32(0)
			}
			le.PutUint32(frame[pos:], id)
		}
		// The virtio console can accept only part of a large FUSE_WRITE.
		for sent := 0; sent < n; {
			k, err := unix.Write(int(output.Fd()), frame[sent:n])
			if err == unix.EINTR {
				continue
			}
			if err != nil {
				return err
			}
			if k == 0 {
				return io.ErrShortWrite
			}
			sent += k
		}
		size := 16
		if readOnly && (op == 18 || op == 29) {
			// RELEASE and RELEASEDIR only drop read-only handles. The host
			// processes these in order before the next request, with no reply.
			le.PutUint32(frame, uint32(size))
			le.PutUint32(frame[4:], 0)
		} else {
			size, err = receive(input, output, frame, unique)
			if err != nil {
				return fmt.Errorf("FUSE operation %d: %w", op, err)
			}
		}
		if le.Uint32(frame[4:]) == 0 {
			offset := 0
			switch op {
			case 1, 9, 35:
				offset = 16 + 40 // LOOKUP, MKDIR, CREATE: fuse_entry_out
			case 3, 4:
				offset = 16 + 16 // GETATTR, SETATTR: fuse_attr_out
			}
			if offset != 0 {
				if size < offset+76 {
					return fmt.Errorf("short FUSE attributes")
				}
				for _, pos := range []int{offset + 68, offset + 72} {
					id := le.Uint32(frame[pos:])
					if id < idBase || id >= idBase+65536 {
						return fmt.Errorf("unmapped owner")
					}
					le.PutUint32(frame[pos:], id-idBase)
				}
			}
		}
		if _, err = unix.Write(dev, frame[:size]); err != nil && err != unix.ENOENT {
			return err
		}
	}
}

func mount(key, mode string, input, output *os.File) error {
	id, err := hex.DecodeString(key)
	if err != nil || len(id) != 16 {
		return fmt.Errorf("invalid mount ID")
	}
	path := "/run/conjet-projects/" + hex.EncodeToString(id)
	flags := uintptr(unix.MS_NODEV | unix.MS_NOSUID | unix.MS_NOEXEC)
	switch mode {
	case "ro":
		flags |= unix.MS_RDONLY
	case "rw":
	default:
		return fmt.Errorf("invalid mode")
	}
	dev, err := unix.Open("/dev/fuse", unix.O_RDWR|unix.O_CLOEXEC|unix.O_NONBLOCK|unix.O_NOFOLLOW, 0)
	if err != nil {
		return err
	}
	defer unix.Close(dev)
	if err = os.Mkdir(path, 0700); err != nil {
		return err
	}
	defer os.Remove(path)
	opts := "fd=" + strconv.Itoa(dev) + ",rootmode=40000,user_id=0,group_id=0,allow_other,default_permissions"
	if err = unix.Mount("conjet", path, "fuse", flags, opts); err != nil {
		return err
	}
	defer unix.Unmount(path, unix.MNT_DETACH)
	return relay(dev, input, output, mode == "ro")
}

// A warm worker owns no filesystem between leases. The host only hands
// the port to another container after receiving the unmount acknowledgement.
func worker(index string) error {
	paths, err := filepath.Glob("/sys/class/virtio-ports/vport*/name")
	if err != nil {
		return err
	}
	var device string
	for _, path := range paths {
		data, err := os.ReadFile(path)
		if err == nil && strings.TrimSpace(string(data)) == "conjet.bind."+index {
			device = "/dev/" + filepath.Base(filepath.Dir(path))
			break
		}
	}
	if device == "" {
		return fmt.Errorf("missing bind port %s", index)
	}
	// Confirm that the verified executable started and located the port.
	// Do not open a device or create a mount until a lease arrives.
	if _, err := os.Stdout.Write([]byte("Y")); err != nil {
		return err
	}
	scanner := bufio.NewScanner(os.Stdin)
	for scanner.Scan() {
		key, mode, ok := strings.Cut(scanner.Text(), " ")
		if !ok {
			return fmt.Errorf("invalid lease")
		}
		port, err := os.OpenFile(device, os.O_RDWR|unix.O_NOFOLLOW, 0)
		if err != nil {
			return err
		}
		err = mount(key, mode, port, port)
		port.Close()
		if err != nil && err != io.EOF {
			return err
		}
		if _, err = os.Stdout.Write([]byte("D")); err != nil {
			return err
		}
	}
	return scanner.Err()
}

func run() error {
	if len(os.Args) != 3 {
		return fmt.Errorf("expected lease or port")
	}
	if os.Args[1] == "port" {
		return worker(os.Args[2])
	}
	return mount(os.Args[1], os.Args[2], os.Stdin, os.Stdout)
}

func main() {
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
