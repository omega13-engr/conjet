"""Run one bounded case against the packaged native engine."""

import json
import os
import shutil
import signal
import socket
import subprocess
import time
from contextlib import ExitStack, suppress
from functools import partial
from http.client import HTTPException
from pathlib import Path
from tempfile import TemporaryDirectory

from . import fixture_assets, native_fixtures, native_swarm
from .bounded_disk import ENTER, NativeDisk
from .deadline import CASE_WALL_SECONDS
from .host_gateway import native_fixture as host_gateway_fixture
from .identity import SCRATCH, DockerConnection, production_sockets, sha256
from .registry_tls_lane import native_fixture as tls_fixture
from .release_rehearsal import verify_native_witness
from .run import (
    CleanupDeadline,
    preparation_deadline,
    record_lane,
    remaining_case_timeout,
    selection,
)

METADATA_CASES = ('ubuntu-metadata', 'docker-build-metadata', 'compose-build-metadata')

# Review fixture operations and teardown before adding cases to this lane.
API_CASES = {'DC-001', 'DC-002', 'DC-003', 'DC-077', 'DC-078', 'DC-129', 'DC-130', 'DC-131', 'DC-132', 'DC-133', 'DC-134', 'DC-135', 'DC-136', 'DC-137', 'DC-138', 'DC-139', 'DC-141', 'DC-142'}
IMAGE_CASES = {'DC-016', 'DC-043', 'DC-044', 'DC-103', 'DC-104', 'DC-106', 'DC-108',
               'DC-109', 'DC-110', 'DC-112', 'DC-116', 'DC-117', 'DC-118', 'DC-119', 'DC-120', 'DC-121', 'DC-122'}
# Single-engine fixtures using the bundled Alpine image and private networks.
CLI_IMAGE_CASES = {
    'DC-004', 'DC-005', 'DC-006', 'DC-007', 'DC-008', 'DC-009', 'DC-010', 'DC-011', 'DC-012',
    'DC-013', 'DC-014', 'DC-015', 'DC-017', 'DC-018', 'DC-019', 'DC-020', 'DC-021', 'DC-022',
    'DC-023', 'DC-024', 'DC-025', 'DC-026', 'DC-027', 'DC-028', 'DC-029', 'DC-030', 'DC-031',
    'DC-033', 'DC-034', 'DC-035', 'DC-038', 'DC-039', 'DC-040', 'DC-041', 'DC-042', 'DC-045', 'DC-046',
    'DC-047', 'DC-048', 'DC-049', 'DC-050', 'DC-051', 'DC-052', 'DC-053', 'DC-054', 'DC-055', 'DC-056',
    'DC-057', 'DC-058', 'DC-059', 'DC-060', 'DC-061', 'DC-062', 'DC-063', 'DC-064', 'DC-065',
    'DC-066', 'DC-067', 'DC-069', 'DC-070', 'DC-071', 'DC-072', 'DC-073', 'DC-074', 'DC-075',
    'DC-079', 'DC-080', 'DC-081', 'DC-082', 'DC-083', 'DC-085', 'DC-086',
    'DC-087', 'DC-088', 'DC-089', 'DC-092', 'DC-093', 'DC-094', 'DC-095', 'DC-099',
    'DC-100', 'DC-101', 'DC-102', 'DC-105',
}
NATIVE_IMAGE_CASES = (native_fixtures.REGISTRY_CASES - {'DC-036'}) | IMAGE_CASES | CLI_IMAGE_CASES | {'DC-068', 'FIX-005', 'FIX-002', 'FIX-006', 'FIX-007'}
RESTART_CASE = 'DC-109'
TLS_BASIC_CASE = 'DC-113'
TLS_BASIC_CASES = {TLS_BASIC_CASE, 'DC-123', 'DC-124', 'DC-125', 'DC-126', 'DC-140'}
TLS_REFRESH_CASE = 'DC-115'
TLS_INDEX_CASES = {'DC-127', 'DC-128'}
TLS_ISSUER_CASES = {'DC-114', TLS_REFRESH_CASE}
TLS_AUTH_CASES = {'DC-037', 'DC-098', 'DC-111'} | TLS_INDEX_CASES | TLS_BASIC_CASES | TLS_ISSUER_CASES
# These fixtures supply their own images and never need the Alpine seed.
SELF_CONTAINED_CASES = {'FIX-008', 'DC-032', 'DC-036', 'DC-076', 'DC-084', 'DC-090'}
NATIVE_CASES = API_CASES | NATIVE_IMAGE_CASES | TLS_AUTH_CASES | SELF_CONTAINED_CASES
RESTART_CASES = {'DC-007', 'DC-008', 'DC-009', 'DC-014', 'DC-034', 'DC-076', 'DC-078', 'DC-079', RESTART_CASE, 'DC-136', 'DC-138', 'DC-142'} | TLS_AUTH_CASES


def session_members(sessions):
    listing = subprocess.run(['/bin/ps', '-axo', 'pid='], text=True, capture_output=True,
                             timeout=remaining_case_timeout(1), check=True)
    members = []
    for value in listing.stdout.split():
        pid = int(value)
        with suppress(ProcessLookupError):
            if os.getsid(pid) in sessions:
                members.append(pid)
    return members


def stop_session(process, control, request, report, *, request_timeout=1.5, wait_timeout=0.75):
    if process.poll() is None and control.is_socket():
        try:
            request(control, process.pid, 'stop', timeout=remaining_case_timeout(request_timeout))
            # Wake the server so it can leave accept after its stop response.
            with suppress(FileNotFoundError, ConnectionRefusedError), socket.socket(socket.AF_UNIX) as wake:
                wake.settimeout(remaining_case_timeout(0.2))
                wake.connect(str(control))
            process.wait(timeout=remaining_case_timeout(wait_timeout))
        except (OSError, ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
            report['graceful_stop_error'] = str(error)
    members = session_members({process.pid})
    if members:
        report['forced_cleanup'] = True
        # Freeze all process groups in this private session before terminating
        # the observed members. Swift can start tar in another process group.
        for action in (signal.SIGSTOP, signal.SIGKILL):
            for pid in session_members({process.pid}):
                with suppress(ProcessLookupError):
                    if os.getsid(pid) == process.pid:
                        os.kill(pid, action)
    process.wait(timeout=remaining_case_timeout(0.5))
    while session_members({process.pid}):
        if remaining_case_timeout(1) <= 0.005:
            raise CleanupDeadline('native daemon session still has live descendants')
        time.sleep(0.005)
    report['children_reaped'] = True


def run_case(args, launch, production_snapshot, *, fixture=record_lane):
    if not SCRATCH.parents[1].is_mount():
        raise RuntimeError('ExternalSSD is not mounted')

    def interrupt(signum, _frame):
        raise KeyboardInterrupt(signal.Signals(signum).name)

    previous = signal.signal(signal.SIGTERM, interrupt)
    try:
        return qualify(args, launch, production_snapshot, fixture=fixture)
    finally:
        signal.signal(signal.SIGTERM, previous)


def qualify(args, launch, production_snapshot, *, fixture=record_lane):
    started = time.monotonic()
    profile = args.compatibility_profile
    wall_budget = getattr(args, 'case_budget', CASE_WALL_SECONDS)
    # Reserve the graceful stop (1.5s + 0.75s), process reaping, and
    # ownership verification inside the same hard case deadline.
    cleanup_seconds = 3 if wall_budget <= CASE_WALL_SECONDS else 8
    cleanup_started = None
    work_end = started + wall_budget - cleanup_seconds
    report = {'passed': False, 'engine': 'Conjet', 'profile': profile,
              'started': False, 'wall_budget_seconds': wall_budget,
              'cleanup_reserve_seconds': cleanup_seconds}

    def enter_phase(name):
        report.setdefault('phase_start_seconds', {})[name] = round(time.monotonic() - started, 4)
        return name

    work_phase = enter_phase('production snapshot')
    try:
        witness = None
        if profile == 'DC-079' and getattr(args, 'run_upgrade', None):
            if wall_budget != 300:
                raise ValueError('upgrade rehearsal requires the full 300-second case budget')
            work_phase = enter_phase('upgrade rehearsal')
            witness = args.run_upgrade(report, started=started)
            work_phase = enter_phase('production snapshot after rehearsal')
        with preparation_deadline(wall_budget, cleanup_seconds, started=started) as enter_cleanup:
            before = production_snapshot()
            root = None
            try:
                with TemporaryDirectory(dir=SCRATCH, prefix='cq-') as temporary, ExitStack() as stack:
                    root = Path(temporary)
                    app = root / 'Conjet.app'
                    tools = app / 'Contents/Resources/ConjetTools'
                    daemon = tools / 'conjetd'
                    core = tools / 'ConjetCoreVMM/Conjet Core'
                    home = root / 'h'
                    config = root / 'docker'
                    plugins = config / 'cli-plugins'
                    tmp = root / 'tmp'
                    control = home / 'run/conjetd.sock'
                    endpoint = control.with_name('docker.sock')
                    process = None
                    try:
                        work_phase = enter_phase('package setup')
                        if args.app.stat().st_dev == root.stat().st_dev:
                            # Use independent copy-on-write files for staged bundles on APFS.
                            subprocess.run(['/bin/cp', '-cR', args.app, app], check=True,
                                           timeout=remaining_case_timeout(work_end - time.monotonic()))
                        else:
                            shutil.copytree(args.app, app, symlinks=True)
                        for directory in (home, config, plugins, tmp):
                            directory.mkdir(parents=True, mode=0o700)
                        for key in ('buildx', 'compose'):
                            (plugins / f'docker-{key}').symlink_to(getattr(args, key))
                        report['app_executable_sha256'] = sha256(app / 'Contents/MacOS/Conjet')
                        report['native_artifacts'] = {'NativeCore/Image': sha256(core.parent / 'NativeCore/Image')}
                        report['sha256'] = {path.name: sha256(path) for path in
                                            (core, core.with_name('conjet-launchd-linux-arm64'))}
                        if profile in ('FIX-008', 'prune-builder', 'prune-buildx', 'prune-system'):
                            report['sha256']['conjet-buildkit-bridge'] = sha256(core.with_name('conjet-buildkit-bridge'))
                        forbidden = production_sockets(args.docker)
                        env = {'HOME': str(home), 'CONJET_HOME': str(home), 'DOCKER_CONFIG': str(config),
                               'TMPDIR': str(tmp), 'PATH': '/opt/homebrew/bin:/usr/bin:/bin',
                               'CONJET_DISABLE_MENU_BAR_APP': '1',
                               'CONJET_DISABLE_BACKGROUND_SERVICE_REGISTRATION': '1'}
                        options = native_fixtures.prepare(stack, profile, root, home, env, report)
                        work_phase = enter_phase('native daemon startup')
                        # Retain the process handle before a cancellation can
                        # unwind the spawn. The daemon uses signal-based shutdown
                        # through its control socket and does not use SIGALRM.
                        mask = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGALRM})
                        try:
                            with (root / 'daemon.log').open('w') as output:
                                process = subprocess.Popen([daemon, '--serve'], env=env, stdout=output,
                                                           stderr=output, start_new_session=True)
                            report['started'] = True
                            report['daemon_session_pid'] = process.pid
                        finally:
                            signal.pthread_sigmask(signal.SIG_SETMASK, mask)
                        def vm_request(command):
                            # A bound Unix socket can appear before listen(). Only
                            # retry refused connects, never a sent request or EOF.
                            while True:
                                if process.poll() is not None:
                                    raise RuntimeError(f'private daemon exited before {command}')
                                timeout = min(remaining_case_timeout(15), work_end - time.monotonic())
                                if timeout <= 0:
                                    raise TimeoutError(f'no time remains for {command}')
                                if control.is_socket():
                                    try:
                                        launch['daemon_request'](control, process.pid, command, timeout=timeout)
                                        return
                                    except ConnectionRefusedError:
                                        if command != 'vm-start':
                                            raise
                                time.sleep(0.01)

                        def start_vm():
                            vm_request('vm-start')
                            with socket.socket(socket.AF_UNIX) as probe:
                                probe.settimeout(remaining_case_timeout(1))
                                probe.connect(str(endpoint))
                                peer = probe.getsockopt(0, 2)
                            if os.getsid(peer) != process.pid:
                                raise RuntimeError('Docker endpoint is not owned by the private daemon session')
                            return DockerConnection(endpoint, root, forbidden, peer)

                        disk = (NativeDisk(home, report, remaining_timeout=remaining_case_timeout)
                                if profile == 'DC-014' else None)

                        def restart_vm(maintenance=None):
                            nonlocal connection
                            vm_request('vm-stop')
                            if maintenance is not None:
                                if disk is None:
                                    raise RuntimeError('disk maintenance outside disk fixture')
                                disk.transition(maintenance)
                            connection = start_vm()
                            if maintenance == ENTER and getattr(args, 'assets', None):
                                # The replacement VM owns a new socket. Verify its
                                # peer before the first image request on that disk.
                                connection.capture(core)
                                fixture_assets.seed(connection, args.assets, profile, report)
                            return connection

                        work_phase = enter_phase('native VM startup')
                        connection = start_vm()
                        report['identity'] = connection.capture(core)
                        if report['identity']['version'].get('platform') != 'Conjet Native OCI':
                            raise RuntimeError('expected the packaged native Docker engine')
                        if profile != 'DC-014' and getattr(args, 'assets', None):
                            work_phase = enter_phase('service image setup')
                            fixture_assets.seed(connection, args.assets, profile, report)
                        work_phase = enter_phase('API fixture')
                        if profile == 'DC-079':
                            if witness is None and getattr(args, 'upgrade_witness', None):
                                witness = json.loads(args.upgrade_witness.read_text()).get('upgrade_rehearsal')
                            if not isinstance(witness, dict):
                                raise ValueError('missing upgrade_rehearsal in DC-079 report')
                            options['release_rehearsal'] = partial(verify_native_witness, witness=witness)
                        if profile in ('DC-083', 'DC-084'):
                            options['swarm_nodes'] = native_swarm.fixture(
                                lambda: connection, core, selection(profile), report.setdefault('native_swarm', {}))
                        report['compatibility'] = fixture(
                            profile, connection, core, report['identity'],
                            seed_alpine=profile in NATIVE_IMAGE_CASES,
                            host_gateway=host_gateway_fixture(report) if profile == 'DC-057' else None,
                            restart_engine=restart_vm if profile in RESTART_CASES else None,
                            tls_registry=(tls_fixture(home, report, basic=profile in TLS_BASIC_CASES,
                                                      separate_issuer=profile in TLS_ISSUER_CASES,
                                                      identity_refresh=profile == TLS_REFRESH_CASE,
                                                      index=profile in TLS_INDEX_CASES)
                                          if profile in TLS_AUTH_CASES else None),
                            # Return the fixture receipt before the outer alarm starts teardown.
                            work_deadline=work_end - 0.1, **options,
                        )
                    finally:
                        enter_cleanup()
                        cleanup_started = time.monotonic()
                        if process is not None:
                            # Return unused work time to the stop RPC while keeping
                            # 1.5s for process exit, reaping, and ownership checks.
                            stop_budget = max(0.001, remaining_case_timeout(5) - 1.5)
                            report['stop_request_budget_seconds'] = stop_budget
                            stop_session(process, control, launch['daemon_request'], report,
                                         request_timeout=stop_budget)
                            report['isolated_processes_gone'] = not any(
                                path.is_relative_to(root) for path in launch['processes']().values())
                            boot = home / 'logs/native-boot.jsonl'
                            if boot.is_file():
                                records = [json.loads(line) for line in boot.read_text().splitlines()]
                                report['shutdown'] = next((row for row in reversed(records)
                                                           if row.get('event') == 'shutdown'), {})
            finally:
                report['scratch_removed'] = root is None or not root.exists()
                report['production_unchanged'] = production_snapshot() == before
    except (Exception, KeyboardInterrupt) as error:
        report['error'] = f'{type(error).__name__}: {error}'
        report['timed_out'] = isinstance(error, (TimeoutError, subprocess.TimeoutExpired, CleanupDeadline))
        report['timeout_phase' if report['timed_out'] else 'failure_phase'] = work_phase
        # Retain cleanup evidence on harness defects, but propagate them instead
        # of treating a programming error as a Docker compatibility failure.
        if not isinstance(error, (AssertionError, HTTPException, KeyboardInterrupt, OSError,
                                  RuntimeError, ValueError, subprocess.SubprocessError)):
            raise
    finally:
        if cleanup_started is not None:
            report['cleanup_elapsed_seconds'] = round(time.monotonic() - cleanup_started, 4)
        write_receipt(args.evidence, report, profile, started, wall_budget)
    return 0 if report['passed'] else 1


def write_receipt(evidence, report, profile, started, wall_budget):
    elapsed = time.monotonic() - started
    report['elapsed_seconds'] = elapsed
    report['timed_out'] = report.get('timed_out', False) or elapsed > wall_budget
    shutdown = report.get('shutdown', {})
    report['runtime_cleanup'] = all(report.get(key) is True for key in
                                    ('children_reaped', 'isolated_processes_gone', 'scratch_removed'))
    report['runtime_cleanup'] &= (not report.get('forced_cleanup') and not report.get('graceful_stop_error')
                                  and shutdown.get('guest_cleanup') == 'complete'
                                  and shutdown.get('reclaim_failures') == 0)
    lane = report.get('compatibility', {})
    row = lane.get('cases', {}).get(profile)
    if row is not None:
        row['fixture_elapsed_seconds'] = row['elapsed_seconds']
        if row.get('timed_out'):
            report['timed_out'] = True
            report.setdefault('timeout_phase', row.get('timeout_phase', 'API fixture'))
        row.update(elapsed_seconds=elapsed, wall_budget_seconds=wall_budget,
                   timed_out=report['timed_out'])
        row['passed'] &= (report['runtime_cleanup'] and report.get('production_unchanged') is True
                          and not report['timed_out'] and 'error' not in report)
        report['passed'] = row['passed'] and lane['endpoint_verified_after']
    with evidence.open('x') as stream:
        json.dump(report, stream, indent=2)
        stream.write('\n')
