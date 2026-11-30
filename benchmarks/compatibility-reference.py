#!/usr/bin/env python3
"""Run the matrix against a disposable, rootful Docker Engine reference."""

import argparse
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import re
import runpy
import signal
import stat
import subprocess
import tempfile
import time

from compatibility.bounded_disk import ReferenceDisk
from compatibility.cases.registry_auth_fixture import reserve_registry, token_registry
from compatibility.cases.registry_push_fixture import push_registry
from compatibility.deadline import record_cold_lane_deferral
from compatibility.egress import diagnose as diagnose_egress, public_ipv4
from compatibility.identity import DockerConnection, SCRATCH, production_sockets, sha256
from compatibility.host_gateway import reference_fixture as host_gateway_fixture
from compatibility.lost_reply import reference_probe
from compatibility.mixed_pressure import reference_fixture as mixed_pressure_fixture
from compatibility.published_ports import reference_ports
from compatibility.reference_cold import REFERENCE_CASES, run_case as run_cold_case
from compatibility.reference_memory import resident_bytes
from compatibility.reference_swarm import Nodes
from compatibility.registry_tls_lane import reference_fixture as tls_fixture
from compatibility.run import profile_argument, record_lane, remaining_case_timeout, selection
from compatibility.vpn_proxy import reference_fixture as vpn_proxy_fixture


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--disk', required=True, type=Path)
    parser.add_argument('--docker-archive', required=True, type=Path)
    parser.add_argument('--evidence', required=True, type=Path)
    parser.add_argument('--engine-seed', type=Path, help='offline disk built from the pinned Docker archive')
    parser.add_argument('--boot-disk', type=Path, help='offline raw disk built from the pinned Debian image')
    parser.add_argument('--alpine-layout', type=Path, help='pinned BootOCI layout for offline volume fixtures')
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--profile', type=profile_argument, metavar='PROFILE_OR_CASES')
    mode.add_argument('--direct-egress-ip', type=public_ipv4)
    parser.add_argument("--cpus", type=int, default=2, choices=range(1, 5))
    args = parser.parse_args()
    for path in (args.disk, args.docker_archive, args.evidence, args.engine_seed, args.boot_disk, args.alpine_layout):
        if path is None:
            continue
        if path.resolve() != path or not path.is_relative_to(SCRATCH):
            parser.error('reference inputs and evidence must be canonical ExternalSSD paths')
    receipt = args.evidence
    if receipt.suffix != '.json' or any(receipt.with_suffix(suffix).exists()
           for suffix in ('.json', '.lima.log', '.dockerd.log', '.containerd.log', '.ssh.log')):
        parser.error('reference evidence must be a new .json path with no existing logs')
    if args.profile in REFERENCE_CASES and args.cpus == 2 and args.engine_seed and args.boot_disk:
        production = runpy.run_path(str(Path(__file__).with_name('native-fresh-buildx.py')))['production']
        return run_cold_case(args, production)
    if args.engine_seed or args.boot_disk or args.alpine_layout:
        parser.error('both prepared disks require a single supported cold case and two CPUs')
    if args.profile:
        return record_cold_lane_deferral(receipt, 'Docker', selection(args.profile))
    lima = Path('/opt/homebrew/bin/limactl').resolve(strict=True)
    ssh = Path('/usr/bin/ssh')
    docker = Path('/opt/homebrew/bin/docker').resolve(strict=True)
    production = runpy.run_path(str(Path(__file__).with_name('native-fresh-buildx.py')))['production']
    archive = args.docker_archive
    archive_hash = sha256(archive)
    if archive_hash != 'a38c8a9ef6d17bce07499bfd3a3688542274769dc3b4f75c06ea2705fe65053e':
        parser.error('the reference requires the pinned Docker 29.10.1 archive')
    report = {'started': time.strftime('%FT%TZ', time.gmtime()), 'docker_archive_sha256': archive_hash}
    before = production()

    def interrupt(signum, _frame):
        raise KeyboardInterrupt(signal.Signals(signum).name)

    for sig in (signal.SIGINT, signal.SIGTERM):
        signal.signal(sig, interrupt)

    def wait_ready(process, predicate, deadline, description):
        while not predicate():
            if process.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError(f'{description} failed to become ready (pid={process.pid}, exit={process.poll()})')
            time.sleep(0.25)

    def terminate(process, sig=signal.SIGTERM):
        if process is None or process.poll() is not None:
            return
        process.send_signal(sig)
        try:
            process.wait(10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(10)
            raise RuntimeError(f'process {process.pid} required forced termination')

    with ExitStack() as resources:
        root = Path(resources.enter_context(tempfile.TemporaryDirectory(dir=SCRATCH, prefix='cfr-')))
        lima_home = root / 'l'
        cache = root / 'cache'
        scratch = root / 'tmp'
        for d in (lima_home, cache, scratch):
            d.mkdir(mode=0o700)
        env = {'PATH': '/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin', 'HOME': str(root),
               'LIMA_HOME': str(lima_home), 'XDG_CACHE_HOME': str(cache), 'TMPDIR': str(scratch),
               'USER': os.environ['USER'], 'LOGNAME': os.environ['LOGNAME']}
        bridge_binds = None
        mounts = 'mounts: []'
        if args.profile and any(case['id'] == 'DC-101' for case in selection(args.profile)):
            bridge_binds = root / 'bridge-binds'
            bridge_binds.mkdir(mode=0o700)
            (bridge_binds / '.mount-witness').write_text('owned bridge file tree')
            path = json.dumps(str(bridge_binds))
            mounts = f'''mountType: virtiofs
mounts:
- location: {path}
  mountPoint: {path}
  writable: true
containerd:
  system: false
  user: false
portForwards:
- guestPortRange: [1, 65535]
  ignore: true'''
        config = root / 'reference.yaml'
        config.write_text(f'''images:
- location: {json.dumps(str(args.disk))}
  arch: aarch64
  digest: "sha512:f42866fe22b4baf9f0ed4f81d620064f2a4b86b18b92bfe3aaaa40babf6819d39cbf0caaaad13f4ae3e7c9f82cbd78b0c8cabadd8bc737ce13578e61fa86970c"
arch: aarch64
vmType: vz
plain: {'false' if bridge_binds is not None else 'true'}
cpus: {args.cpus}
memory: 4GiB
disk: 16GiB
{mounts}
ssh:
  loadDotSSHPubKeys: false
''')
        report['lima_config_sha256'] = sha256(config)
        report['lima_sha256'] = sha256(lima)
        proc = daemon = proxy = None
        socket = root / 'd.sock'
        ssh_config = lima_home / 'r/ssh.config'
        run_path = '/run/conjet-docker.sock'
        remote_dir = '/tmp/cf-ref'

        def command(executable, *args, timeout=30, checked=True):
            return subprocess.run([executable, *args], env=env, text=True, capture_output=True,
                                  timeout=remaining_case_timeout(timeout), check=checked)

        def vm(*args, **opts):
            return command(lima, '--tty=false', *args, **opts)

        def guest(*args, **opts):
            return vm('shell', '--workdir', '/tmp', 'r', *args, **opts).stdout.strip()

        def abort_owned_case():
            errors = []
            if (lima_home / 'r').exists():
                try:
                    vm('stop', '--force', 'r', timeout=8, checked=False)
                except subprocess.TimeoutExpired as error:
                    errors.append(str(error))
            live = [child for child in (proxy, daemon, proc)
                    if child is not None and child.poll() is None]
            for child in live:
                child.terminate()
            for child in live:
                try:
                    child.wait(timeout=remaining_case_timeout(1))
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=remaining_case_timeout(2))
            if (lima_home / 'r').exists():
                try:
                    vm('delete', '--force', 'r', timeout=8, checked=False)
                except subprocess.TimeoutExpired as error:
                    errors.append(str(error))
            socket.unlink(missing_ok=True)
            state = {'vm_removed': not (lima_home / 'r').exists(),
                     'children_reaped': all(child is None or child.poll() is not None
                                            for child in (proxy, daemon, proc)),
                     'socket_removed': not socket.exists(), 'errors': errors}
            report['case_abort_cleanup'] = state
            return state

        def daemon_pid():
            pid = guest('sudo', '-n', 'cat', '/run/conjet-reference-dockerd.pid', timeout=10)
            if (not pid.isdecimal() or int(pid) <= 1 or guest(
                    'sudo', '-n', 'readlink', f'/proc/{pid}/exe', timeout=10) != f'{remote_dir}/docker/dockerd'):
                raise RuntimeError('reference dockerd PID file does not identify the private engine')
            return int(pid)

        def engine_rss():
            pid = daemon_pid()
            status = guest('sudo', '-n', 'cat', f'/proc/{pid}/status', timeout=10)
            rss, = [line.split() for line in status.splitlines() if line.startswith('VmRSS:')]
            if len(rss) != 3 or rss[2] != 'kB':
                raise RuntimeError('invalid reference engine RSS sample')
            return int(rss[1]) * 1024

        def stop_daemon():
            pid = daemon_pid()
            guest('sudo', '-n', 'kill', '-TERM', str(pid), timeout=15)
            daemon.wait(timeout=20)
            return pid

        def lima_ready():
            events = lima_home / 'r/ha.stdout.log'
            if not events.is_file():
                return False
            complete_lines = events.read_text().rpartition('\n')[0]
            return any(json.loads(line).get('status', {}).get('running') is True
                       for line in complete_lines.splitlines())

        try:
            log = resources.enter_context(receipt.with_suffix('.lima.log').open('x'))
            proc = subprocess.Popen([lima, '--tty=false', 'start', '--foreground', '--timeout', '240s',
                                     '--name', 'r', config], env=env, stdout=log, stderr=log)
            wait_ready(proc, lima_ready, time.monotonic() + 255, 'Lima reference guest')
            if bridge_binds is not None:
                if (guest('findmnt', '-T', str(bridge_binds), '-n', '-o', 'FSTYPE') != 'virtiofs'
                        or guest('cat', str(bridge_binds / '.mount-witness')) != 'owned bridge file tree'):
                    raise RuntimeError('reference did not attach the owned Bridge file tree')
                report['bridge_shared_mount'] = True
            guest('mkdir', '-m', '700', remote_dir)
            vm('copy', archive, f'r:{remote_dir}/docker.tgz', timeout=90)
            if guest('sha256sum', f'{remote_dir}/docker.tgz').split()[0] != archive_hash:
                raise RuntimeError('Docker archive changed while provisioning the private guest')
            guest('tar', '-xzf', f'{remote_dir}/docker.tgz', '-C', remote_dir)
            group = guest('id', '-gn')
            report['engine_sha256'] = guest('sha256sum', f'{remote_dir}/docker/dockerd').split()[0]
            report['kernel_release'] = guest('uname', '-r')
            report['kernel_sha256'] = guest('sudo', '-n', 'sha256sum',
                                           '/boot/vmlinuz-' + report['kernel_release']).split()[0]
            daemon_log = resources.enter_context(receipt.with_suffix('.dockerd.log').open('x'))
            proxy_log = resources.enter_context(receipt.with_suffix('.ssh.log').open('x'))
            forbidden = production_sockets(docker)

            proxy_environment = ()

            def set_registry_proxy(values):
                nonlocal proxy_environment
                proxy_environment = values

            def start_daemon():
                nonlocal daemon
                offset = receipt.with_suffix('.dockerd.log').stat().st_size
                daemon = subprocess.Popen([lima, '--tty=false', 'shell', '--workdir', '/tmp', 'r',
                    'sudo', '-n', 'env', f'PATH={remote_dir}/docker:/usr/local/sbin:/usr/sbin:/usr/bin:/sbin:/bin',
                    *proxy_environment, f'{remote_dir}/docker/dockerd',
                    '--host', f'unix://{run_path}', '--group', group,
                    '--data-root', '/var/lib/conjet-reference/docker', '--exec-root', '/run/conjet-reference',
                    '--pidfile', '/run/conjet-reference-dockerd.pid'], env=env, stdout=daemon_log, stderr=daemon_log)
                wait_ready(daemon, lambda: ('API listen on ' + run_path).encode() in
                           receipt.with_suffix('.dockerd.log').read_bytes()[offset:],
                           time.monotonic() + 55, 'foreground dockerd')

            def start_proxy():
                nonlocal proxy
                proxy = subprocess.Popen([ssh, '-F', ssh_config, '-o', 'ControlMaster=no', '-o', 'ControlPath=none',
                    '-o', 'ExitOnForwardFailure=yes', '-N', '-L', f'{socket}:{run_path}', 'lima-r'],
                    env=env, stdout=proxy_log, stderr=proxy_log)
                wait_ready(proxy, socket.is_socket, time.monotonic() + 12, 'SSH Unix forward')

            @contextmanager
            def published_tcp(port):
                with tempfile.TemporaryDirectory(dir=root, prefix='port-') as owned:
                    endpoint = Path(owned) / 'dial.sock'
                    tunnel = subprocess.Popen([
                        ssh, '-F', ssh_config, '-o', 'ControlMaster=no', '-o', 'ControlPath=none',
                        '-o', 'ExitOnForwardFailure=yes', '-N', '-L',
                        f'{endpoint}:127.0.0.1:{port}', 'lima-r',
                    ], env=env, stdout=proxy_log, stderr=proxy_log)
                    try:
                        wait_ready(tunnel, endpoint.is_socket, time.monotonic() + 12,
                                   'published guest loopback forward')
                        # Reuse the local Unix socket, peer PID and inode checks.
                        peer = DockerConnection(endpoint, root, forbidden, tunnel.pid)
                        try:
                            peer.connect()
                            yield peer.sock
                        finally:
                            peer.close()
                    finally:
                        terminate(tunnel)
                if tunnel.poll() is None or endpoint.exists():
                    raise RuntimeError('published guest loopback relay left owned resources')
                report.setdefault('published_tcp_relays', []).append({
                    'process_reaped': True, 'socket_removed': True,
                })

            @contextmanager
            def stage_bind_fixtures(paths):
                # The plain reference VM has no host shares. Materialize only
                # these exact fixture files at the path Compose sends to it.
                parent = paths[0].parent
                user = guest('id', '-un')
                created = []
                guest('sudo', '-n', 'install', '-d', '-m', '0700', '-o', user, str(parent))
                try:
                    for source in paths:
                        created.append(source)
                        mode = f'{stat.S_IMODE(source.stat().st_mode):o}'
                        vm('copy', source, f'r:{source}', timeout=15)
                        guest('chmod', mode, str(source))
                        if guest('sha256sum', str(source)).split()[0] != sha256(source):
                            raise RuntimeError('reference bind fixture copy changed')
                    guest('chmod', f'{stat.S_IMODE(parent.stat().st_mode):o}', str(parent))
                    yield
                finally:
                    for source in reversed(created):
                        guest('rm', '-f', '--', str(source))
                    guest('sudo', '-n', 'rmdir', '--', str(parent))
                    guest('test', '!', '-e', str(parent))
                    report.setdefault('bind_fixtures', []).append({
                        'verified_files': len(created), 'guest_leaf_removed': True,
                    })

            @contextmanager
            def auth_registry(config, layers, *, manifest_gate=None, push=False):
                with (reserve_registry() as server,
                      tempfile.TemporaryDirectory(dir=root, prefix='registry-') as owned):
                    logfile = Path(owned) / 'ssh.log'

                    def allocated_port():
                        parsed = re.search(rb'Allocated port ([0-9]+) for remote forward',
                                           logfile.read_bytes())
                        return int(parsed[1]) if parsed else None

                    with logfile.open('x') as stream:
                        forward = subprocess.Popen([
                            ssh, '-F', ssh_config, '-o', 'ControlMaster=no', '-o', 'ControlPath=none',
                            '-o', 'ExitOnForwardFailure=yes', '-N', '-R',
                            f'127.0.0.1:0:127.0.0.1:{server.server_port}', 'lima-r',
                        ], env=env, stdout=stream, stderr=stream)
                        try:
                            wait_ready(forward, allocated_port, time.monotonic() + 15,
                                       'private registry reverse relay')
                            port = allocated_port()
                            if port is None or not 1024 <= port <= 65535:
                                raise RuntimeError('reference registry relay returned an invalid port')
                            fixture = (push_registry(server, advertised_port=port) if push else
                                       token_registry(server, config, layers, advertised_port=port,
                                                      manifest_gate=manifest_gate))
                            with fixture as registry:
                                yield registry
                        finally:
                            terminate(forward)
                            if forward.poll() is None:
                                raise RuntimeError('reference registry relay was not reaped')
                report['registry_relay_cleanup'] = not logfile.parent.exists()

            bounded_disk = ReferenceDisk(guest, report)

            def restart_engine(maintenance=None):
                previous = stop_daemon()
                terminate(proxy)
                socket.unlink(missing_ok=True)
                if maintenance is not None:
                    bounded_disk.transition(maintenance)
                start_daemon()
                current = daemon_pid()
                if current == previous:
                    raise RuntimeError('reference Docker engine did not replace its private daemon')
                report.setdefault('daemon_restarts', []).append({'before_pid': previous, 'after_pid': current})
                start_proxy()
                return DockerConnection(socket, root, forbidden, proxy.pid)

            start_daemon()
            start_proxy()
            client = DockerConnection(socket, root, forbidden, proxy.pid)
            report['identity'] = client.capture(ssh)
            expected = {'Version': '29.10.1', 'ApiVersion': '1.57', 'Os': 'linux', 'Arch': 'arm64',
                        'KernelVersion': report['kernel_release'], 'platform': 'Docker Engine - Community'}
            if any(report['identity']['version'][key] != value for key, value in expected.items()):
                raise RuntimeError('unexpected reference Engine version')
            report['engine_version_command'] = guest(f'{remote_dir}/docker/dockerd', '--version')
            report['rootful'] = guest('sudo', '-n', 'stat', '-c', '%u', run_path) == '0'
            if not report['rootful']:
                raise RuntimeError('reference Docker socket is not root-owned')
            if args.profile:
                from compatibility.cases.core_metrics import linux_counters

                def runtime_metrics():
                    return {'host_resident_bytes': resident_bytes(lima, lima_home, proc),
                            'linux': linux_counters(
                        guest('cat', '/proc/meminfo', timeout=5),
                        guest('cat', '/proc/pressure/memory', timeout=5),
                        guest('cat', '/proc/vmstat', timeout=5),
                    )}

                swarm = Nodes(root, guest, lima, ssh, ssh_config, remote_dir, run_path,
                              group, env, forbidden, wait_ready, terminate, report)
                report['compatibility'] = record_lane(args.profile, client, ssh, report['identity'],
                                                      restart_engine=restart_engine, engine_rss=engine_rss,
                                                      published_tcp=published_tcp,
                                                      bind_stager=stage_bind_fixtures,
                                                      runtime_metrics=runtime_metrics, auth_registry=auth_registry,
                                                      lost_reply=reference_probe(guest, remote_dir, report),
                                                      tls_registry=tls_fixture(root, guest, vm, ssh, ssh_config,
                                                          env, wait_ready, terminate, set_registry_proxy, report),
                                                      mixed_pressure=mixed_pressure_fixture(guest),
                                                      host_gateway=host_gateway_fixture(root, guest, vm, ssh,
                                                          ssh_config, env, wait_ready, terminate, remote_dir, report),
                                                      vpn_proxy=vpn_proxy_fixture(root, guest, vm, ssh,
                                                          ssh_config, env, wait_ready, terminate, remote_dir, report),
                                                      swarm_nodes=swarm.allocate,
                                                      port_fixture=lambda: reference_ports(root, guest, ssh,
                                                          ssh_config, env, forbidden, wait_ready, terminate, report),
                                                      abort_lane=abort_owned_case)
            if args.direct_egress_ip:
                config = root / 'docker-config'
                config.mkdir(mode=0o700)

                def docker_call(_label, *argv, timeout):
                    client.connect()
                    client.close()
                    return command(docker, '--config', config, '--host', f'unix://{socket}',
                                   *argv, timeout=timeout)

                report['docker_cli_sha256'] = sha256(docker)
                report['direct_egress'] = diagnose_egress(docker_call, args.direct_egress_ip)
                if client.capture(ssh) != report['identity']:
                    raise RuntimeError('reference Docker endpoint changed during the diagnostic')
        except BaseException as error:
            report['error'] = repr(error)
            raise
        finally:
            try:
                if daemon is not None and daemon.poll() is None:
                    stop_daemon()
                if proxy is not None:
                    terminate(proxy)
                if daemon is not None:
                    daemon.wait(timeout=20)
            finally:
                if proc is not None:
                    if (lima_home / 'r').exists():
                        vm('stop', 'r', timeout=80, checked=False)
                    terminate(proc)
                    if (lima_home / 'r').exists():
                        vm('delete', 'r', timeout=35, checked=False)
                report['cleanup'] = {'vm_removed': not (lima_home / 'r').exists(),
                                     'children_reaped': all(p is None or p.poll() is not None
                                                           for p in (proc, daemon, proxy)),
                                     'production_unchanged': production() == before}
                report['passed'] = not report.get('error') and all(report['cleanup'].values())
                if args.profile:
                    lane = report.get('compatibility', {})
                    rows = lane.get('cases', {})
                    report['passed'] = (report['passed'] and lane.get('endpoint_verified_after') is True
                                        and bool(rows) and all(row['passed'] for row in rows.values()))
                with receipt.open('x') as stream:
                    json.dump(report, stream, indent=2)
                    stream.write('\n')
    return 0 if report['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
