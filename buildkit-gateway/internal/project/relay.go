// Package project handles on-demand host binds for the Lima Docker socket.
package project

import (
	"bufio"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"sync"
	"time"

	"golang.org/x/sys/unix"
)

const guestRoot = "/run/conjet-projects/"

// Only the host's Rust service validates and reopens the complete grant.
// The proxy reads these fields to restore a mount or report its source.
type sourceInfo struct {
	Source   string
	File     bool
	ReadOnly bool `json:"read_only"`
}

func (g sourceInfo) path(id string) string {
	if g.File {
		return guestRoot + id + "/source"
	}
	return guestRoot + id
}

type mount struct {
	ID     string
	Grant  json.RawMessage
	cancel context.CancelFunc
	done   <-chan struct{}
}

func (m *mount) close() {
	if m.cancel != nil {
		m.cancel()
		<-m.done
		m.cancel = nil
	}
}

func (m *mount) live() bool {
	if m.cancel == nil {
		return false
	}
	select {
	case <-m.done:
		return false
	default:
		return true
	}
}

// Only fixed commands, generated hex identifiers and enum values go over SSH.
func (p *proxy) ssh(ctx context.Context, command string) *exec.Cmd {
	return exec.CommandContext(ctx, "/usr/bin/ssh", "-F", filepath.Join(p.home, "x/ssh.config"), "-T",
		"-o", "ForwardAgent=no", "-o", "ControlMaster=no", "-o", "ControlPersist=no",
		"-o", "BatchMode=yes", "-o", "ConnectTimeout=5", "lima-x", command)
}

// Read the bundled executable over the unused private port. Wait until
// the guest has opened it before sending anything. SSH still authenticates
// the command and carries the expected length and digest.
const openUploadPort = `device=
for name in /sys/class/virtio-ports/vport*/name; do
    read -r port < "$name"
    if [ "$port" = conjet.bind.0 ]; then
        path=${name%/name}
        device=/dev/${path##*/}
        break
    fi
done
test -c "$device"
test ! -L "$device"
exec 3<>"$device"
printf B >&3`

func uploadHelper(control io.Writer, data net.Conn, guest io.Reader) error {
	if data != nil {
		var start [1]byte
		if _, err := io.ReadFull(data, start[:]); err != nil || start[0] != 'B' {
			return errors.New("guest upload port unavailable")
		}
		control = data
	}
	_, err := io.Copy(control, guest)
	return err
}

// Install the verified static relay once per VM, in guest tmpfs.
// The guest disk and image are unchanged.
func (p *proxy) prepare(ctx context.Context, slot *port, data net.Conn) error {
	p.upload.Lock()
	defer p.upload.Unlock()
	if p.ready {
		return nil
	}
	guest, err := os.Open(filepath.Join(p.tools, "conjet-bind-linux-amd64"))
	if err != nil {
		return err
	}
	defer guest.Close()
	digest := sha256.New()
	size, err := io.Copy(digest, guest)
	if err != nil {
		return err
	}
	if _, err = guest.Seek(0, 0); err != nil {
		return err
	}
	// Publish only a complete, verified file. A cancelled upload can be
	// retried in this VM. The first port reuses this same SSH session.
	receive := fmt.Sprintf("head -c %d", size)
	if data != nil {
		receive = openUploadPort + "\n" + receive + " <&3"
	}
	script := fmt.Sprintf(`sudo -n sh -ec 'umask 077
dir=/run/conjet-projects
test ! -L "$dir"
mkdir -p -m 700 "$dir"
cd "$dir"
test "$(stat -c %%u:%%a .)" = 0:700
tmp=$(mktemp ./relay.XXXXXXXX)
trap "rm -f $tmp" EXIT
%s > "$tmp"
echo "%x  $tmp" | sha256sum -c - >/dev/null
chmod 700 "$tmp"
mv -f "$tmp" relay'`, receive, digest.Sum(nil))
	if slot == nil {
		cmd := p.ssh(ctx, script)
		cmd.Stdin = guest
		cmd.Stderr = os.Stderr
		err = cmd.Run()
	} else {
		err = slot.launch(ctx, p, script, func(control io.Writer) error {
			return uploadHelper(control, data, guest)
		})
	}
	if err != nil {
		return fmt.Errorf("install guest bind relay: %w", err)
	}
	p.ready = true
	return nil
}

// Both engines use the exact same descriptor-based authorization and FUSE
// server. The two subprocesses communicate directly through a socketpair.
func (p *proxy) start(ctx context.Context, peer *net.UnixConn, m *mount, source string, ro bool) (string, error) {
	ctx, timeout := context.WithTimeout(ctx, 25*time.Second)
	defer timeout()
	if len(m.ID) != 32 {
		return "", errors.New("invalid mount ID")
	}
	if _, err := hex.DecodeString(m.ID); err != nil {
		return "", err
	}
	if err := p.warmup.claim(ctx); err != nil {
		return "", err
	}
	slot, host := p.reserve()
	var guest *os.File
	if slot != nil {
		defer func() {
			if slot != nil {
				slot.Unlock()
			}
		}()
	} else {
		pair, err := unix.Socketpair(unix.AF_UNIX, unix.SOCK_STREAM, 0)
		if err != nil {
			return "", err
		}
		host, guest = os.NewFile(uintptr(pair[0]), "host"), os.NewFile(uintptr(pair[1]), "guest")
		defer guest.Close()
	}
	defer host.Close()
	args := []string{"native", "docker-project-bind", "--source", source}
	mode := "rw"
	if ro {
		mode = "ro"
		args = append(args, "--read-only")
	}
	if p.removable {
		args = append(args, "--removable")
	}
	if peer == nil {
		args = append(args, "--restore", string(m.Grant))
	}
	life, cancel := context.WithCancel(p.ctx)
	ok := false
	done := make(chan struct{})
	var workers sync.WaitGroup
	defer func() {
		if !ok {
			cancel()
			workers.Wait()
		}
	}()
	server := exec.CommandContext(life, filepath.Join(p.tools, "Conjet Core"), args...)
	server.ExtraFiles = []*os.File{host}
	server.Stderr = os.Stderr
	if peer != nil {
		client, err := peer.File()
		if err != nil {
			return "", err
		}
		defer client.Close()
		server.ExtraFiles = append(server.ExtraFiles, client)
	}
	output, err := server.StdoutPipe()
	if err != nil {
		return "", err
	}
	if err = server.Start(); err != nil {
		return "", err
	}
	host.Close()
	stop := context.AfterFunc(ctx, cancel)
	defer stop()
	workers.Add(1)
	go func() { defer workers.Done(); defer cancel(); _ = server.Wait() }()
	reader := bufio.NewReaderSize(output, 8192)
	line, err := reader.ReadSlice('\n')
	var grant sourceInfo
	if err != nil || json.Unmarshal(line, &grant) != nil {
		return "", errors.New("bind source must be in the local client's project or an approved shared folder")
	}
	m.Grant = append(json.RawMessage(nil), line...)
	if err = p.prepare(ctx, slot, nil); err != nil {
		return "", err
	}
	if slot != nil {
		if err = slot.attach(ctx, p, m.ID, mode); err != nil {
			return "", err
		}
		slot = nil // acknowledgement owns the lock
	} else {
		relay := p.ssh(life, "sudo -n "+guestRoot+"relay "+m.ID+" "+mode)
		relay.Stdin = guest
		relay.Stdout = guest
		relay.Stderr = os.Stderr
		if err = relay.Start(); err != nil {
			return "", err
		}
		guest.Close()
		workers.Add(1)
		go func() { defer workers.Done(); defer cancel(); _ = relay.Wait() }()
	}
	if status, err := reader.ReadString('\n'); err != nil || status != "ready\n" || !stop() {
		return "", errors.New("guest project mount unavailable")
	}
	ok = true
	m.cancel = cancel
	m.done = done
	go func() { workers.Wait(); close(done) }()
	return grant.path(m.ID), nil
}

func newMount() *mount {
	var id [16]byte
	rand.Read(id[:])
	return &mount{ID: hex.EncodeToString(id[:])}
}
