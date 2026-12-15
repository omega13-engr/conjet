"""Private publication endpoints for the TCP and UDP differential case."""
import base64
from contextlib import contextmanager
from dataclasses import dataclass
import hashlib
import ipaddress
import json
from pathlib import Path
import socket
import subprocess
from tempfile import TemporaryDirectory
import time
from typing import Callable, ContextManager

from compatibility.identity import DockerConnection


def file_digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


PROBE_SHA256 = '932956b04f7b860d6b98a0f4ecb4e67594754ffc94162dbfd0d860f2abe91563'
clang = Path('/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin/clang')
lld = (Path.home() / '.rustup/toolchains/stable-aarch64-apple-darwin'
       / 'lib/rustlib/aarch64-apple-darwin/bin/rust-lld')


def executable_payload(root):
    assert file_digest(clang) == 'ee029330bf58ab6e481385f4237cc54602eaa8b81526242e5c5ab5b76e8c5a7e'
    assert file_digest(lld) == 'f719ec5b06dcf9ec5f8e4dc2a5032a72c6469ba4e195c17011090d10b4229c5c'
    with TemporaryDirectory(dir=root, prefix='dc055-canary-') as owned:
        workspace = Path(owned)
        source = Path(__file__).with_name('port_probe.c')
        obj, binary = workspace / 'probe.o', workspace / 'probe'
        for argv in (
            [clang, '--target=aarch64-linux-musl', '-O2', '-ffreestanding',
             '-c', source, '-o', obj],
            [lld, '-flavor', 'gnu', '-m', 'aarch64linux', '--build-id=none', '-static', '-s',
             '-o', binary, obj],
        ):
            subprocess.run(argv, cwd=workspace, env={'HOME': owned, 'PATH': '/usr/bin:/bin'},
                           capture_output=True, check=True, timeout=10)
        elf = binary.read_bytes()
        assert hashlib.sha256(elf).hexdigest() == PROBE_SHA256
        return base64.b64encode(elf).decode()

@dataclass(frozen=True)
class PortFixture:
    lan_address: str
    encoded_probe: str
    tcp: Callable[[str, int], ContextManager[socket.socket]]
    udp: Callable[[str, int, tuple[bytes, ...]], tuple[bytes, ...]]
    released: Callable[[str, int, str], None]


def native_ports(root, env, report):
    route = subprocess.run(['/sbin/route', '-n', 'get', '-inet', 'default'], env=env,
                           check=True, timeout=5, capture_output=True, text=True).stdout
    (interface,) = [line.split(':', 1)[1].strip()
                    for line in route.splitlines() if line.strip().startswith('interface:')]
    assert interface.isascii() and interface.isalnum()
    value = subprocess.run(['/usr/sbin/ipconfig', 'getifaddr', interface], env=env,
                            check=True, timeout=5, capture_output=True, text=True).stdout.strip()
    address = ipaddress.IPv4Address(value)
    assert address.is_private and not address.is_loopback and not address.is_link_local
    encoded = executable_payload(root)
    # This is a single-host binding test. A macOS VPN can intercept a
    # LAN-to-self connection even for a plain host listener. Pin only the
    # client's source and still dial each exact published destination.
    source = ('127.0.0.1', 0)
    report['port_fixture'] = {'host_lan_interface': interface, 'host_lan_ipv4': str(address),
                              'client_source_ipv4': source[0], 'probe_sha256': PROBE_SHA256}

    def owned(host, port):
        assert host in ('127.0.0.1', str(address))
        assert type(port) is int and 1024 <= port <= 65535

    @contextmanager
    def tcp(host, port):
        owned(host, port)
        with socket.create_connection((host, port), timeout=4, source_address=source) as stream:
            assert stream.getsockname()[0] == source[0] and stream.getpeername() == (host, port)
            yield stream

    def udp(host, port, payloads):
        owned(host, port)
        assert 0 < len(payloads) <= 8 and all(0 < len(payload) <= 64 for payload in payloads)
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as channel:
            channel.settimeout(3)
            channel.bind(source)
            channel.connect((host, port))
            assert channel.getsockname()[0] == source[0] and channel.getpeername() == (host, port)
            responses = []
            for payload in payloads:
                assert channel.send(payload) == len(payload)
                responses.append(channel.recv(256))
            return tuple(responses)

    def released(host, port, transport):
        owned(host, port)
        assert transport in ('tcp', 'udp')
        tcp_stream = transport == 'tcp'
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM if tcp_stream else socket.SOCK_DGRAM) as listener:
            if tcp_stream:
                listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            listener.bind((host, port))
            if tcp_stream:
                listener.listen(1)

    return PortFixture(str(address), encoded, tcp, udp, released)


def reference_ports(source_root, guest, ssh, ssh_config, env, forbidden, wait_ready, terminate, report):
    routes = json.loads(guest('ip', '-j', '-4', 'route', 'show', 'default'))
    (route,) = routes
    link = route['dev']
    assert link.isascii() and link.replace('-', '').isalnum()
    (interface,) = json.loads(guest('ip', '-j', '-4', 'address', 'show', 'dev', link, 'scope', 'global'))
    (address,) = [item['local'] for item in interface['addr_info'] if item['family'] == 'inet']
    parsed = ipaddress.IPv4Address(address)
    assert parsed.is_private and not parsed.is_loopback and not parsed.is_link_local
    encoded = executable_payload(source_root)
    report['port_fixture'] = {'owned_guest_interface': link, 'guest_local_ipv4': address,
                              'guest_probe_sha256': PROBE_SHA256, 'reaped_forward_count': 0}

    def check(host, port):
        assert host in ('127.0.0.1', address)
        assert type(port) is int and 1024 <= port <= 65535

    @contextmanager
    def relay(host, port):
        check(host, port)
        with TemporaryDirectory(dir=source_root, prefix='tcp-') as owned:
            path = Path(owned) / 'dial.sock'
            process = subprocess.Popen([
                ssh, '-F', ssh_config, '-o', 'ControlMaster=no', '-o', 'ControlPath=none',
                '-o', 'ExitOnForwardFailure=yes', '-N', '-L', f'{path}:{host}:{port}', 'lima-r',
            ], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            try:
                wait_ready(process, path.is_socket, time.monotonic() + 12, 'owned TCP relay')
                peer = DockerConnection(path, source_root, forbidden, process.pid)
                try:
                    peer.connect()
                    yield peer.sock
                finally:
                    peer.close()
            finally:
                terminate(process)
        assert process.poll() is not None and not path.exists()
        report['port_fixture']['reaped_forward_count'] += 1

    def udp(host, port, payloads):
        check(host, port)
        assert 0 < len(payloads) <= 8 and all(0 < len(payload) <= 64 for payload in payloads)
        result = guest('python3', '-c', """
import json, socket, sys
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as channel:
    channel.settimeout(3)
    channel.connect((sys.argv[1], int(sys.argv[2])))
    responses = []
    for data in sys.argv[3:]:
        payload = bytes.fromhex(data)
        assert channel.send(payload) == len(payload)
        responses.append(channel.recv(256).hex())
print(json.dumps(responses))
""", host, str(port), *(payload.hex() for payload in payloads), timeout=12)
        return tuple(bytes.fromhex(value) for value in json.loads(result))

    def released(host, port, transport):
        check(host, port)
        assert transport in ('tcp', 'udp')
        guest('python3', '-c', """
import socket, sys
stream = sys.argv[3] == 'tcp'
with socket.socket(socket.AF_INET, socket.SOCK_STREAM if stream else socket.SOCK_DGRAM) as listener:
    if stream:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind((sys.argv[1], int(sys.argv[2])))
    if stream:
        listener.listen(1)
""", host, str(port), transport, timeout=8)

    return PortFixture(address, encoded, relay, udp, released)
