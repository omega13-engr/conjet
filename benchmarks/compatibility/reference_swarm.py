"""Real, independent Docker daemons on owned links inside one disposable guest."""
from contextlib import ExitStack, contextmanager
from pathlib import Path
import json
import re
import secrets
import subprocess
from tempfile import TemporaryDirectory
import time

from compatibility.identity import DockerConnection
from compatibility.workloads import ALPINE, ALPINE_CONFIG, ALPINE_DIGEST


class Node:
    def __init__(self, owner, index, root, bridge, group, fixture, archive):
        self.owner = owner
        self.address = '198.19.252.' + str(11 + index)
        self.socket = root / f'n{index}.sock'
        self.prefix = fixture + f'-{index}'
        self.network = self.prefix
        self.port = fixture[1:10] + str(index) + 'h'
        self.interface = fixture[1:10] + str(index) + 'p'
        self.space = '/run/' + self.prefix
        self.data = '/var/tmp/' + self.prefix
        self.remote_socket = self.space + '/d.sock'
        self.logs = root / f'n{index}.log'
        self.log = None
        self.process = None
        self.proxy = None
        self.group = group
        self.archive = archive
        self.connection = None
        self.owned = False
        self.port_owned = False
        self.fabric = fixture + 'f'
        self.port_namespace = None
        self.space_owned = False
        self.data_owned = False
        self.bridge = bridge

    def root(self, *args, **options):
        return self.owner.guest('sudo', '-n', *args, **options)

    def prepare(self):
        self.root('ip', 'netns', 'add', self.network)
        self.owned = True
        self.root('ip', 'link', 'add', self.port, 'type', 'veth', 'peer', 'name', self.interface)
        self.port_owned = True
        self.root('ip', 'link', 'set', self.interface, 'netns', self.network)
        self.root('ip', 'link', 'set', self.port, 'netns', self.fabric)
        self.port_namespace = self.fabric
        self.root('ip', '-n', self.fabric, 'link', 'set', self.port, 'master', self.bridge)
        self.root('ip', '-n', self.fabric, 'link', 'set', self.port, 'up')
        for link in ('lo', self.interface):
            self.root('ip', 'netns', 'exec', self.network, 'ip', 'link', 'set', link, 'up')
        self.root('ip', 'netns', 'exec', self.network, 'ip', 'address', 'add',
                  self.address + '/24', 'dev', self.interface)
        self.root('test', '!', '-e', self.space)
        self.root('install', '-d', '-m', '0750', '-o', 'root', '-g', self.group, self.space)
        self.space_owned = True
        self.root('test', '!', '-e', self.data)
        self.root('install', '-d', '-m', '0700', '-o', 'root', self.data)
        self.data_owned = True
        self.log = self.logs.open('xb')
        self.start()
        self.root(self.owner.remote_dir + '/docker/docker', '--host', 'unix://' + self.remote_socket,
                  'image', 'load', '--input', self.archive, timeout=40)
        image = json.loads(self.root(self.owner.remote_dir + '/docker/docker', '--host',
                                     'unix://' + self.remote_socket, 'image', 'inspect',
                                     '--format', '{{json .}}', self.owner.image))
        if image['Id'] not in (ALPINE_CONFIG, ALPINE_DIGEST) or image['Architecture'] != 'arm64':
            raise RuntimeError(f'Unexpected imported neutral image identity {image["Id"]}, {image["Architecture"]}')

    def daemon_pid(self):
        pid = self.root('cat', self.space + '/dockerd.pid', timeout=5)
        expected = self.owner.remote_dir + '/docker/dockerd'
        if (not pid.isdecimal() or int(pid) <= 1
                or self.root('readlink', f'/proc/{pid}/exe', timeout=5) != expected
                or self.root('ip', 'netns', 'identify', pid, timeout=5) != self.network):
            raise RuntimeError('refusing to control a process outside the node fixture')
        return pid

    def start(self):
        assert self.process is None and self.proxy is None
        offset = self.logs.stat().st_size
        dockerd = self.owner.remote_dir + '/docker/dockerd'
        path = f'PATH={self.owner.remote_dir}/docker:/usr/sbin:/usr/bin:/sbin:/bin'
        self.process = subprocess.Popen([
            self.owner.lima, '--tty=false', 'shell', '--workdir', '/tmp', 'r', 'sudo', '-n',
            # Switch only the network namespace. ip netns exec remounts
            # /sys and masks the disposable VM's cgroup v2 mount.
            'nsenter', '--net=/run/netns/' + self.network, '--', 'env', path, dockerd,
            '--host', 'unix://' + self.remote_socket, '--group', self.group,
            '--data-root', self.data, '--exec-root', self.space + '/exec',
            '--pidfile', self.space + '/dockerd.pid', '--userland-proxy=false',
        ], env=self.owner.env, stdout=self.log, stderr=self.log)
        try:
            self.owner.wait_ready(self.process, lambda: ('API listen on ' + self.remote_socket).encode()
                                  in self.logs.read_bytes()[offset:],
                                  time.monotonic() + 30, 'namespaced stock Docker node')
        except RuntimeError:
            self.owner.report.setdefault('swarm_owned_startup_diagnostics', []).append({
                'node': self.prefix, 'lines': self.logs.read_bytes()[offset:][-5000:].decode(errors='replace').splitlines()[-15:],
            })
            raise
        pid = self.daemon_pid()
        self.proxy = subprocess.Popen([
            self.owner.ssh, '-F', self.owner.ssh_config, '-o', 'ControlMaster=no',
            '-o', 'ControlPath=none', '-o', 'ExitOnForwardFailure=yes',
            '-N', '-L', f'{self.socket}:{self.remote_socket}', 'lima-r',
        ], env=self.owner.env, stdout=self.log, stderr=self.log)
        self.owner.wait_ready(self.proxy, self.socket.is_socket, time.monotonic() + 12,
                              'namespaced Docker Unix forwarding')
        self.connection = DockerConnection(self.socket, self.socket.parent.parent,
                                           self.owner.forbidden, self.proxy.pid, timeout=8)
        identity = self.connection.capture(Path(self.owner.ssh))
        actual = identity['version']
        if (actual['Version'], actual['platform'], actual['Arch']) != (
                '29.10.1', 'Docker Engine - Community', 'arm64'):
            raise RuntimeError('namespaced node identity differs from the pinned reference')
        return pid

    def stop(self):
        self.connection = None
        if self.proxy is not None:
            self.owner.terminate(self.proxy)
            self.proxy = None
            self.socket.unlink(missing_ok=True)
        if self.process is not None:
            try:
                if self.process.poll() is None:
                    pid = self.daemon_pid()
                    self.root('kill', '-TERM', pid, timeout=5)
                    # The manager can still be unwinding an RPC when its
                    # network is isolated. Wait beyond dockerd's normal
                    # fifteen-second shutdown grace before checking reaping.
                    self.process.wait(timeout=45)
                    self.root('test', '!', '-e', f'/proc/{pid}', timeout=5)
            finally:
                self.owner.terminate(self.process)
                self.process = None
        self.connection = None

    def verify_control_to(self, target):
        if target is self or target.owner is not self.owner or not self.owned or not target.owned:
            raise RuntimeError('manager connectivity requires two owned live cluster nodes')
        try:
            self.root('nsenter', '--net=/run/netns/' + self.network, '--', 'python3', '-c',
                      'import socket, sys; socket.create_connection((sys.argv[1], 2377), timeout=4).close()',
                      target.address, timeout=8)
        except subprocess.CalledProcessError as error:
            connectivity = (error.stderr or '').splitlines()[-2:]
            self.owner.report.setdefault('swarm_owned_control_diagnostics', []).append({
                'from': self.prefix, 'to': target.prefix,
                'route': self.root('ip', '-n', self.network, 'route', 'get', target.address, timeout=5),
                'connectivity_error': connectivity,
            })
            raise RuntimeError('the owned nodes cannot reach the manager control port') from error
        self.owner.report.setdefault('swarm_owned_control_reachable', []).append(
            {'from': self.prefix, 'to': target.prefix})

    def fetch_ingress(self, target, port):
        if target is self or target.owner is not self.owner or port != 23830:
            raise ValueError('ingress witness requires a separate owned node and the fixture port')
        if not self.owned or not target.owned:
            raise RuntimeError('ingress probe requires live owned links')
        result = self.root('ip', 'netns', 'exec', self.network, 'python3', '-c', """
import sys, urllib.request
peer = urllib.request.build_opener(urllib.request.ProxyHandler({}))
with peer.open('http://' + sys.argv[1] + ':' + sys.argv[2] + '/', timeout=4) as response:
    assert response.status == 200
    payload = response.read(129)
    assert 0 < len(payload) <= 128
    print(payload.hex())
""", target.address, str(port), timeout=8)
        return bytes.fromhex(result)

    @contextmanager
    def partition(self):
        assert self.port_owned
        self.root('ip', '-n', self.fabric, 'link', 'set', self.port, 'down')
        try:
            yield
        finally:
            self.root('ip', '-n', self.fabric, 'link', 'set', self.port, 'up')

    def clear_owned_space(self, directory):
        if self.process is not None or self.proxy is not None:
            raise RuntimeError('cannot clear the state of a running fixture node')
        if not re.fullmatch(r'/(?:run|var/tmp)/cjs[0-9a-f]{6}-[0-2]', directory):
            raise RuntimeError('unexpected node cleanup directory')
        mounts = {line for line in self.root('findmnt', '-rn', '-o', 'TARGET', timeout=6).splitlines()
                  if line.startswith(directory + '/')}
        for target in sorted(mounts, key=lambda value: value.count('/'), reverse=True):
            if not re.fullmatch(r'/(?:run|var/tmp)/cjs[0-9a-f]{6}-[0-2]/[a-zA-Z0-9_./-]+', target) or '..' in target.split('/'):
                raise RuntimeError('unexpected owned node mount target')
            self.root('umount', '--', target, timeout=8)
        try:
            self.root('rm', '-rf', '--', directory, timeout=25)
            self.root('test', '!', '-e', directory, timeout=5)
        except subprocess.CalledProcessError as error:
            self.owner.report.setdefault('swarm_node_cleanup_errors', []).append({
                'node': self.prefix, 'error': (error.stderr or '').splitlines()[-10:],
            })
            raise
        if mounts:
            self.owner.report.setdefault('swarm_owned_mounts_unmounted', []).append({
                'node': self.prefix, 'count': len(mounts),
            })

    def close(self):
        try:
            self.stop()
        finally:
            if self.log is not None:
                self.log.close()
        with ExitStack() as actions:
            if self.space_owned:
                actions.callback(self.clear_owned_space, self.space)
            if self.data_owned:
                actions.callback(self.clear_owned_space, self.data)
            if self.owned:
                actions.callback(self.root, 'ip', 'netns', 'delete', self.network)
            if self.port_owned:
                location = [] if self.port_namespace is None else ['-n', self.port_namespace]
                actions.callback(self.root, 'ip', *location, 'link', 'delete', self.port)


class Nodes:
    def __init__(self, owned, guest, lima, ssh, ssh_config, remote_dir, run_path,
                 group, env, forbidden, wait_ready, terminate, report):
        self.owned, self.guest, self.lima = owned, guest, lima
        self.ssh, self.ssh_config, self.remote_dir, self.run_path = ssh, ssh_config, remote_dir, run_path
        self.group, self.env, self.forbidden = group, env, forbidden
        self.wait_ready, self.terminate, self.report = wait_ready, terminate, report
        self.image = 'conjet-owned-swarm:verified'

    @contextmanager
    def allocate(self):
        fixture = 'cjs' + secrets.token_hex(3)
        bridge = fixture + 'b'
        archive = self.remote_dir + '/' + fixture + '.tar'
        docker = self.remote_dir + '/docker/docker'
        root = lambda *args, **kw: self.guest('sudo', '-n', *args, **kw)
        nodes = []
        # /run is a bounded tmpfs. Raft preallocates a WAL segment at
        # restart, so retain the engine's state on the disposable VM disk.
        if root('stat', '-fc', '%T', '/var/tmp', timeout=5) == 'tmpfs':
            raise RuntimeError('three-manager state requires the disposable reference disk')
        available = int(root('df', '-PB1', '/var/tmp', timeout=5).splitlines()[-1].split()[3])
        if available < 1024 * 1024 * 1024:
            raise RuntimeError('insufficient private VM disk capacity for three manager WALs')
        with ExitStack() as resources:
            directory = Path(resources.enter_context(TemporaryDirectory(dir=self.owned, prefix='sw-')))
            root('test', '!', '-e', archive)
            resources.callback(root, 'rm', '-f', '--', archive)
            source = (docker, '--host', 'unix://' + self.run_path, 'image')
            root(*source, 'tag', ALPINE, self.image, timeout=15)
            resources.callback(root, *source, 'rm', self.image, timeout=15)
            root(*source, 'save', '--output', archive, self.image, timeout=20)
            # Keep fabric switching out of the primary guest root network
            # namespace and its separate Docker bridge forwarding policy.
            fabric = fixture + 'f'
            root('ip', 'netns', 'add', fabric)
            resources.callback(root, 'ip', 'netns', 'delete', fabric)
            root('ip', '-n', fabric, 'link', 'add', bridge, 'type', 'bridge')
            root('ip', '-n', fabric, 'link', 'set', bridge, 'up')
            for index in range(3):
                node = Node(self, index, directory, bridge, self.group, fixture, archive)
                resources.callback(node.close)
                node.prepare()
                nodes.append(node)
            assert len({n.daemon_pid() for n in nodes}) == 3
            try:
                yield tuple(nodes)
            except (AssertionError, OSError, RuntimeError, subprocess.SubprocessError) as error:
                self.report.setdefault('swarm_body_errors', []).append({
                    'type': type(error).__name__, 'error': str(error),
                    'manager_log_tail': [
                        re.sub(r'SWMTKN-1-[A-Za-z0-9-]+', '[redacted]', node.logs.read_bytes()[-8192:]
                               .decode(errors='replace')).splitlines()[-12:]
                        for node in nodes
                    ],
                })
                raise
        assert not directory.exists()
        root('test', '!', '-e', archive)
        assert not any(fixture in line.split()[0] for line in root('ip', 'netns', 'list').splitlines())
        self.report.setdefault('swarm_nodes_cleanup', []).append({
            'nodes_reaped': 3, 'owned_links_released': True, 'archive_removed': True,
        })
