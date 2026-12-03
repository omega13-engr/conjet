#!/usr/bin/env python3
"""Qualify stock Buildx and Compose against a fresh package on macOS."""

import argparse
import hashlib
import http.client
import json
import os
import plistlib
import runpy
import shutil
import signal
import socket
import subprocess
import tempfile
import time
import urllib.request
from contextlib import contextmanager, nullcontext
from functools import partial
from pathlib import Path

from compatibility.bounded_disk import NativeDisk
from compatibility.cases.registry_auth_fixture import Server as RegistryServer
from compatibility.cases.registry_auth_fixture import reserve_registry, token_registry
from compatibility.cases.registry_push_fixture import push_registry
from compatibility.deadline import record_cold_lane_deferral
from compatibility.egress import diagnose as diagnose_egress
from compatibility.egress import public_ipv4
from compatibility.host_gateway import native_fixture as host_gateway_fixture
from compatibility.identity import DockerConnection, production_sockets
from compatibility.lost_reply import configure_native, native_probe
from compatibility.mixed_pressure import configure_native as configure_pressure
from compatibility.mixed_pressure import native_fixture as mixed_pressure_fixture
from compatibility.native_cold import NATIVE_CASES, stop_session
from compatibility.native_cold import run_case as run_cold_case
from compatibility.native_swarm import fixture as native_swarm_fixture
from compatibility.published_ports import native_ports
from compatibility.registry_tls_lane import native_fixture as tls_fixture
from compatibility.release_rehearsal import rehearse, verify_native_witness
from compatibility.run import (
    CleanupDeadline,
    preparation_deadline,
    profile_argument,
    record_lane,
    remaining_case_timeout,
    selection,
)
from compatibility.vpn_proxy import native_fixture as vpn_proxy_fixture

HERE = Path(__file__).resolve().parent
FIXTURE = HERE / 'fixtures/fresh-buildx'
LAUNCH = runpy.run_path(str(HERE.parent / 'build-support/run-conjet-speedup.py'))
SCRATCH = LAUNCH['SCRATCH']


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def copy_guest_probe(core, destination):
    # The packaged Linux binary is a read-only macOS resource. BuildKit's COPY
    # preserves modes, so make the private fixture executable inside Linux.
    shutil.copyfile(core.with_name('conjet-launchd-linux-arm64'), destination)
    destination.chmod(0o755)


def production():
    home = Path.home()
    docker = home / '.docker'
    profiles = [home / name for name in ('.zprofile', '.zshrc', '.bash_profile', '.bashrc', '.profile')]
    files = [*profiles, docker / 'config.json', *docker.glob('contexts/meta/*/meta.json'),
             *docker.glob('buildx/instances/*'), home / '.ssh/config',
             *home.glob('Library/LaunchAgents/*.plist'),
             home / 'Library/Application Support/Conjet/runtime-environment.json',
             home / '.conjet/run/docker.sock', docker / 'run/docker.sock',
             Path('/var/run/docker.sock')]
    processes = LAUNCH['processes']()
    return {
        'files': {str(file): LAUNCH['fingerprint'](file) for file in files},
        'processes': {pid: str(path) for pid, path in processes.items()
                      if path.name in ('Conjet', 'conjetd', 'Conjet Core', 'conjet-network')},
    }


def peer_pid(path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(5)
        client.connect(str(path))
        return client.getsockopt(0, 2)


def pull_boundary(path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(30)
        client.connect(str(path))
        client.sendall(
            b'POST /images/create?fromImage=moby%2Fbuildkit&tag=buildx-stable-1 HTTP/1.1\r\n'
            b'Host: docker\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'
        )
        reply = http.client.HTTPResponse(client)
        reply.begin()
        return {'status': reply.status, 'body': reply.read(65536).decode()}


def load_chum_mem_services(receipts, docker, report):
    expected = {'api', 'worker', 'web'}
    images = {}
    archives = []
    for path in receipts:
        archive = path.with_suffix('.images.tar')
        if any(not candidate.is_relative_to(SCRATCH) or not candidate.is_file()
               or candidate.resolve(strict=True) != candidate for candidate in (path, archive)):
            raise RuntimeError('ChumMem image receipts and archives must be canonical ExternalSSD files')
        built = json.loads(path.read_text())
        fields = ('chum_mem_source', 'sha256', 'app_version',
                  'configured_cpu_count', 'configured_memory_mib')
        found = built.get('chum_mem_built_images', {})
        if (not all(built.get(key) is True for key in ('passed', 'runtime_cleanup', 'production_unchanged'))
                or built.get('timed_out')
                or not 0 < built.get('elapsed_seconds', 0) <= 300
                or any(built.get(field) != report[field] for field in fields)
                or not isinstance(found, dict) or not found
                or found.keys() - expected or found.keys() & images.keys()
                or digest(archive) != built.get('chum_mem_archive_sha256')):
            raise RuntimeError(f'ChumMem source-build receipt does not match this integration run: {path.name}')
        archives.append(archive)
        images.update(found)
    if images.keys() != expected:
        raise RuntimeError('ChumMem integration requires source-built API, worker and web images')
    for index, archive in enumerate(archives):
        docker(f'load-source-built-images-{index}', 'image', 'load', '-i', archive, timeout=45)
    for name, image in images.items():
        found = docker(f'loaded-source-image-{name}', 'image', 'inspect',
                       '--format', '{{.Id}}', f'chum-mem-{name}').stdout.strip()
        if found != image:
            raise RuntimeError(f'loaded ChumMem {name} does not match its source-build image digest')
    report['chum_mem_loaded_images'] = images
    report['chum_mem_build_receipts'] = {str(path): digest(path) for path in receipts}


def qualify(args, root, report, token_server=None, work_deadline=None, enter_cleanup=None,
            *, production_snapshot=production, comparison=None):
    app = root / 'Conjet.app'
    shutil.copytree(args.app, app, symlinks=True)
    tools = app / 'Contents/Resources/ConjetTools'
    daemon = tools / 'conjetd'
    core = tools / 'ConjetCoreVMM/Conjet Core'
    home = root / 'h'
    config = root / 'docker'
    plugins = config / 'cli-plugins'
    tmp = root / 'tmp'
    chum_mem_project = args.chum_mem_project
    if chum_mem_project and not args.service_images:
        from compatibility.chum_mem import stage_source
        stage_source(chum_mem_project, root / 'chum-mem-source', report)
        chum_mem_project = root / 'chum-mem-source'
    for path in (home, plugins, tmp):
        path.mkdir(parents=True, mode=0o700)
    for key in ('buildx', 'compose'):
        (plugins / f'docker-{key}').symlink_to(getattr(args, key))
    endpoint = home / 'run/docker.sock'
    control = home / 'run/conjetd.sock'
    host = f'unix://{endpoint}'
    env = {'HOME': str(home), 'CONJET_HOME': str(home), 'DOCKER_CONFIG': str(config),
           'DOCKER_HOST': host, 'TMPDIR': str(tmp), 'PATH': '/opt/homebrew/bin:/usr/bin:/bin',
           'CONJET_DISABLE_MENU_BAR_APP': '1', 'CONJET_DISABLE_BACKGROUND_SERVICE_REGISTRATION': '1'}
    report['startup_trace_mode'] = args.startup_tracing
    env['CONJET_NATIVE_SNAPSHOT_BACKEND'] = args.snapshot_backend
    if args.snapshot_backend == 'erofs':
        env['CONJET_NATIVE_EROFS_TOOLS'] = str(args.erofs_tools)
    report['snapshot_backend_requested'] = args.snapshot_backend
    if args.service_images:
        report['service_archive_sha256'] = digest(args.service_images)
    if (chum_mem_project or comparison is not None) and args.startup_tracing != 'off':
        env['CONJET_TRACE_STARTUP'] = '1'
    if (chum_mem_project or comparison is not None) and args.startup_tracing == 'detail':
        env['CONJET_PROFILE_STARTUP'] = '1'
    if token_server is not None:
        env['CONJET_NATIVE_QUALIFICATION'] = f'compatibility-registry:{token_server.server_port}'
    lost_reply = None
    if args.compatibility_profile and any(case['id'] == 'DC-013'
                                          for case in selection(args.compatibility_profile)):
        configure_native(env)
        lost_reply = native_probe(Path(__file__), report)
    if args.compatibility_profile and any(case['id'] == 'DC-034'
                                          for case in selection(args.compatibility_profile)):
        configure_pressure(env)
    ports_selected = args.compatibility_profile and any(
        case['id'] == 'DC-055' for case in selection(args.compatibility_profile))
    if args.cpus != 2 or args.memory_mib != 2048 or ports_selected or comparison is not None:
        (home / 'config.toml').write_text(
            f'[vm]\nruntime = "native-docker"\nprofile = "docker-compatibility"\ndisk_gib = 16\ncpus = {args.cpus}\nmemory_mib = {args.memory_mib}\nbackend = "hvf-experimental"\n')
    if comparison is not None:
        with (home / 'config.toml').open('a') as configuration:
            configuration.write('enable_host_mounts = true\nenable_removable_host_mounts = true\n')
    if ports_selected:
        with (home / 'config.toml').open('a') as configuration:
            configuration.write('\n[network]\nbind_policy = "docker-strict"\n')
    report['configured_cpu_count'] = args.cpus
    report['configured_memory_mib'] = args.memory_mib
    report['endpoint'] = host
    report['app_version'] = plistlib.loads(
        (app / 'Contents/Info.plist').read_bytes())['CFBundleShortVersionString']
    report['sha256'] = {path.name: digest(path) for path in (
        args.docker, args.buildx, args.compose, tools / 'conjet', daemon, core,
        core.with_name('conjet-launchd-linux-arm64'))}

    command_logs = args.evidence.with_suffix('.logs')
    command_logs.mkdir(mode=0o700)
    cleaning = False

    def call(label, argv, *, checked=True, timeout=180, updates=None):
        then = time.monotonic()
        if work_deadline is not None and not cleaning:
            available = work_deadline - then
            if available <= 0:
                raise TimeoutError(f'work deadline elapsed before {label}')
            timeout = min(timeout, available)
        stdout_path = command_logs / f'{label}.stdout'
        stderr_path = command_logs / f'{label}.stderr'
        failure = None
        with (stdout_path.open('w') as out, stderr_path.open('w') as err,
              subprocess.Popen(argv, env={**env, **(updates or {})}, stdout=out,
                               stderr=err, text=True, start_new_session=True) as command):
            try:
                command.wait(timeout=remaining_case_timeout(timeout))
            except (subprocess.TimeoutExpired, TimeoutError, KeyboardInterrupt) as error:
                failure = error
                try:
                    os.killpg(command.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                command.wait(timeout=remaining_case_timeout(10))
        stdout = stdout_path.read_text(errors='replace')
        stderr = stderr_path.read_text(errors='replace')
        result = subprocess.CompletedProcess(argv, command.returncode, stdout, stderr)
        report['calls'][label] = {'argv': list(map(str, argv)), 'exit': result.returncode,
                                  'elapsed_seconds': time.monotonic() - then,
                                  'stdout': result.stdout, 'stderr': result.stderr,
                                  'stdout_path': str(stdout_path), 'stderr_path': str(stderr_path)}
        print(f'{label}: exit {result.returncode} ({time.monotonic() - then:.2f}s)', flush=True)
        if failure is not None:
            raise failure
        if checked and result.returncode:
            raise RuntimeError(f'{label} failed: {result.stderr.strip()}')
        return result

    def docker(label, *argv, **options):
        return call(label, [args.docker, '--config', config, '--context', 'cjb', *argv], **options)

    def runtime_checks(image):
        binds = home / 'run/native-data/binds/runtime-check'
        for name in ('data', 'keys', 'skills'):
            (binds / name).mkdir(parents=True)
            (binds / name / 'marker').write_text(name + '\n')
        mount_args = []
        for name in ('data', 'keys', 'skills'):
            mount_args += ['--mount', f'type=bind,source={binds / name},target=/app/{name}']
        try:
            docker('multi-bind-port-start', 'run', '--detach', '--name', 'cjb-runtime',
                '--network', 'bridge', '--publish', '127.0.0.1::8787', '--publish', '127.0.0.1::8788',
                '--health-cmd', 'test -f /app/data/index.html', '--health-timeout', '3s',
                '--health-interval', '1s', *mount_args, image,
                '/probe', '--serve-bind-http')
            deadline = time.monotonic() + 30
            while True:
                runtime_state = json.loads(docker('multi-bind-port-inspect', 'inspect', 'cjb-runtime').stdout)[0]
                if runtime_state['State'].get('Health', {}).get('Status') == 'healthy':
                    break
                if not runtime_state['State']['Running'] or time.monotonic() >= deadline:
                    docker('multi-bind-port-logs', 'logs', 'cjb-runtime', checked=False)
                    raise RuntimeError('multi-bind workload exited or did not become healthy')
                time.sleep(1)
            for target in ('8787/tcp', '8788/tcp'):
                port = runtime_state['NetworkSettings']['Ports'][target][0]['HostPort']
                with urllib.request.urlopen(f'http://127.0.0.1:{port}/', timeout=5) as response:
                    if response.status != 200 or response.read(1024) != b'data\nkeys\nskills\n':
                        raise RuntimeError('multiple ports or bind mounts returned incorrect content')
            if (binds / 'data/index.html').read_bytes() != b'data\nkeys\nskills\n':
                raise RuntimeError('guest bind write was not visible on the host')
            report['multiple_bind_ports_health'] = True
        finally:
            docker('multi-bind-port-remove', 'rm', '--force', 'cjb-runtime', checked=False)

    def start():
        LAUNCH['daemon_request'](control, proc.pid, 'vm-start', timeout=90)
        deadline = time.monotonic() + 15
        while not endpoint.is_socket():
            if time.monotonic() >= deadline:
                raise RuntimeError('private Docker socket did not appear')
            time.sleep(0.05)
        pid = peer_pid(endpoint)
        if LAUNCH['processes']().get(pid) != core:
            raise RuntimeError('private Docker socket does not belong to the staged Core')
        return pid

    before = production_snapshot()
    proc = None
    try:
        if comparison is not None:
            call('approve-benchmark-root', [tools / 'conjet', 'profile', 'share', 'add', args.evidence.parent, '--read-write'])
        if args.chum_mem_project:
            call('approve-migrations', [tools / 'conjet', 'profile', 'share', 'add',
                 (chum_mem_project / 'infra/migrations').resolve(strict=True), '--read-only'])
        with (root / 'daemon.log').open('w') as log:
            proc = subprocess.Popen([daemon, '--serve'], env=env, stdout=log, stderr=log, start_new_session=True)
        deadline = time.monotonic() + 10
        while not control.is_socket():
            if proc.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError('private daemon did not start')
            time.sleep(0.05)
        adapter_pid = start()
        if args.chum_mem_project:
            LAUNCH['stop_owned'](proc, control, tools, report, request_timeout=4, wait_timeout=2)
            with (root / 'daemon.log').open('a') as log:
                proc = subprocess.Popen([daemon, '--serve'], env=env, stdout=log, stderr=log, start_new_session=True)
            deadline = time.monotonic() + remaining_case_timeout(10)
            while not control.is_socket():
                if proc.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError('private daemon did not restart')
                time.sleep(0.02)
            adapter_pid = start()
            result = call('retained-migrations', [tools / 'conjet', 'profile', 'share', 'list', '--json'])
            expected = [{'path': str((chum_mem_project / 'infra/migrations').resolve(strict=True)), 'readOnly': True}]
            if json.loads(result.stdout) != expected:
                raise RuntimeError('approved migration folder did not survive daemon restart')
            report['persisted_share_after_daemon_restart'] = True
        if args.identity_only or args.compatibility_profile or args.direct_egress_ip:
            client = DockerConnection(endpoint, root, production_sockets(args.docker), adapter_pid)
            report['identity'] = client.capture(core)
        call('context', [args.docker, '--config', config, '--host', host,
                         'context', 'create', 'cjb', '--docker', f'host={host}'])
        server = docker('docker-version', 'version', '--format', '{{json .}}')
        if 'Conjet Native OCI' not in server.stdout:
            raise RuntimeError('expected the packaged Native Docker engine')
        capacity = docker('configured-capacity', 'info', '--format', '{{.NCPU}} {{.MemTotal}}')
        reported = tuple(map(int, capacity.stdout.split()))
        if reported != (args.cpus, args.memory_mib * 1024 * 1024):
            raise RuntimeError(f'Docker API reports different guest capacity: {reported}')
        docker('buildx-version', 'buildx', 'version')
        docker('compose-version', 'compose', 'version')
        if comparison is not None:
            ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[-1])
            def restart_comparison():
                LAUNCH['daemon_request'](control, proc.pid, 'vm-stop', timeout=remaining_case_timeout(15))
                restarted_pid = start()
                restarted = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[-1])
                return {'peer_pid': restarted_pid,
                        'native_memory_probe': (Path(restarted['session']), restarted['pid'])}
            def comparison_status(label):
                current = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[-1])
                response = json.loads(call(label, [core, 'native', '--experimental', 'status',
                                                   '--session', current['session']]).stdout)
                return response.get('result', response)
            result = report['comparison'] = {}
            comparison({'name': 'native', 'endpoint': endpoint, 'config': config,
                        'peer_pid': adapter_pid, 'resource_pid': proc.pid,
                        'restart': restart_comparison,
                        'guest_status': comparison_status,
                        'volume_disk': home / 'run/native-data/volume.raw',
                        'native_memory_probe': (Path(ready['session']), ready['pid'])}, result)
            report['passed'] = result['passed']
            return
        if chum_mem_project and getattr(args, 'startup_warm_samples', None) is not None:
            from compatibility.first_use_startup import measure
            result = report['startup_comparison'] = {}
            native_memory_probe = None
            if args.sample_native_memory:
                ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[-1])
                session = Path(ready['session'])
                if session.parent != home / 'run' or LAUNCH['processes']().get(ready['pid']) != core:
                    raise RuntimeError('memory observer session ownership differs')
                native_memory_probe = (session, ready['pid'])
            if args.creation_only:
                def creation_state(label):
                    ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[-1])
                    response = json.loads(call(label, [core, 'native', '--experimental', 'status',
                                                      '--session', ready['session']]).stdout)
                    return response.get('result', response)

                initial = creation_state('creation-baseline-state')
                if initial.get('installed_images'):
                    raise AssertionError('cold creation guest already has installed images')
                report['creation_initial_guest'] = initial
                if args.creation_cache_state != 'cold':
                    preparation = report['creation_preparation'] = {}
                    measure({'name': 'native', 'endpoint': endpoint, 'config': config,
                             'peer_pid': adapter_pid, 'resource_pid': proc.pid},
                            chum_mem_project, args.service_images, 0, preparation, create_only=True)
                    before_reuse = creation_state('creation-prepared-state')
                    expected = {row['config_digest']: row['package_digest']
                                for row in before_reuse.get('installed_images', [])}
                    if len(expected) != 4 or not all(v.startswith('layer:') for v in expected.values()):
                        raise AssertionError('creation preparation did not persist four layer bindings')
                    if args.creation_cache_state == 'restart':
                        LAUNCH['daemon_request'](control, proc.pid, 'vm-stop', timeout=remaining_case_timeout(15))
                        # Keep the completed preparation epoch, including its footer.
                        # The new runtime gets a separate log and independent clocks.
                        timing_log = home / 'logs/native-docker.stderr.log'
                        report['creation_preparation_trace_lines'] = timing_log.read_text().splitlines()
                        timing_log.unlink()
                        old_pid = adapter_pid
                        adapter_pid = start()
                        if adapter_pid == old_pid:
                            raise AssertionError('creation restart did not replace Docker peer')
                    state = creation_state('creation-reuse-state')
                    actual = {row['config_digest']: row['package_digest']
                              for row in state.get('installed_images', [])}
                    if actual != expected:
                        raise AssertionError('prepared layer bindings changed before reuse')
                    if args.creation_cache_state == 'restart' and state['boot_id'] == before_reuse['boot_id']:
                        raise AssertionError('creation restart retained the guest boot identity')
                    report['creation_bindings'] = actual
                else:
                    state = initial
                report['creation_guest_before'] = state
                if args.sample_native_memory:
                    ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[-1])
                    native_memory_probe = (Path(ready['session']), ready['pid'])
            measure(
                {'name':'native', 'endpoint':endpoint, 'config':config, 'peer_pid':adapter_pid, 'resource_pid':proc.pid, 'native_memory_probe':native_memory_probe},
                chum_mem_project, args.service_images, args.startup_warm_samples, result,
                create_only=args.creation_only,
                skip_load=args.creation_only and args.creation_cache_state != 'cold',
                cache_state=args.creation_cache_state)
            if args.creation_eof_soak_cycles:
                cycles = report['creation_eof_soak'] = []
                for cycle in range(args.creation_eof_soak_cycles):
                    docker(f'soak-prune-{cycle}', 'image', 'prune', '--all', '--force')
                    state = creation_state(f'soak-empty-{cycle}')
                    if state.get('installed_images'):
                        raise AssertionError('EOF soak retained installed image bindings after prune')
                    row = {'cycle': cycle, 'passed': False}
                    cycles.append(row)
                    measure({'name': 'native', 'endpoint': endpoint, 'config': config,
                             'peer_pid': adapter_pid, 'resource_pid': proc.pid,
                             'native_memory_probe': native_memory_probe},
                            chum_mem_project, args.service_images, 0, row,
                            create_only=True, cache_state='cold')
            if args.creation_idle_seconds:
                from compatibility.layer_recovery import observe_idle
                observe_idle(native_memory_probe, report, seconds=args.creation_idle_seconds)
            if args.memory_map_summary:
                from compatibility.startup_resources import native_memory, process_usage
                ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[-1])
                if (Path(ready['session']).parent != home / 'run'
                        or LAUNCH['processes']().get(ready['pid']) != core):
                    raise RuntimeError('memory map observer ownership differs')
                observation = report['native_memory_map'] = {'scope': 'after startup sampler closes; not the sampled peak',
                                                            'pid': ready['pid']}
                observation['before'] = process_usage(ready['pid'])
                observation['core_before'] = native_memory((Path(ready['session']), ready['pid']))
                mapping = call('native-vmmap-summary', ['/usr/bin/vmmap', '-summary', '-wide', str(ready['pid'])],
                               checked=False, timeout=5)
                observation.update(exit=mapping.returncode, summary=mapping.stdout, error=mapping.stderr)
                observation['after'] = process_usage(ready['pid'])
                observation['core_after'] = native_memory((Path(ready['session']), ready['pid']))
            if args.layer_stream_fault_qa:
                from compatibility.layer_stream_faults import (
                    exercise as exercise_stream_faults,
                )
                ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[0])
                exercise_stream_faults(ready['session'], report)
            if args.layer_race_qa:
                from compatibility.layer_races import exercise as exercise_races
                exercise_races(endpoint, args.service_images, docker, report)
            if args.layer_store_qa or args.layer_view_qa or args.layer_recovery_images or args.layer_syscall_images:
                from compatibility.chum_mem import exercise, import_codex_session

                def snapshots(label, minimum=4):
                    ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[0])
                    response = call(label, [core, 'native', '--experimental', 'status',
                                           '--session', ready['session']])
                    state = json.loads(response.stdout)
                    # Native status wraps the authenticated inspection result.
                    state = state.get('result', state)
                    images = {item['config_digest']: item['package_digest']
                              for item in state.get('installed_images', [])}
                    if len(images) < minimum or not all(value.startswith('layer:') for value in images.values()):
                        raise AssertionError('expected four snapshot-backed guest image bindings')
                    return images

                def restart_layers():
                    before_images = snapshots('snapshots-before-restart')
                    LAUNCH['daemon_request'](control, proc.pid, 'vm-stop',
                                            timeout=remaining_case_timeout(15))
                    new_pid = start()
                    if new_pid == adapter_pid:
                        raise AssertionError('runtime restart did not replace the Docker peer')
                    after_images = snapshots('snapshots-after-restart')
                    if before_images != after_images:
                        raise AssertionError('committed snapshot bindings changed across restart')
                    report['snapshot_restart'] = {'before': before_images, 'after': after_images}

                def dashboard():
                    screenshots = args.evidence.with_suffix('.screenshots')
                    screenshots.mkdir(mode=0o700)
                    path = screenshots / 'chum-mem-dashboard.png'
                    result = call('layer-dashboard', [shutil.which('node'),
                                  HERE / 'compatibility/chum_mem_dashboard.mjs', root / 'obscura',
                                  path, 'http://127.0.0.1:63000'], timeout=15)
                    if json.loads(result.stdout)['renderedSessions'] < 2:
                        raise AssertionError('dashboard did not render verified sessions')
                    report['dashboard_screenshot'] = str(path)

                def import_session(project_id):
                    return import_codex_session(args.chum_mem_project / 'scripts/import-sessions.ts',
                                                root, project_id, call, report)

                if args.layer_syscall_images:
                    from compatibility.layer_recovery import exercise_syscalls
                    exercise_syscalls(docker, report, args.layer_syscall_images,
                                      running_sync=args.layer_running_sync, restart=restart_layers)
                elif args.layer_recovery_images:
                    from compatibility.layer_recovery import (
                        exercise as exercise_recovery,
                    )
                    ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[-1])
                    if (Path(ready['session']).parent != home / 'run'
                            or LAUNCH['processes']().get(ready['pid']) != core):
                        raise RuntimeError('idle observer ownership differs')
                    exercise_recovery(docker, restart_layers, report, args.layer_recovery_images,
                                      (Path(ready['session']), ready['pid']),
                                      idle_seconds=args.recovery_idle_seconds)
                elif args.layer_view_qa:
                    from compatibility.layer_views import exercise as exercise_views
                    exercise_views(docker, restart_layers, report, args.layer_semantics_images)
                else:
                    exercise(chum_mem_project, docker, report, import_codex=import_session,
                             restart_runtime=restart_layers, capture_dashboard=dashboard)
                docker('layer-image-prune', 'image', 'prune', '--all', '--force')
                if snapshots('snapshots-after-prune', minimum=0):
                    raise AssertionError('prune retained unused snapshot bindings')
                report['snapshot_prune'] = True
            report['passed'] = report['startup_comparison']['passed']
            return
        if chum_mem_project:
            from compatibility.chum_mem import (
                build_fresh,
                exercise,
                import_codex_session,
                pull_dependencies,
                restore_migration_directory_modes,
            )
            from compatibility.terminal import terminal

            def probe_shell(command, settings):
                script = (
                    'printf "ready:%s\\n" "$(stty size)"; '
                    'IFS= read -r line; printf "input:%s\\n" "$line"; exit 37'
                )
                argv = [args.docker, '--config', config, '--context', 'cjb', *command,
                        'exec', 'api', '/bin/sh', '-c', script]
                with terminal(argv, {**env, **settings}, root) as tty:
                    tty.read_until(b'ready:24 80\r\n')
                    os.write(tty.fd, b'chum-mem-pty\n')
                    tty.read_until(b'input:chum-mem-pty\r\n')
                    status = tty.process.wait(timeout=remaining_case_timeout(5))
                    if status != 37:
                        raise AssertionError(f'ChumMem interactive exec exited {status}, expected 37')

            def capture_dashboard():
                screenshots = args.evidence.with_suffix('.screenshots')
                screenshots.mkdir(mode=0o700)
                screenshot = screenshots / 'chum-mem-dashboard.png'
                node = shutil.which('node')
                if not node:
                    raise RuntimeError('Node is required for the ChumMem dashboard browser check')
                captured = call('chum-dashboard-screenshot', [
                    node, HERE / 'compatibility/chum_mem_dashboard.mjs', root / 'obscura',
                    screenshot, 'http://127.0.0.1:63000',
                ], timeout=24)
                count = json.loads(captured.stdout)['renderedSessions']
                if not screenshot.is_file() or screenshot.stat().st_size <= 8 or count < 2:
                    raise RuntimeError('ChumMem dashboard did not render both verified sessions')
                report['chum_mem_dashboard_screenshot'] = str(screenshot)
                report['chum_mem_dashboard_rendered_sessions'] = count

            def probe_codex_import(project_id):
                return import_codex_session(args.chum_mem_project / 'scripts/import-sessions.ts',
                                            root, project_id, call, report)

            def restart_chum_mem_runtime():
                LAUNCH['daemon_request'](control, proc.pid, 'vm-stop',
                                        timeout=remaining_case_timeout(30))
                new_pid = start()
                if new_pid == adapter_pid:
                    raise RuntimeError('ChumMem runtime restart did not replace the Docker peer')
                report['chum_mem_runtime_restart'] = {'before': adapter_pid, 'after': new_pid}

            if args.chum_mem_service_receipt:
                load_chum_mem_services(args.chum_mem_service_receipt, docker, report)
                pull_dependencies(chum_mem_project, docker)
            elif args.service_images:
                docker('load-services', 'load', '-i', args.service_images)
            else:
                build_fresh(chum_mem_project, docker, report, args.chum_mem_build_service)
            if args.chum_mem_build_service:
                if args.export_chum_mem_images:
                    archive = root / 'source-built-images.tar'
                    tags = [f'chum-mem-{name}' for name in report['chum_mem_built_images']]
                    docker('save-source-built-images', 'image', 'save', '-o', archive, *tags, timeout=45)
                    checksum = digest(archive)
                    os.link(archive, args.evidence.with_suffix('.images.tar'))
                    report['chum_mem_archive_sha256'] = checksum
                report['passed'] = True
                return
            if not args.service_images:
                restore_migration_directory_modes(args.chum_mem_project / 'infra/migrations',
                                                  chum_mem_project / 'infra/migrations')
            ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[0])
            def guest_memory(label):
                observation = call(label, [core, 'native', '--experimental', 'memory',
                    '--session', ready['session']], checked=False)
                if observation.returncode == 0:
                    value = json.loads(observation.stdout)['result']
                    report.setdefault('guest_pressure', {})[label] = {
                        key: value.get(key) for key in
                        ('pressure', 'available_bytes', 'prepared_floor_bytes', 'pressure_evictions')}
                else:
                    report.setdefault('guest_pressure', {})[label] = {'unavailable': True}
            guest_memory('guest-memory-before')
            exercise(chum_mem_project, docker, report,
                     probe_shell=probe_shell if not args.service_images else None,
                     capture_dashboard=capture_dashboard if not args.service_images else None,
                     import_codex=probe_codex_import if not args.service_images else None,
                     restart_runtime=restart_chum_mem_runtime if not args.service_images else None)
            guest_memory('guest-memory-after')
            report['passed'] = True
            return
        if args.identity_only or args.compatibility_profile:
            report['app_executable_sha256'] = digest(app / 'Contents/MacOS/Conjet')
            native_core = core.parent / 'NativeCore'
            report['native_artifacts'] = {
                str(path.relative_to(core.parent)): digest(path)
                for path in sorted(native_core.rglob('*')) if path.is_file()
            }
            if args.compatibility_profile:
                bounded_disk = NativeDisk(home, report)
                current_client = client

                def restart_engine(maintenance=None):
                    nonlocal current_client
                    LAUNCH['daemon_request'](control, proc.pid, 'vm-stop',
                                            timeout=remaining_case_timeout(30))
                    if maintenance is not None:
                        bounded_disk.transition(maintenance)
                    current_client = DockerConnection(endpoint, root, client.forbidden, start())
                    return current_client

                selected = selection(args.compatibility_profile)
                swarm_nodes = None
                if any(case['id'] in ('DC-083', 'DC-084') for case in selected):
                    report['native_swarm'] = {}
                    swarm_nodes = native_swarm_fixture(
                        lambda: current_client, core, selected, report['native_swarm'])

                def abort_owned_case():
                    try:
                        LAUNCH['stop_owned'](proc, control, tools, report, request_timeout=4, wait_timeout=2)
                    finally:
                        LAUNCH['stop_owned'](None, control, core.parent, report)
                    live = [path for path in LAUNCH['processes']().values() if path.is_relative_to(app)]
                    if not live:
                        for path in (endpoint, control):
                            if path.is_socket():
                                path.unlink()
                    state = {'children_reaped': not live,
                             'sockets_removed': not endpoint.exists() and not control.exists()}
                    report['case_abort_cleanup'] = state
                    return state

                @contextmanager
                def auth_registry(config, layers, *, manifest_gate=None, push=False):
                    # The daemon authorizes one port for this lane. A fixture
                    # owns its server and workers without closing that reservation.
                    with RegistryServer(token_server.server_address, None, bind_and_activate=False) as server:
                        server.socket.close()
                        server.socket = token_server.socket.dup()
                        server.server_name, server.server_port = token_server.server_name, token_server.server_port
                        fixture = push_registry(server) if push else token_registry(
                            server, config, layers, manifest_gate=manifest_gate,
                        )
                        with fixture as active:
                            yield active
                lane = record_lane(args.compatibility_profile, client, core, report['identity'],
                                   restart_engine=restart_engine, auth_registry=auth_registry if token_server else None,
                                   lost_reply=lost_reply, tls_registry=tls_fixture(home, report),
                                   mixed_pressure=mixed_pressure_fixture(),
                                   host_gateway=host_gateway_fixture(report),
                                   vpn_proxy=vpn_proxy_fixture(report),
                                   release_rehearsal=partial(verify_native_witness,
                                       witness=report.get('upgrade_rehearsal')),
                                   swarm_nodes=swarm_nodes,
                                   port_fixture=lambda: native_ports(root, env, report),
                                   abort_lane=abort_owned_case,
                                   case_setup_seconds=report.get('case_setup_seconds'))
                report['compatibility'] = lane
                report['passed'] = (lane['endpoint_verified_after'] and bool(lane['cases'])
                                    and all(row['passed'] for row in lane['cases'].values()))
            else:
                report['passed'] = True
            return
        if args.build_cache:
            build = ('compose', '--progress', 'plain', '--project-directory', FIXTURE / 'build-cache', 'build')
            reference = 'conjet-cache-check:local'
            def image_id(label):
                return json.loads(docker(label, 'image', 'inspect', reference).stdout)[0]['Id']
            docker('cold-build', *build)
            cold = image_id('cold-image')
            deadline = time.monotonic() + 30
            while docker('idle-workers', 'ps', '-aq').stdout.strip():
                if time.monotonic() >= deadline:
                    raise RuntimeError('default worker did not expire')
                time.sleep(1)
            warm = docker('warm-build', *build)
            if image_id('warm-image') != cold or 'CACHED' not in warm.stdout + warm.stderr:
                raise RuntimeError('unchanged build lost its cached random output')
            LAUNCH['daemon_request'](control, proc.pid, 'vm-stop', timeout=30)
            start()
            docker('restart-build', *build)
            if image_id('restart-image') != cold:
                raise RuntimeError('cache did not survive VM restart')
            docker('uncached-build', *build, '--no-cache')
            if image_id('uncached-image') == cold:
                raise RuntimeError('forced rebuild reused the random output')
            summary = json.loads(docker('size-summary', 'image', 'inspect', reference).stdout)[0]
            size = summary['Manifests'][0]['Size']
            if not 0 < size['Content'] < size['Total'] == summary['Size']:
                raise RuntimeError('invalid native image size summary')
            report['passed'] = True
            return
        if args.build_network or args.cache_exec:
            fixture = 'cache-exec' if args.cache_exec else 'worker-network'
            docker(fixture, 'compose', '--progress', 'plain', '--project-directory',
                   FIXTURE / fixture, 'build', '--no-cache', timeout=180)
            report['passed'] = True
            return
        if args.direct_egress_ip:
            report['direct_egress'] = diagnose_egress(docker, args.direct_egress_ip)
            report['passed'] = client.capture(core) == report['identity']
            return
        if args.memory_only:
            ready = json.loads((home / 'logs/native-boot.jsonl').read_text().splitlines()[0])
            session = Path(ready['session'])
            if session.parent != home / 'run' or LAUNCH['processes']().get(ready['pid']) != core:
                raise RuntimeError('Core memory socket does not belong to the private boot')
            memory = runpy.run_path(str(HERE / 'native-core-memory.py'))
            client = [args.docker, '--config', config, '--context', 'cjb']
            try:
                memory['check_growth'](endpoint, peer_pid(endpoint), session, ready['pid'], root, client, env)
            finally:
                report['memory'] = {path.name: json.loads(path.read_text())
                                    for path in root.glob('native-core-memory-summary.json')}
            report['passed'] = True
            return
        private_plugin = home / 'run/native-data/build-client/cli-plugins/docker-buildx'
        if private_plugin.is_file():
            report['private_buildx_sha256'] = digest(private_plugin)
        if args.expect_private_build_unavailable:
            if private_plugin.is_file():
                raise RuntimeError('the staged runtime accepted the unusable Buildx plugin')
            missing = docker('unavailable-private-build', 'build', '--network', 'none',
                             '--tag', 'conjet-buildx-direct:local', FIXTURE / 'smoke',
                             checked=False, updates={'DOCKER_BUILDKIT': '0'})
            if missing.returncode == 0 or 'Install both and restart this Conjet profile' not in missing.stderr:
                raise RuntimeError('unavailable private build omitted the capability diagnostic')
            report['passed'] = True
            return
        report['fresh_images'] = docker('fresh-images', 'image', 'ls', '--format', 'json').stdout.splitlines()
        if report['fresh_images']:
            raise RuntimeError('the private runtime did not start with an empty listed image store')
        if args.tags_only:
            docker('tags-pull', 'pull', 'alpine:3.21')
            original = json.loads(docker('tags-original', 'image', 'inspect', 'alpine:3.21').stdout)[0]['Id']
            docker('tags-alias', 'tag', 'alpine:3.21', 'conjet-tag-check:local')
            LAUNCH['daemon_request'](control, proc.pid, 'vm-stop', timeout=60)
            start()
            restored = json.loads(docker('tags-restored', 'image', 'inspect', 'conjet-tag-check:local').stdout)[0]['Id']
            if original != restored:
                raise RuntimeError('image tag changed identity across engine restart')
            if docker('tags-run', 'run', '--rm', 'conjet-tag-check:local', '/bin/echo', 'tag-restored').stdout != 'tag-restored\n':
                raise RuntimeError('restored image tag did not execute')
            docker('tags-remove', 'image', 'rm', 'conjet-tag-check:local')
            LAUNCH['daemon_request'](control, proc.pid, 'vm-stop', timeout=60)
            start()
            missing = docker('tags-removed', 'image', 'inspect', 'conjet-tag-check:local', checked=False)
            if missing.returncode == 0:
                raise RuntimeError('removed image tag reappeared after engine restart')
            remaining = json.loads(docker('tags-retained-source', 'image', 'inspect', 'alpine:3.21').stdout)[0]['Id']
            if remaining != original:
                raise RuntimeError('removing an alias lost the original image')
            report['passed'] = True
            return
        if args.postgres_only:
            pinned = 'postgres:16-alpine@sha256:f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d'
            docker('postgres-pull', 'pull', pinned, timeout=300)
            image = json.loads(docker('postgres-image', 'image', 'inspect', pinned).stdout)[0]
            if 'docker.io/library/postgres@' + pinned.split('@')[1] not in image['RepoDigests']:
                raise RuntimeError('PostgreSQL pull lost the verified index identity')
            docker('postgres-version', 'run', '--rm', '--network', 'none', pinned, 'postgres', '--version')
            docker('postgres-volume', 'volume', 'create', 'cjb-pgdata')
            try:
                docker('postgres-start', 'run', '--detach', '--name', 'cjb-postgres', '--network', 'none',
                       '--mount', 'type=volume,source=cjb-pgdata,target=/var/lib/postgresql/data',
                       '--env', 'POSTGRES_PASSWORD=isolated-test-only', '--env', 'POSTGRES_USER=conjet_fixture',
                       '--env', 'POSTGRES_DB=conjet_fixture', '--health-cmd', 'pg_isready -U conjet_fixture -d conjet_fixture',
                       '--health-timeout', '3s', '--health-interval', '1s', pinned)
                deadline = time.monotonic() + 90
                while True:
                    state = json.loads(docker('postgres-state', 'inspect', 'cjb-postgres').stdout)[0]['State']
                    if state.get('Health', {}).get('Status') == 'healthy':
                        break
                    if not state['Running'] or time.monotonic() >= deadline:
                        docker('postgres-logs', 'logs', 'cjb-postgres', checked=False)
                        raise RuntimeError('PostgreSQL did not become healthy')
                    time.sleep(1)
                docker('postgres-write', 'exec', 'cjb-postgres', 'psql', '-U', 'conjet_fixture', '-d', 'conjet_fixture',
                       '-v', 'ON_ERROR_STOP=1', '-c', "CREATE TABLE conjet_canary(v text); INSERT INTO conjet_canary VALUES ('persisted');")
                docker('postgres-restart', 'restart', 'cjb-postgres')
                deadline = time.monotonic() + 30
                while True:
                    result = docker('postgres-read', 'exec', 'cjb-postgres', 'psql', '-U', 'conjet_fixture', '-d', 'conjet_fixture',
                                    '-Atc', 'SELECT v FROM conjet_canary', checked=False)
                    if result.returncode == 0 and result.stdout.strip() == 'persisted':
                        break
                    if time.monotonic() >= deadline:
                        raise RuntimeError('PostgreSQL canary did not survive restart')
                    time.sleep(1)
                report['passed'] = True
            finally:
                removed = docker('postgres-remove', 'rm', '--force', 'cjb-postgres', checked=False)
                volume_removed = docker('postgres-volume-remove', 'volume', 'rm', 'cjb-pgdata', checked=False)
                if removed.returncode or volume_removed.returncode:
                    report['passed'] = False
                    raise RuntimeError('PostgreSQL container or volume cleanup failed')
            return
        docker('create', 'buildx', 'create', '--driver', 'docker-container', '--name', 'fresh', 'cjb')
        bootstrap = docker('bootstrap', 'buildx', 'inspect', 'fresh', '--bootstrap', checked=False)
        if bootstrap.returncode and not args.expect_baseline:
            docker('bootstrap-worker-log', 'logs', 'buildx_buildkit_fresh0', checked=False)
            docker('bootstrap-worker-state', 'inspect', 'buildx_buildkit_fresh0', '--format', '{{json .State}}', checked=False)
            raise RuntimeError('builder bootstrap failed')
        if args.policy_only or args.runtime_only or args.relay_only:
            fixture = root / 'policy'
            fixture.mkdir()
            copy_guest_probe(core, fixture / 'probe')
            (fixture / 'Dockerfile').write_text('FROM alpine:3.21\nCOPY probe /probe\nCMD ["/probe", "--verify-build-policy"]\n')
            if args.relay_only:
                with (fixture / 'Dockerfile').open('a') as recipe:
                    recipe.write('RUN /probe --verify-build-relay-capacity\n')
            docker('policy-build', 'buildx', 'build', '--builder', 'fresh', '--load',
                   '--tag', 'conjet-policy:local', fixture)
            docker('policy-run', 'run', '--rm', 'conjet-policy:local')
            if args.runtime_only:
                runtime_checks('conjet-policy:local')
            report['passed'] = True
            return
        if bootstrap.returncode == 0 and not args.expect_baseline:
            docker('scratch-control', 'buildx', 'build', '--builder', 'fresh', '--load',
                   '--tag', 'conjet-buildx-scratch:local', FIXTURE / 'scratch')
        compose = ['compose', '--file', FIXTURE / 'smoke/compose.yaml', '--project-name', 'cjb',
                   '--ansi', 'never', '--progress', 'plain']
        bake = {'updates': {'COMPOSE_BAKE': 'true'}}
        build = docker('compose-build', *compose, 'build', '--builder', 'fresh', checked=False, **bake)
        if args.expect_baseline:
            report['pull_boundary'] = pull_boundary(endpoint)
            if (bootstrap.returncode == 0 or build.returncode == 0
                    or report['pull_boundary']['status'] != 400
                    or 'expected an immutable SHA-256 digest' not in bootstrap.stderr
                    or 'expected an immutable SHA-256 digest' not in report['pull_boundary']['body']):
                raise RuntimeError('baseline failed to reproduce the immutable-digest error')
            report['baseline_reproduced'] = True
            return
        if bootstrap.returncode or build.returncode:
            raise RuntimeError(f'default builder failed: {bootstrap.stderr.strip()} {build.stderr.strip()}')
        if docker('compose-run', *compose, 'run', '--rm', '-T', 'smoke').stdout != 'conjet-buildx-ok\n':
            raise RuntimeError('Compose run returned unexpected output')
        warm = docker('warm-rebuild', *compose, 'build', '--builder', 'fresh', **bake)
        if 'CACHED' not in warm.stderr + warm.stdout:
            raise RuntimeError('warm build did not report cache reuse')
        streaming = root / 'streaming'
        shutil.copytree(FIXTURE / 'streaming', streaming)
        copy_guest_probe(core, streaming / 'conjet-policy-probe')
        with (streaming / 'Dockerfile').open('a') as fixture:
            fixture.write("\nRUN : '" + "x" * (12 * 1024) + "'; printf conjet-long-command-ok\n")
        streamed = docker('frontend-streaming-build', 'buildx', 'build', '--builder', 'fresh',
                          '--progress', 'plain', '--load', '--tag', 'conjet-buildx-stream:local',
                          streaming, timeout=240)
        if not any(line.endswith(' conjet-stream-complete') and 'RUN ' not in line
                   for line in (streamed.stdout + streamed.stderr).splitlines()):
            raise RuntimeError('long frontend build did not deliver its final output marker')
        if not any(line.endswith(' conjet-build-policy-ok') and 'RUN ' not in line
                   for line in (streamed.stdout + streamed.stderr).splitlines()):
            raise RuntimeError('build policy probe did not pass')
        if report['calls']['frontend-streaming-build']['elapsed_seconds'] < 60:
            raise RuntimeError('long RUN fixture did not exercise its duration')
        if docker('frontend-streaming-run', 'run', '--rm', 'conjet-buildx-stream:local').stdout != 'first\nsecond\n':
            raise RuntimeError('parallel frontend stages did not retain both results')
        policy = docker('ordinary-container-policy', 'run', '--rm', 'conjet-buildx-stream:local', '/probe', '--verify-build-policy')
        if policy.stdout.strip() != 'conjet-build-policy-ok':
            raise RuntimeError('ordinary Docker container policy probe failed')
        dropped = docker('ordinary-drop-all', 'run', '--rm', '--cap-drop', 'ALL',
                         'conjet-buildx-stream:local', 'sh', '-c', "awk '/^CapEff:/ {print $2}' /proc/self/status")
        if dropped.stdout.strip() != '0000000000000000':
            raise RuntimeError('CapDrop ALL did not remove the default capabilities')
        runtime_checks('conjet-buildx-stream:local')
        copy = root / 'copy'
        shutil.copytree(FIXTURE / 'copy', copy)
        for label, output in [('copy-initial', 'before\n'), ('copy-rebuild', 'after\n')]:
            (copy / 'input.txt').write_text(output)
            docker(label, 'buildx', 'build', '--builder', 'fresh', '--load', '--tag',
                   'conjet-buildx-copy:local', copy)
            if docker(f'{label}-run', 'run', '--rm', 'conjet-buildx-copy:local').stdout != output:
                raise RuntimeError('COPY build did not reflect its input')
        failed = root / 'failed'
        failed.mkdir()
        (failed / 'Dockerfile').write_text('FROM alpine:3.21\nRUN exit 37\n')
        failure = docker('failed-run', 'buildx', 'build', '--builder', 'fresh', '--progress', 'plain',
                         '--load', '--tag', 'conjet-buildx-failed:local', failed, checked=False)
        if not failure.returncode or 'exit code: 37' not in failure.stderr:
            raise RuntimeError('a failed RUN did not fail the build')
        if docker('failed-image', 'image', 'inspect', 'conjet-buildx-failed:local',
                  checked=False).returncode == 0:
            raise RuntimeError('a failed RUN published an image')

        cancel = root / 'cancel'
        cancel.mkdir()
        (cancel / 'Dockerfile').write_text(
            'FROM alpine:3.21\nRUN echo conjet-cancel-started; exec sleep 60\n')
        argv = [args.docker, '--config', config, '--context', 'cjb', 'buildx', 'build',
                '--builder', 'fresh', '--progress', 'plain', '--load', '--tag',
                'conjet-buildx-cancel:local', cancel]
        then = time.monotonic()
        output = root / 'cancel.log'
        with output.open('w') as log, subprocess.Popen(
            argv, env=env, stdout=log, stderr=log, start_new_session=True
        ) as build:
            try:
                while not any(line.endswith(' conjet-cancel-started') and 'RUN ' not in line
                              for line in output.read_text().splitlines()):
                    if build.poll() is not None or time.monotonic() - then > 25:
                        raise RuntimeError('cancellation fixture did not reach RUN')
                    time.sleep(0.05)
                os.killpg(build.pid, signal.SIGINT)
                build.wait(timeout=10)
            finally:
                if build.poll() is None:
                    os.killpg(build.pid, signal.SIGKILL)
                    build.wait(timeout=10)
                report['calls']['cancel'] = {'argv': list(map(str, argv)), 'exit': build.returncode,
                                             'elapsed_seconds': time.monotonic() - then,
                                             'output': output.read_text()}
        if build.returncode == 0 or docker('cancelled-image', 'image', 'inspect',
                                           'conjet-buildx-cancel:local', checked=False).returncode == 0:
            raise RuntimeError('a cancelled solve published an image')
        (cancel / 'Dockerfile').write_text(
            'FROM alpine:3.21\nRUN echo conjet-cancel-recovered > /recovered\n')
        docker('cancel-recovery-build', 'buildx', 'build', '--builder', 'fresh', '--load',
               '--tag', 'conjet-buildx-recovery:local', cancel)
        recovered = docker('cancel-recovery-run', 'run', '--rm',
                           'conjet-buildx-recovery:local', 'cat', '/recovered')
        if recovered.stdout != 'conjet-cancel-recovered\n':
            raise RuntimeError('a fresh RUN did not recover after cancellation on the same engine')

        LAUNCH['daemon_request'](control, proc.pid, 'vm-stop', timeout=60)
        start()
        docker('restart-bootstrap', 'buildx', 'inspect', 'fresh', '--bootstrap')
        docker('restart-build', *compose, 'build', '--builder', 'fresh', **bake)
        if docker('restart-run', *compose, 'run', '--rm', '-T', 'smoke').stdout != 'conjet-buildx-ok\n':
            raise RuntimeError('Compose run failed after private runtime restart')
        docker('docker-buildkit-build', 'build', '--builder', 'fresh', '--load',
               '--tag', 'conjet-docker-buildkit:local', FIXTURE / 'smoke')
        if docker('docker-buildkit-run', 'run', '--rm', 'conjet-docker-buildkit:local').stdout != 'conjet-buildx-ok\n':
            raise RuntimeError('Docker BuildKit build returned unexpected output')
        docker('remove-builder', 'buildx', 'rm', 'fresh')
        if docker('workers-after-remove', 'ps', '-a', '-q').stdout:
            raise RuntimeError('builder cleanup left a container')
        if docker('volumes-after-remove', 'volume', 'ls', '-q').stdout:
            raise RuntimeError('builder cleanup left a volume')

        if report.get('private_buildx_sha256') != report['sha256']['docker-buildx']:
            raise RuntimeError('private build client did not use the explicitly selected Buildx plugin')
        docker('tagged-pull', 'pull', '--platform', 'linux/arm64', 'alpine:3.21')
        rejected = docker('unrelated-privileged', 'create', '--privileged', '--name',
                          'buildx_buildkit_invalid0', 'alpine:3.21', checked=False)
        if rejected.returncode == 0 or 'require a verified BuildKit worker' not in rejected.stderr:
            raise RuntimeError('an unrelated privileged container was not rejected at the worker boundary')
        docker('direct-build', 'build', '--network', 'none', '--tag', 'conjet-buildx-direct:local',
               FIXTURE / 'smoke', updates={'DOCKER_BUILDKIT': '0'})
        if docker('direct-run', 'run', '--rm', 'conjet-buildx-direct:local').stdout != 'conjet-buildx-ok\n':
            raise RuntimeError('direct build returned an unexpected image')
        report['passed'] = True
    finally:
        cleaning = True
        if enter_cleanup is not None:
            enter_cleanup()
        try:
            ready_path = home / 'logs/native-boot.jsonl'
            if (ready_path.is_file() and 'case_abort_cleanup' not in report
                    and remaining_case_timeout(40) >= 40):
                try:
                    ready = json.loads(ready_path.read_text().splitlines()[-1])
                    session = Path(ready['session'])
                    if session.parent != home / 'run' or LAUNCH['processes']().get(ready['pid']) != core:
                        raise RuntimeError('diagnostic session ownership changed')
                    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as channel:
                        channel.settimeout(3)
                        channel.connect(str(session / 'memory-control.sock'))
                        if channel.getsockopt(0, 2) != ready['pid']:
                            raise RuntimeError('diagnostic memory controller ownership changed')
                        channel.sendall(b'{"command":"metrics"}\n')
                        with channel.makefile('rb') as stream:
                            report['final_memory_metrics'] = json.loads(stream.readline(65536))
                    call('final-native-status', [core, 'native', '--experimental', 'status', '--session', session], checked=False)
                except (OSError, ValueError, KeyError, RuntimeError, subprocess.TimeoutExpired) as error:
                    report['diagnostic_error'] = str(error)
            serial = next(iter(home.glob("run/cn-*/serial.log")), None)
            if serial and serial.is_file():
                with serial.open('rb') as stream:
                    stream.seek(max(0, serial.stat().st_size - 65536))
                    report['guest_serial_tail'] = stream.read(65536).decode(errors='replace')
        finally:
            try:
                try:
                    if proc is not None:
                        stop_session(proc, control, LAUNCH['daemon_request'], report,
                                     request_timeout=8, wait_timeout=2)
                finally:
                    LAUNCH['stop_owned'](None, control, core.parent, report)
                leftovers = [path for path in LAUNCH['processes']().values() if path.is_relative_to(app)]
                if leftovers or endpoint.is_socket() or control.is_socket():
                    raise RuntimeError(f'private runtime leaked processes or sockets: {leftovers}')
                boot_log = home / 'logs/native-boot.jsonl'
                if boot_log.is_file():
                    records = [json.loads(line) for line in boot_log.read_text().splitlines()]
                    shutdown = next((record for record in reversed(records)
                                     if record.get('event') == 'shutdown'), {})
                    report['shutdown'] = shutdown
                    if shutdown.get('guest_cleanup') != 'complete' or shutdown.get('reclaim_failures') != 0:
                        raise RuntimeError('Core did not verify a clean guest shutdown')
                report['runtime_cleanup'] = not any(
                    key in report for key in ('forced_cleanup', 'graceful_stop_error'))
                report['production_unchanged'] = production_snapshot() == before
                if not report['runtime_cleanup'] or not report['production_unchanged']:
                    raise RuntimeError('cleanup or production verification failed')
            finally:
                report['production_unchanged'] = production_snapshot() == before
                logs = home / 'logs'
                timing_log = logs / 'native-docker.stderr.log'
                if timing_log.is_file():
                    report['startup_timings'] = []
                    report['startup_profiles'] = []
                    report['startup_trace_footers'] = []
                    for line in timing_log.read_text(errors='replace').splitlines():
                        try:
                            row = json.loads(line)
                            if row.get('kind') == 'conjet_startup_timing':
                                report['startup_timings'].append(row)
                            elif row.get('kind') == 'conjet_startup_profile':
                                report['startup_profiles'].append(row)
                            elif row.get('kind') == 'conjet_startup_trace_footer':
                                report['startup_trace_footers'].append(row)
                        except ValueError:
                            pass
                report['runtime_logs'] = {file.name: file.read_text(errors='replace')[-20000:]
                                          for file in [root / 'daemon.log', *logs.glob('native-*.log'), *logs.glob('native-*.jsonl')]
                                          if file.is_file()}
                if args.creation_only and report.get('passed') and args.startup_tracing == 'detail':
                    analyze = runpy.run_path(str(HERE / 'profile-container-create.py'))['analyze']
                    identities = json.loads((HERE.parent / 'docs/qa/streamed-layer-preparation/identities.json').read_text())
                    analyze(report, identities)
                    if args.creation_cache_state == 'restart':
                        epoch = {**report, 'startup_timings': [], 'startup_profiles': [], 'startup_trace_footers': []}
                        fields = {'conjet_startup_timing': 'startup_timings',
                                  'conjet_startup_profile': 'startup_profiles',
                                  'conjet_startup_trace_footer': 'startup_trace_footers'}
                        for line in report['creation_preparation_trace_lines']:
                            try:
                                row = json.loads(line)
                                if row.get('kind') in fields:
                                    epoch[fields[row['kind']]].append(row)
                            except ValueError:
                                pass
                        runpy.run_path(str(HERE / 'analyze-startup-profile.py'))['analyze'](epoch)
                        report['creation_preparation_trace_verified'] = True
                    report['creation_attribution_verified'] = True


def main(argv=None, *, production_snapshot=production, comparison=None,
         case_budget=180, deadline_factory=preparation_deadline):
    if case_budget not in (180, 600) or (comparison is None and case_budget != 180):
        raise ValueError('extended budget requires an explicit comparison callback')
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--app', required=True, type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('--evidence', required=True, type=Path)
    for key in ('docker', 'buildx', 'compose'):
        parser.add_argument(f'--{key}', required=True, type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('--cpus', type=int, default=2, choices=range(1, 5))
    parser.add_argument('--memory-mib', type=int, default=2048, choices=range(512, 8193))
    parser.add_argument('--snapshot-backend', choices=('raw', 'erofs'), default='raw')
    parser.add_argument('--erofs-tools', type=lambda path: Path(path).resolve(strict=True))
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--expect-baseline', action='store_true')
    mode.add_argument('--identity-only', action='store_true')
    mode.add_argument('--direct-egress-ip', type=public_ipv4)
    mode.add_argument('--build-network', action='store_true')
    mode.add_argument('--cache-exec', action='store_true')
    mode.add_argument('--build-cache', action='store_true')
    mode.add_argument('--compatibility-profile', type=profile_argument, metavar='PROFILE_OR_CASES')
    mode.add_argument('--memory-only', action='store_true')
    mode.add_argument('--policy-only', action='store_true')
    mode.add_argument('--chum-mem-project', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('--creation-only', action='store_true',
                        help='create the same four service specs without start/up/readiness')
    parser.add_argument('--creation-cache-state', choices=('cold', 'reuse', 'restart'), default='cold',
                        help='creation-only prepared-content state, setup recorded separately')
    parser.add_argument('--layer-recovery-images', type=Path,
                        help='owned static Linux test archive for ENOSPC/interruption/reboot checks')
    parser.add_argument('--layer-race-qa', action='store_true',
                        help='qualify live cancellation and concurrent create/prune after startup')
    parser.add_argument('--layer-stream-fault-qa', action='store_true',
                        help='exercise authenticated stream failures in the owned startup fixture')
    parser.add_argument('--layer-semantics-images', type=Path,
                        help='owned semantic layer archive; requires --layer-view-qa')
    parser.add_argument('--layer-view-qa', action='store_true',
                        help='qualify private upper/hardlink isolation, restart and prune')
    parser.add_argument('--layer-store-qa', action='store_true',
                        help='qualify snapshot restart and application data after startup measurements')
    parser.add_argument('--memory-map-summary', action='store_true',
                        help='read owned Core vmmap summary after startup measurement')
    parser.add_argument('--sample-native-memory', action='store_true',
                        help='sample read-only owned Core footprint/compression alongside RSS')
    parser.add_argument('--creation-idle-seconds', type=int, choices=range(1, 121), default=0,
                        help='observe idle reclamation after create-only work within the 180-second fixture')
    parser.add_argument('--creation-eof-soak-cycles', type=int, choices=range(1, 6), default=0,
                        help='additional prune/reimport/create cycles within the same 180-second fixture')
    parser.add_argument('--layer-syscall-images', type=lambda path: Path(path).resolve(strict=True),
                        help='owned Linux syscall fault test archive after create-only preparation')
    parser.add_argument('--layer-running-sync', action='store_true',
                        help='require an observed in-kernel sync before killing the owned fault-test child')
    parser.add_argument('--recovery-idle-seconds', type=int, choices=range(1, 121), default=12,
                        help='post-pressure idle observation inside the existing bounded recovery fixture')
    parser.add_argument('--startup-tracing', choices=('off', 'coarse', 'detail'), default='coarse',
                        help='select opt-in startup instrumentation without changing the binary')
    parser.add_argument('--startup-warm-samples', type=int, choices=range(11),
                        help='Measure one fresh-engine startup then this many initialized-volume restarts')
    parser.add_argument('--service-images', type=lambda path: Path(path).resolve(strict=True),
                        help='Docker archive of the four application images for --chum-mem-project')
    parser.add_argument('--chum-mem-build-service', choices=('api', 'worker', 'web'), action='append',
                        help='build the selected service from cold source without starting the stack')
    parser.add_argument('--export-chum-mem-images', action='store_true',
                        help='retain a Docker archive alongside a source-build receipt')
    parser.add_argument('--chum-mem-service-receipt', type=Path, action='append',
                        help='load source-built services from a successful receipt and its adjacent archive')
    mode.add_argument('--runtime-only', action='store_true')
    mode.add_argument('--relay-only', action='store_true')
    mode.add_argument('--postgres-only', action='store_true')
    mode.add_argument('--tags-only', action='store_true')
    mode.add_argument('--expect-private-build-unavailable', action='store_true')
    parser.add_argument('--upgrade-baseline', type=lambda path: Path(path).resolve(strict=True),
                        help='ExternalSSD folder containing the pinned published Conjet upgrade inputs')
    args = parser.parse_args(argv)
    if args.snapshot_backend == 'erofs' and args.erofs_tools is None:
        parser.error('--snapshot-backend erofs requires --erofs-tools')
    if args.creation_idle_seconds and not (args.creation_only and args.sample_native_memory):
        parser.error('--creation-idle-seconds requires --creation-only and --sample-native-memory')
    if args.creation_eof_soak_cycles and not (args.creation_only and args.creation_cache_state == 'cold'):
        parser.error('--creation-eof-soak-cycles requires cold --creation-only')
    if args.creation_eof_soak_cycles and args.startup_tracing != 'off':
        parser.error('EOF soak requires trace-off; detailed creation profiling supports one create cycle')
    if args.layer_syscall_images and not args.creation_only:
        parser.error('--layer-syscall-images requires --creation-only')
    if args.layer_syscall_images and (args.startup_tracing != 'off' or args.layer_recovery_images):
        parser.error('syscall QA requires trace-off and a separate fixture from --layer-recovery-images')
    if args.layer_running_sync and not args.layer_syscall_images:
        parser.error('--layer-running-sync requires --layer-syscall-images')
    if args.recovery_idle_seconds != 12 and not args.layer_recovery_images:
        parser.error('--recovery-idle-seconds requires --layer-recovery-images')
    if args.creation_cache_state != 'cold' and not args.creation_only:
        parser.error('--creation-cache-state requires --creation-only')
    if args.creation_only and (args.startup_warm_samples != 0 or args.startup_tracing == 'coarse'
                               or args.layer_store_qa or args.layer_view_qa
                               or args.layer_race_qa or args.layer_stream_fault_qa):
        parser.error('--creation-only requires warm-samples 0, detail/off tracing and no application startup QA modes')
    if args.creation_only and args.layer_recovery_images and args.startup_tracing != 'off':
        parser.error('create-only storage recovery requires trace-off; detailed profiling covers creation only')
    if args.layer_semantics_images and not args.layer_view_qa:
        parser.error('--layer-semantics-images requires --layer-view-qa')
    if (args.layer_store_qa or args.layer_race_qa or args.layer_view_qa or args.layer_stream_fault_qa or args.layer_recovery_images or args.sample_native_memory or args.memory_map_summary) and args.startup_warm_samples is None:
        parser.error('--layer-store-qa requires the bounded startup fixture')
    if args.service_images and not args.chum_mem_project:
        parser.error('--service-images requires --chum-mem-project')
    if args.chum_mem_build_service:
        if not args.chum_mem_project or args.service_images or args.chum_mem_service_receipt:
            parser.error('--chum-mem-build-service requires a source-only --chum-mem-project run')
        if len(set(args.chum_mem_build_service)) != len(args.chum_mem_build_service):
            parser.error('--chum-mem-build-service requires distinct services')
    if args.export_chum_mem_images and not args.chum_mem_build_service:
        parser.error('--export-chum-mem-images requires --chum-mem-build-service')
    if args.chum_mem_service_receipt and (not args.chum_mem_project or args.service_images):
        parser.error('--chum-mem-service-receipt replaces --service-images in a ChumMem integration run')
    if args.startup_warm_samples is not None and (not args.chum_mem_project or not args.service_images):
        parser.error('--startup-warm-samples requires --chum-mem-project and --service-images')
    if args.upgrade_baseline and not args.compatibility_profile:
        parser.error('--upgrade-baseline requires a compatibility profile containing DC-079')
    args.evidence = args.evidence.resolve()
    if not args.evidence.is_relative_to(SCRATCH) or args.evidence.exists():
        parser.error('choose a new evidence file under ExternalSSD scratch')
    if (args.compatibility_profile in NATIVE_CASES and not args.upgrade_baseline
            and args.cpus == 2 and args.memory_mib == 2048):
        return run_cold_case(args, LAUNCH, production_snapshot)
    if args.compatibility_profile or (args.chum_mem_project and args.startup_warm_samples is None):
        cases = selection(args.compatibility_profile) if args.compatibility_profile else [
            {'id': 'ChumMem'},
        ]
        return record_cold_lane_deferral(args.evidence, 'Conjet', cases)
    report = {'calls': {}, 'passed': False}
    chum_mem_started = time.monotonic() if args.chum_mem_project or comparison is not None else None

    def interrupt(signum, _):
        raise KeyboardInterrupt(signal.Signals(signum).name)

    signal.signal(signal.SIGTERM, interrupt)
    try:
        profile = args.compatibility_profile
        if args.upgrade_baseline:
            if not any(case['id'] == 'DC-079' for case in selection(profile)):
                parser.error('the selected compatibility profile does not contain DC-079')
            started = time.monotonic()
            with preparation_deadline(240, cleanup_reserve=35):
                rehearse(args.upgrade_baseline, args.app, args.docker, LAUNCH, peer_pid, production, report)
            report['case_setup_seconds'] = {'DC-079': time.monotonic() - started}
        with_registry = profile and any(case['id'] in {'DC-036', 'DC-091', 'DC-096', 'DC-097', 'DC-107'} for case in selection(profile))
        registry_context = reserve_registry() if with_registry else nullcontext()
        bounded_lane = args.build_network or args.cache_exec or args.build_cache or args.chum_mem_project or comparison is not None
        # Leave room for writing the receipt and removing the temporary profile.
        wall_seconds, cleanup_reserve = (180, 15) if args.startup_warm_samples is not None else (295, 35)
        if comparison is not None:
            wall_seconds, cleanup_reserve = case_budget, 20
        started = chum_mem_started if chum_mem_started is not None else time.monotonic()
        work_deadline = started + wall_seconds - cleanup_reserve if bounded_lane else None
        deadline = deadline_factory(wall_seconds, cleanup_reserve, started=started) if bounded_lane else nullcontext()
        with (deadline as enter_cleanup,
              tempfile.TemporaryDirectory(prefix='bx-', dir=SCRATCH) as root,
              registry_context as token_server):
            qualify(args, Path(root), report, token_server, work_deadline, enter_cleanup,
                    production_snapshot=production_snapshot, comparison=comparison)
    except (Exception, KeyboardInterrupt) as error:
        report['error'] = str(error)
        report['passed'] = False
        if chum_mem_started is not None:
            report['timed_out'] = isinstance(error, (subprocess.TimeoutExpired, TimeoutError, CleanupDeadline))
        raise
    finally:
        if chum_mem_started is not None:
            elapsed = time.monotonic() - chum_mem_started
            budget = case_budget if comparison is not None else (180 if args.startup_warm_samples is not None else 300)
            report.update(elapsed_seconds=elapsed, wall_budget_seconds=budget)
            if elapsed > budget:
                report['passed'] = False
                report['timed_out'] = True
        args.evidence.write_text(json.dumps(report, indent=2) + '\n')
    return int(bool(args.compatibility_profile or args.chum_mem_project or comparison is not None) and not report['passed'])


if __name__ == '__main__':
    raise SystemExit(main())
