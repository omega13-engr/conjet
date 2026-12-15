"""Own the one-process userspace WireGuard and HTTP split-route witness."""
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
import hashlib
import json
import ipaddress
import os
import re
import shlex
from pathlib import Path
from tempfile import TemporaryDirectory
import time

from .identity import SCRATCH, private_directory, sha256
from .workloads import API
import select
import subprocess


NAME = 'host.docker.internal'
HOST_SNAPSHOT_FIELDS = {'destination', 'gateway', 'interface', 'flags'}


@dataclass(frozen=True)
class Ports:
    vpn: int
    proxy: int
    direct: int

    @classmethod
    def parse(cls, values):
        if type(values) not in (list, tuple) or len(values) != 3 or len(set(values)) != 3:
            raise RuntimeError('expected three distinct owned listener ports')
        if not all(type(port) is int and 1024 <= port <= 65535 for port in values):
            raise RuntimeError('invalid route fixture listener port')
        return cls(*values)

    def values(self):
        return (self.vpn, self.proxy, self.direct)


@dataclass(frozen=True)
class Routes:
    vpn: int
    proxy: int
    direct: int
    name: str
    options: dict
    probe: Path


def route_fingerprint():
    snapshot = {}
    for address in ('default', '198.19.254.202'):
        shown = subprocess.run(['/sbin/route', '-n', 'get', address],
                               capture_output=True, timeout=5, text=True)
        if shown.returncode:
            raise RuntimeError('could not read the host route fingerprint')
        values = {}
        for line in shown.stdout.splitlines():
            key, _, value = line.strip().partition(':')
            if key in HOST_SNAPSHOT_FIELDS:
                values[key] = value.strip()
        if not {'destination', 'interface'} <= values.keys():
            raise RuntimeError('incomplete host route fingerprint')
        snapshot[address] = values
    return snapshot


def helper_binaries(tmp):
    prepared = os.environ.get('CONJET_COMPAT_VPN_PROBES')
    if prepared:
        root = private_directory(Path(prepared))
        binary, probe = root / 'conjet-vpn-fixture', root / 'probe'
        if (sha256(binary) != '65202316187183c3a123c296636f94d6529be03d7f39e1131f36af3a9d8beb55'
                or sha256(probe) != '31a019405c8c414d854fbb5dc07f91a6c1700f3af307f7f29738228e13fb5703'):
            raise ValueError('VPN probes differ from the pinned Go 1.27.5 builds')
        return binary, probe

    module = Path(__file__).with_name('clients') / 'dc059'
    for name in ('home', 'tmp', 'cache'):
        (tmp / name).mkdir(mode=0o700)
    go = Path('/opt/homebrew/bin/go')
    build_environment = {
        'HOME': str(tmp / 'home'), 'TMPDIR': str(tmp / 'tmp'), 'GOCACHE': str(tmp / 'cache'),
        'PATH': '/usr/bin:/bin', 'GOTOOLCHAIN': 'local', 'GOENV': 'off',
        'GOWORK': 'off', 'CGO_ENABLED': '0',
    }
    external_cache = os.environ.get('GOMODCACHE')
    if external_cache:
        existing = Path(external_cache)
        if existing.is_absolute() and existing.is_dir() and existing.resolve().is_relative_to(SCRATCH):
            build_environment['GOMODCACHE'] = str(existing.resolve())
    binary, probe = tmp / 'fixture', tmp / 'probe'
    for path, target, system in ((binary, './cmd/conjet-vpn-fixture', 'darwin'),
                                 (probe, './cmd/probe', 'linux')):
        compiled = subprocess.run([
            go, 'build', '-mod=readonly', '-trimpath', '-buildvcs=false',
            '-ldflags=-s -w -buildid=', '-o', path, target,
        ], cwd=module, env={**build_environment, 'GOOS': system, 'GOARCH': 'arm64'},
            capture_output=True, timeout=150)
        if compiled.returncode:
            raise RuntimeError('VPN fixture compiler failed: ' + compiled.stderr.decode(errors='replace')[-1500:])
    return binary, probe


@contextmanager
def host_services(tmp, report):
    binary, probe = helper_binaries(tmp)
    with binary.open('rb') as source:
        digest = hashlib.file_digest(source, 'sha256').hexdigest()
    before = route_fingerprint()
    with subprocess.Popen([binary], cwd=tmp, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, env={'HOME': str(tmp), 'PATH': '/usr/bin:/bin'}) as peer:
        try:
            if not select.select([peer.stdout], [], [], 8)[0]:
                raise RuntimeError('owned WireGuard peer missed its readiness deadline')
            ready = json.loads(peer.stdout.readline(1024))
            ports = Ports.parse([ready[key] for key in ('VPNIngress', 'HTTPProxy', 'OrdinaryDirect')])
            yield ports, probe
        finally:
            peer.stdin.close()
            try:
                status = peer.wait(timeout=8)
            except subprocess.TimeoutExpired:
                peer.kill()
                peer.wait(timeout=4)
                raise
            if status:
                raise RuntimeError('owned WireGuard and proxy helper exited abnormally')
        counters = json.loads(peer.stdout.readline(1024))
    if route_fingerprint() != before:
        raise RuntimeError('host route fingerprint changed during the isolated case')
    assert counters['VPNRequests'] == 2 and counters['ProxyRequests'] == 1
    assert counters['DirectRequests'] == 1
    assert counters['ClientFrames'] > 0 and counters['ServerFrames'] > 0
    report['vpn_proxy_fixture'] = {
        'wireguard_helper_sha256': digest, 'helper_reaped': True,
        'linux_probe_sha256': hashlib.sha256(probe.read_bytes()).hexdigest(),
        'host_route_fingerprint_unchanged': True, 'observed_transport': counters,
    }


def native_fixture(report):
    @contextmanager
    def provision(session):
        session.connection.connect()
        session.connection.close()
        if session.connection.server_version['platform'] != 'Conjet Native OCI':
            raise RuntimeError('expected the disposable native engine')
        with TemporaryDirectory(dir=session.connection.root, prefix='wg-') as scratch:
            directory = Path(scratch)
            with host_services(directory, report) as (ports, probe):
                yield Routes(*ports.values(), NAME, {}, probe)
        assert not directory.exists()
    return provision


def reference_fixture(owned, guest, vm, ssh, ssh_config, env, wait_ready, terminate, remote_dir, report):
    base = [ssh, '-F', ssh_config, '-o', 'ControlMaster=no', '-o', 'ControlPath=none',
            '-o', 'ExitOnForwardFailure=yes']

    @contextmanager
    def provision(session):
        status, raw = session.request('GET', API + '/networks/bridge')
        assert status == 200
        (address,) = [item['Gateway'] for item in json.loads(raw)['IPAM']['Config'] if ':' not in item['Gateway']]
        gateway = ipaddress.IPv4Address(address)
        assert gateway.is_private and not gateway.is_loopback and not gateway.is_link_local
        (bridge,) = json.loads(guest('ip', '-j', '-4', 'address', 'show', 'dev', 'docker0'))
        assert str(gateway) in {entry['local'] for entry in bridge['addr_info']}

        relay = Path(__file__).with_name('vpn_proxy_guest.py')
        remote = f'{remote_dir}/dc059-{owned.name}.py'
        guest('test', '!', '-e', remote, timeout=8)
        vm('copy', relay, f'r:{remote}', timeout=15)
        with ExitStack() as resources:
            resources.callback(guest, 'rm', '--', remote, timeout=8)
            expected = hashlib.sha256(relay.read_bytes()).hexdigest()
            assert guest('sha256sum', remote).split()[0] == expected
            area = Path(resources.enter_context(TemporaryDirectory(dir=owned, prefix='wg-')))
            origins, probe = resources.enter_context(host_services(area, report))
            forwards, processes = [], []
            for index, port in enumerate(origins.values()):
                path = area / f'f{index}.log'
                output = resources.enter_context(path.open('x'))
                forward = subprocess.Popen([*base, '-N', '-R', f'127.0.0.1:0:127.0.0.1:{port}', 'lima-r'],
                                           env=env, stdout=output, stderr=output)
                resources.callback(terminate, forward)
                processes.append(forward)

                def allocated():
                    found = re.search(rb'Allocated port ([0-9]+) for remote forward', path.read_bytes())
                    return int(found[1]) if found else None

                wait_ready(forward, allocated, time.monotonic() + 12, 'owned reverse VPN fixture relay')
                forwards.append(allocated())
            assert len(Ports.parse(forwards).values()) == 3

            ready = area / 'ports.json'
            result = resources.enter_context(ready.open('x'))
            errors = resources.enter_context((area / 'relay.stderr').open('x'))
            command = 'exec ' + shlex.join(['python3', remote, str(gateway), json.dumps(forwards)])
            child = subprocess.Popen([*base, '-T', 'lima-r', command], env=env,
                                     stdin=subprocess.PIPE, stdout=result, stderr=errors)

            def stop_relay():
                child.stdin.close()
                try:
                    status = child.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    terminate(child)
                    raise RuntimeError('test relay did not close on control EOF')
                if status:
                    raise RuntimeError('test relay did not exit cleanly')

            resources.callback(stop_relay)
            wait_ready(child, lambda: ready.read_text().endswith('\n'), time.monotonic() + 12,
                       'stock bridge VPN and proxy listeners')
            ports = Ports.parse(json.loads(ready.read_text()))
            yield Routes(*ports.values(), NAME,
                                 {'ExtraHosts': [f'{NAME}:host-gateway']}, probe)

        assert child.poll() == 0 and all(child.poll() is not None for child in processes)
        assert not area.exists()
        guest('test', '!', '-e', remote, timeout=8)
        report['vpn_proxy_fixture']['stock_relays_reaped'] = True
        report['vpn_proxy_fixture']['stock_relay_source_sha256'] = expected

    return provision
