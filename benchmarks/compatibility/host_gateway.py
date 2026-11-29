"""Owned Mac loopback origins and the stock Engine gateway witness."""
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
import hashlib
import http.server
import ipaddress
import json
from pathlib import Path
import re
import secrets
import shlex
import socket
import subprocess
from tempfile import TemporaryDirectory
import threading
import time

from .workloads import API


@dataclass(frozen=True)
class Origin:
    family: int
    host: str
    port: int
    path: str
    body: bytes
    delivered: threading.Event


@contextmanager
def services():
    with ExitStack() as resources:
        origins = []
        for family, host in ((socket.AF_INET, '127.0.0.1'), (socket.AF_INET6, '::1')):
            path = '/fixture-' + secrets.token_hex(12)
            text = f'owned Mac IPv{4 if family == socket.AF_INET else 6} loopback\n'.encode()
            event = threading.Event()

            class Server(http.server.ThreadingHTTPServer):
                address_family = family
                daemon_threads = False
                allow_reuse_address = False

                def server_bind(self):
                    if self.address_family == socket.AF_INET6:
                        self.socket.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 1)
                    super().server_bind()

            class Handler(http.server.BaseHTTPRequestHandler):
                def setup(self):
                    super().setup()
                    self.connection.settimeout(4)

                def log_message(self, *_):
                    pass

                def do_GET(self):
                    if self.path != self.server.fixture_path:
                        self.send_error(404)
                        return
                    self.send_response(200)
                    self.send_header('Content-Length', str(len(self.server.fixture_body)))
                    self.send_header('Connection', 'close')
                    self.end_headers()
                    self.wfile.write(self.server.fixture_body)
                    self.server.delivered.set()

            server = resources.enter_context(Server((host, 0), Handler))
            server.fixture_path = path
            server.fixture_body = text
            server.delivered = event
            thread = threading.Thread(target=server.serve_forever, kwargs={'poll_interval': 0.1})
            thread.start()

            def close(owned, worker):
                owned.shutdown()
                worker.join(timeout=5)
                if worker.is_alive():
                    raise RuntimeError('owned loopback server failed to stop')

            resources.callback(close, server, thread)
            origins.append(Origin(family, host, server.server_port, path, text, event))
        yield tuple(origins)

NAMES = ('host.docker.internal', 'host6.docker.internal')


@dataclass(frozen=True)
class Gateway:
    family: int
    name: str
    port: int
    path: str
    body: bytes
    delivered: threading.Event
    isolated_options: dict
    connected_options: dict


def native_fixture(report):
    @contextmanager
    def provision(session):
        session.connection.connect()
        session.connection.close()
        if session.connection.server_version['platform'] != 'Conjet Native OCI':
            raise RuntimeError('expected the disposable native engine')
        with services() as origins:
            yield tuple(Gateway(4 if origin.family == socket.AF_INET else 6, name, origin.port,
                                origin.path, origin.body, origin.delivered, {}, {})
                        for origin, name in zip(origins, NAMES, strict=True))
        report['host_gateway_fixture'] = {'mac_listeners_closed': True}

    return provision


def reference_fixture(owned, guest, vm, ssh, ssh_config, env, wait_ready, terminate, remote_dir, report):
    base_args = [ssh, '-F', ssh_config, '-o', 'ControlMaster=no',
                 '-o', 'ControlPath=none', '-o', 'ExitOnForwardFailure=yes']

    @contextmanager
    def provision(session):
        code, raw = session.request('GET', API + '/networks/bridge')
        if code != 200:
            raise RuntimeError('cannot read the pinned Docker bridge gateway')
        (address,) = [item['Gateway'] for item in json.loads(raw)['IPAM']['Config']
                      if ':' not in item['Gateway']]
        gateway = ipaddress.IPv4Address(address)
        assert gateway.is_private and not gateway.is_loopback and not gateway.is_link_local
        (link,) = json.loads(guest('ip', '-j', '-4', 'address', 'show', 'dev', 'docker0'))
        assert str(gateway) in {entry['local'] for entry in link['addr_info']}

        temporary = 'dc057-' + owned.name
        remote = f'{remote_dir}/{temporary}.py'
        local = Path(__file__).with_name('host_gateway_guest.py')
        guest('test', '!', '-e', remote, timeout=8)
        vm('copy', local, f'r:{remote}', timeout=15)
        with ExitStack() as resources:
            resources.callback(guest, 'rm', '--', remote, timeout=8)
            assert guest('sha256sum', remote).split()[0] == hashlib.sha256(local.read_bytes()).hexdigest()
            location = Path(resources.enter_context(TemporaryDirectory(dir=owned, prefix='mac-gateway-')))
            origins = resources.enter_context(services())
            sockets, relay_processes = [], []
            for index, origin in enumerate(origins):
                path = location / f'forward-{index}.log'
                log = resources.enter_context(path.open('x'))
                target = f'[{origin.host}]' if origin.family == socket.AF_INET6 else origin.host
                proxy = subprocess.Popen([
                    *base_args, '-N', '-R', f'127.0.0.1:0:{target}:{origin.port}', 'lima-r',
                ], env=env, stdout=log, stderr=log)
                resources.callback(terminate, proxy)
                relay_processes.append(proxy)

                def allocated():
                    found = re.search(rb'Allocated port ([0-9]+) for remote forward', path.read_bytes())
                    return int(found[1]) if found else None

                wait_ready(proxy, allocated, time.monotonic() + 12, 'owned Mac loopback reverse relay')
                value = allocated()
                assert value is not None and 1024 <= value <= 65535
                sockets.append([value, origin.path])

            ready = location / 'guest-listeners.json'
            output = resources.enter_context(ready.open('x'))
            errors = resources.enter_context((location / 'guest.stderr').open('x'))
            command = 'exec ' + shlex.join(['python3', remote, str(gateway), json.dumps(sockets)])
            helper = subprocess.Popen([*base_args, '-T', 'lima-r', command], env=env,
                                      stdin=subprocess.PIPE, stdout=output, stderr=errors)

            def stop_guest():
                assert helper.stdin is not None
                helper.stdin.close()
                try:
                    status = helper.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    terminate(helper)
                    raise RuntimeError('guest loopback relay did not exit with control EOF')
                if status:
                    raise RuntimeError(f'guest loopback relay exited with status {status}')

            resources.callback(stop_guest)
            wait_ready(helper, lambda: ready.read_text().endswith('\n'),
                       time.monotonic() + 12, 'gateway-bound guest listeners')
            ports = json.loads(ready.read_text())
            assert len(set(ports)) == 2 and all(type(port) is int and 1024 <= port <= 65535 for port in ports)
            records = tuple(Gateway(4 if origin.family == socket.AF_INET else 6, name, port,
                                    origin.path, origin.body, origin.delivered,
                                    {'ExtraHosts': [f'{alias}:host-gateway' for alias in NAMES]},
                                    {'ExtraHosts': [f'{alias}:host-gateway' for alias in NAMES]})
                            for origin, name, port in zip(origins, NAMES, ports, strict=True))
            yield records

        assert helper.poll() == 0 and all(task.poll() is not None for task in relay_processes)
        assert not location.exists()
        guest('test', '!', '-e', remote, timeout=8)
        report['host_gateway_fixture'] = {'mac_listeners_closed': True, 'guest_listeners_closed': True,
                                          'reverse_relays_reaped': True,
                                          'source_witness_sha256': hashlib.sha256(local.read_bytes()).hexdigest()}

    return provision
