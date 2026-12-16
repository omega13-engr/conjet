"""Inventory checks and explicit, fail-closed expanded compatibility execution."""

import argparse
import ast
from contextlib import contextmanager
from contextvars import ContextVar
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import select
import signal
import socket
import stat
import subprocess
import time
import unittest

if __package__:
    from .bounded_disk import ENTER, LEAVE, SIZE_MIB
    from .identity import SCRATCH, sha256
    from .workloads import ensure_alpine
else:
    from bounded_disk import ENTER, LEAVE, SIZE_MIB
    from identity import SCRATCH, sha256
    from workloads import ensure_alpine

HERE = Path(__file__).resolve().parent
MATRIX = HERE / 'matrix.json'
MAX_CASE_TIMEOUT_SECONDS = 300
RUNNER_FILES = ('run.py', 'identity.py', 'workloads.py', 'bounded_disk.py',
                'lost_reply.py', 'registry_tls_lane.py', 'mixed_pressure.py',
                'host_gateway.py', 'vpn_proxy.py', 'release_rehearsal.py', 'host_gateway_guest.py',
                'deadline.py', 'native_cold.py', 'native_fixtures.py', 'fixture_assets.py', 'native_swarm.py', 'reference_cold.py', 'offline_alpine.py')
RESOURCE_LISTS = {
    'containers': ('/containers/json?all=1', None, 'Id'),
    'images': ('/images/json?all=1', None, 'Id'),
    'networks': ('/networks', None, 'Id'),
    'volumes': ('/volumes', 'Volumes', 'Name'),
}


_case_deadline = ContextVar('case_deadline', default=None)
_operation_deadline = ContextVar('operation_deadline', default=None)


def remaining_case_timeout(limit):
    deadlines = [value for value in (_case_deadline.get(), _operation_deadline.get())
                 if value is not None]
    if not deadlines:
        return limit
    return min(limit, max(0.000001, min(deadlines) - time.monotonic()))


def validate(matrix, root=HERE):
    seen = set()
    targets = set()
    methods = {}
    for case in matrix['cases']:
        if case['id'] in seen:
            raise ValueError('duplicate case ID: ' + case['id'])
        seen.add(case['id'])
        target = (case['test_file'], case['test_name'])
        if target in targets:
            raise ValueError('duplicate test target: ' + case['id'])
        targets.add(target)
        if case['profile'] not in ('single-host', 'swarm', 'advanced'):
            raise ValueError('unknown profile: ' + case['id'])
        path = (root / case['test_file']).resolve()
        if not path.is_relative_to(root.resolve()) or not path.is_file():
            raise ValueError('missing or escaping test file: ' + case['id'])
        for file in case.get('support_files', ()):
            support = (root / file).resolve()
            if not support.is_relative_to(root.resolve()) or not support.is_file():
                raise ValueError('missing or escaping support file: ' + case['id'])
        if path not in methods:
            tree = ast.parse(path.read_text())
            classes = [node for node in tree.body if isinstance(node, ast.ClassDef)
                       and node.name == 'CompatibilityTests']
            methods[path] = ({item.name for item in classes[0].body if isinstance(item, ast.FunctionDef)}
                             if len(classes) == 1 else set())
        if case['test_name'] not in methods[path]:
            raise ValueError('missing test method: ' + case['id'])
        restarts = case.get('required_restarts', 0)
        if type(restarts) is not int or not 0 <= restarts <= 8:
            raise ValueError('invalid restart count: ' + case['id'])
        if 'timeout_seconds' in case:
            timeout = case['timeout_seconds']
            if type(timeout) is not int or not 1 <= timeout <= MAX_CASE_TIMEOUT_SECONDS:
                raise ValueError('invalid case timeout: ' + case['id'])
        if not case['acceptance'].strip():
            raise ValueError('missing acceptance: ' + case['id'])
    if not seen:
        raise ValueError('empty matrix')


class CaseResult(unittest.TestResult):
    deadline_expired = False

    def addError(self, test, err):
        # A host command may exhaust the work budget just before SIGALRM.
        if isinstance(err[1], (TimeoutError, subprocess.TimeoutExpired)) and remaining_case_timeout(1) <= 0.26:
            self.deadline_expired = True
        super().addError(test, err)


def qualified(result, expected):
    return (expected > 0 and result.testsRun == expected and result.wasSuccessful()
            and not result.skipped and not result.expectedFailures
            and not result.unexpectedSuccesses)


def selection(profile):
    matrix = json.loads(MATRIX.read_text())
    validate(matrix)
    cases = matrix['cases']
    if profile == 'all':
        return cases
    grouped = [case for case in cases if profile == case['profile']]
    if grouped:
        return grouped
    requested = profile.split(',')
    ids = set(requested)
    if len(ids) != len(requested) or ids - {case['id'] for case in cases}:
        raise ValueError('expected a known profile or a comma-separated list of distinct case IDs')
    return [case for case in cases if case['id'] in ids]


def profile_argument(profile):
    try:
        selection(profile)
    except ValueError as error:
        raise argparse.ArgumentTypeError(str(error)) from error
    return profile


def load_tests(pattern='test_*.py'):
    # Discovery loads repository-owned test modules; no commands come from the manifest.
    discovered = unittest.TestLoader().discover(str(HERE / 'cases'), pattern=pattern)
    return {test.id().rsplit('.', 2)[0] + '.' + test._testMethodName: test
            for module in discovered for cls in module for test in cls}


class CaseSession:
    def __init__(self, connection, restart=None, engine_rss=None, published_tcp=None,
                 bind_stager=None, runtime_metrics=None, auth_registry=None, lost_reply=None,
                 tls_registry=None, mixed_pressure=None, host_gateway=None, vpn_proxy=None, release_rehearsal=None, swarm_nodes=None, port_fixture=None):
        self.connection = connection
        self._restart = restart
        self.restarts = 0
        self.observation = None
        self.measurements = {}
        self._engine_rss = engine_rss
        self._published_tcp = published_tcp
        self._bind_stager = bind_stager
        self._runtime_metrics = runtime_metrics
        self._auth_registry = auth_registry
        self._lost_reply = lost_reply
        self._tls_registry = tls_registry
        self._mixed_pressure = mixed_pressure
        self._host_gateway = host_gateway
        self._vpn_proxy = vpn_proxy
        self._release_rehearsal = release_rehearsal
        self._swarm_nodes = swarm_nodes
        self._port_fixture = port_fixture
        self.runtime_measurements = {}

    def restart_engine(self, maintenance=None):
        if self._restart is None:
            raise RuntimeError('launcher did not provide verified engine restart')
        self.connection = self._restart() if maintenance is None else self._restart(maintenance)
        self.restarts += 1

    def published_ports(self):
        if self._port_fixture is None:
            raise RuntimeError('launcher did not provide scoped TCP and UDP publication endpoints')
        self.connection.connect()
        self.connection.close()
        return self._port_fixture()

    @contextmanager
    def owned_swarm_nodes(self):
        if self._swarm_nodes is None:
            raise RuntimeError('launcher did not provide a verified three-node Swarm topology')
        self.connection.connect()
        self.connection.close()
        with self._swarm_nodes() as nodes:
            yield nodes

    @contextmanager
    def bounded_disk_fixture(self, mebibytes):
        if mebibytes != SIZE_MIB:
            raise ValueError('invalid bounded disk size')
        self.restart_engine(ENTER)
        try:
            yield
        finally:
            self.restart_engine(LEAVE)

    def tls_registry_witness(self, image=None, *, publish=False, auth=False):
        if self._tls_registry is None:
            raise RuntimeError('launcher did not provide scoped registry trust')
        if auth:
            return self._tls_registry(self, image, auth=True)
        return self._tls_registry(self, image, publish=publish)

    def mac_loopback_services(self):
        if self._host_gateway is None:
            raise RuntimeError('launcher did not provide verified Mac loopback origins')
        return self._host_gateway(self)

    def installed_upgrade_witness(self):
        if self._release_rehearsal is None:
            raise RuntimeError('launcher did not provide the installed upgrade rehearsal')
        return self._release_rehearsal(self)

    def vpn_proxy_services(self):
        if self._vpn_proxy is None:
            raise RuntimeError('launcher did not provide the owned split-tunnel and proxy fixture')
        return self._vpn_proxy(self)

    def mixed_pressure_probe(self, test, image, owner):
        if self._mixed_pressure is None:
            raise RuntimeError('launcher did not provide an owned pressure probe')
        return self._mixed_pressure(self, test, image, owner)

    def suppress_guest_exec_reply(self, identifier, workload, command):
        if self._lost_reply is None:
            raise RuntimeError('launcher did not provide the owned guest reply fixture')
        return self._lost_reply(self, identifier, workload, command)

    remaining_timeout = staticmethod(remaining_case_timeout)

    @contextmanager
    def operation_budget(self, seconds):
        local = time.monotonic() + remaining_case_timeout(seconds)
        token = _operation_deadline.set(local)
        try:
            yield
        finally:
            _operation_deadline.reset(token)
        if time.monotonic() > local:
            raise TimeoutError('compatibility operation deadline exceeded')

    @staticmethod
    def _read_progress(process, deadline, observe):
        """Observe merged CLI output while the normal process-group deadline is active."""
        output = bytearray()
        while True:
            left = remaining_case_timeout(deadline - time.monotonic())
            if left <= 0 or not select.select([process.stdout], [], [], left)[0]:
                raise TimeoutError('host progress deadline exceeded')
            chunk = os.read(process.stdout.fileno(), 65536)
            if not chunk:
                break
            output.extend(chunk)
            if len(output) > 1024 * 1024:
                raise RuntimeError('host progress exceeds 1 MiB')
            observe(output)
        process.wait(timeout=remaining_case_timeout(deadline - time.monotonic()))
        return output.decode('utf-8', errors='replace'), ''

    def run_host(self, arguments, *, timeout, input=None, progress=None, **options):
        # CLI tools can start child processes. Own this command's process
        # group so canceling the request can reap both the CLI and plugins.
        # Reserve time to reap plugin process groups before the work alarm.
        budget = remaining_case_timeout(timeout + 0.25) - 0.25
        if budget <= 0:
            raise TimeoutError('no time left for the host command')
        if progress is not None and (input is not None or not options.get('text')):
            raise ValueError('progress requires text output and no input')
        deadline = time.monotonic() + budget
        process = None
        mask = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGALRM})
        try:
            try:
                stderr = subprocess.PIPE if progress is None else subprocess.STDOUT
                process = subprocess.Popen(arguments, stdout=subprocess.PIPE, stderr=stderr,
                                           start_new_session=True, **options)
            finally:
                signal.pthread_sigmask(signal.SIG_SETMASK, mask)
            if progress is None:
                stdout, stderr = process.communicate(input=input, timeout=remaining_case_timeout(budget))
            else:
                stdout, stderr = self._read_progress(process, deadline, progress)
        except BaseException:
            if process is not None:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait(timeout=remaining_case_timeout(3))
            raise
        finally:
            if process is not None:
                for stream in (process.stdin, process.stdout, process.stderr):
                    if stream is not None:
                        stream.close()
        return subprocess.CompletedProcess(arguments, process.returncode, stdout, stderr)

    def request(self, method, path, body=None):
        payload = json.dumps(body).encode() if body is not None else None
        headers = {'Content-Type': 'application/json'} if payload is not None else {}
        prior_timeout = getattr(self.connection, 'timeout', None)
        try:
            if type(prior_timeout) in (int, float):
                self.connection.timeout = remaining_case_timeout(prior_timeout)
            self.connection.request(method, path, body=payload, headers=headers)
            with self.connection.getresponse() as response:
                data = response.read(1024 * 1024 + 1)
                if len(data) > 1024 * 1024:
                    raise RuntimeError('compatibility response exceeds 1 MiB')
                return response.status, data
        finally:
            self.connection.close()
            if type(prior_timeout) in (int, float):
                self.connection.timeout = prior_timeout

    def record(self, observation):
        if self.observation is not None or not observation:
            raise ValueError('a case must record one non-empty observation')
        self.observation = json.loads(json.dumps(observation, allow_nan=False))

    @contextmanager
    def published_tcp(self, port):
        if type(port) is not int or not 0 < port <= 65535:
            raise ValueError('invalid loopback publication port')
        self.connection.connect()
        self.connection.close()
        if self._published_tcp is not None:
            channel = self._published_tcp(port)
        elif self.connection.server_version.get('platform') == 'Conjet Native OCI':
            channel = socket.create_connection(('127.0.0.1', port), timeout=5)
        else:
            raise RuntimeError('launcher did not provide a verified guest loopback relay')
        with channel as stream:
            yield stream

    def auth_registry_fixture(self, config, layers, *, manifest_gate=None):
        if self._auth_registry is None:
            raise RuntimeError('launcher did not reserve a private registry')
        self.connection.connect()
        self.connection.close()
        if manifest_gate is None:
            return self._auth_registry(config, layers)
        return self._auth_registry(config, layers, manifest_gate=manifest_gate)

    def push_registry_fixture(self):
        if self._auth_registry is None:
            raise RuntimeError('launcher did not reserve an owned registry')
        self.connection.connect()
        self.connection.close()
        return self._auth_registry(None, None, push=True)

    def bind_fixture_root(self):
        root = self.connection.root
        if self._bind_stager is not None:
            owned = root / 'host-binds'
            owned.mkdir(mode=0o700, exist_ok=True)
        elif self.connection.server_version.get('platform') == 'Conjet Native OCI':
            owned = root / 'h/run/native-data/binds'
        else:
            raise RuntimeError('launcher did not provide a verified bind fixture root')
        info = owned.lstat()
        if (owned.resolve(strict=True) != owned or not stat.S_ISDIR(info.st_mode)
                or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o700):
            raise RuntimeError('invalid owned bind fixture root')
        return owned

    @contextmanager
    def stage_bind_fixtures(self, paths):
        root = self.bind_fixture_root()
        if not paths or len(paths) > 8 or len(set(paths)) != len(paths):
            raise ValueError('invalid bind fixture count')
        for source in paths:
            info = source.lstat()
            if (source.resolve(strict=True) != source or source.parent.parent != root
                    or source.parent.stat().st_uid != os.geteuid()
                    or not stat.S_ISREG(info.st_mode) or info.st_nlink != 1
                    or info.st_uid != os.geteuid() or not 0 < info.st_size <= 64 * 1024):
                raise ValueError('bind fixture source must be a bounded owned regular file')
        if len({item.parent for item in paths}) != 1:
            raise ValueError('bind fixtures must share the same owned leaf directory')
        self.connection.connect()
        self.connection.close()
        if self._bind_stager is None:
            yield
        else:
            with self._bind_stager(paths):
                yield

    def runtime_sampler(self):
        from core_metrics import native_sampler

        if self._runtime_metrics is None:
            if self.connection.server_version.get('platform') != 'Conjet Native OCI':
                raise RuntimeError('launcher did not provide reference runtime telemetry')
            source = native_sampler(self.connection)
        else:
            source = self._runtime_metrics

        def sample(label):
            if label in self.runtime_measurements:
                raise ValueError('runtime telemetry sample name is already recorded')
            observation = source()
            self.runtime_measurements[label] = json.loads(json.dumps(observation, allow_nan=False))
            return observation

        return sample

    def sample_engine_rss(self, label):
        if label in self.measurements:
            raise ValueError('engine RSS sample name is already recorded')
        if self._engine_rss is None:
            if self.connection.server_version.get('platform') != 'Conjet Native OCI':
                raise RuntimeError('launcher did not provide a reference engine RSS probe')
            peer = self.connection.peer(timeout=2)
            try:
                peer.connect()
                rss_kib = subprocess.run(
                    ['/bin/ps', '-p', str(peer.expected_pid), '-o', 'rss='],
                    capture_output=True, text=True, check=True, timeout=5,
                ).stdout.strip()
            finally:
                peer.close()
            size = int(rss_kib) * 1024
        else:
            size = self._engine_rss()
        if type(size) is not int or size <= 0:
            raise RuntimeError('invalid engine RSS sample')
        self.measurements[label] = size
        return size

    def resources(self):
        inventory = {}
        api_version = self.connection.server_version['ApiVersion']
        for kind, (path, envelope, key) in RESOURCE_LISTS.items():
            status, body = self.request('GET', f'/v{api_version}{path}')
            if status != 200:
                raise RuntimeError(f'cannot verify {kind} cleanup: HTTP {status}')
            items = json.loads(body)
            if envelope:
                items = items[envelope]
                if items is None:
                    items = []
            if not isinstance(items, list):
                raise RuntimeError(f'invalid {kind} inventory')
            if kind == 'images':
                inventory[kind] = sorted(
                    (item[key], sorted(item.get('RepoTags') or []), sorted(item.get('RepoDigests') or []))
                    for item in items
                )
            elif kind == 'networks':
                fields = ('Name', 'Driver', 'Scope', 'Internal', 'Attachable', 'Ingress',
                          'EnableIPv6', 'IPAM', 'Options', 'Labels')
                inventory[kind] = sorted((item[key], {field: item.get(field) for field in fields})
                                         for item in items)
            else:
                inventory[kind] = sorted(item[key] for item in items)
        return inventory


def ignore_engine_bridge_recreation(inventory):
    networks = sorted(
        ('default-bridge' if metadata['Name'] == metadata['Driver'] == 'bridge'
         and metadata['Scope'] == 'local' else identifier, metadata)
        for identifier, metadata in inventory['networks']
    )
    return {**inventory, 'networks': networks}


class CleanupDeadline(KeyboardInterrupt):
    """Interrupt a stuck cleanup without letting unittest treat it as a test error."""


def bounded_timeout(timeout):
    return type(timeout) in (int, float) and 0 < timeout <= MAX_CASE_TIMEOUT_SECONDS


@contextmanager
def preparation_deadline(timeout, cleanup_reserve, *, started=None):
    if not bounded_timeout(timeout) or not 0 < cleanup_reserve < timeout:
        raise ValueError('invalid preparation and cleanup budget')
    hard = (time.monotonic() if started is None else started) + timeout
    interrupted = False
    cleaning = False

    def enter_cleanup():
        nonlocal cleaning
        cleaning = True
        signal.setitimer(signal.ITIMER_REAL, max(0.000001, hard - time.monotonic()))

    def expire(_signum, _frame):
        nonlocal interrupted
        if cleaning:
            raise CleanupDeadline('compatibility preparation cleanup deadline exceeded')
        interrupted = True
        enter_cleanup()
        raise TimeoutError('compatibility preparation deadline exceeded')

    previous = signal.signal(signal.SIGALRM, expire)
    token = _case_deadline.set(hard)
    try:
        signal.setitimer(signal.ITIMER_REAL, max(0.000001, hard - cleanup_reserve - time.monotonic()))
        yield enter_cleanup
        if interrupted or time.monotonic() > hard:
            raise TimeoutError('compatibility preparation deadline exceeded')
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)
        _case_deadline.reset(token)


def execute_case(test, connection, timeout, restart=None, engine_rss=None,
                 published_tcp=None, bind_stager=None, runtime_metrics=None, auth_registry=None,
                 lost_reply=None, tls_registry=None, mixed_pressure=None, host_gateway=None,
                 vpn_proxy=None, release_rehearsal=None, swarm_nodes=None, port_fixture=None,
                 *, abort_lane=None, setup_seconds=0, inventory_reserve=20):
    if not bounded_timeout(timeout):
        raise ValueError('case timeout must be positive and at most 300 seconds')
    if type(setup_seconds) not in (int, float) or not 0 <= setup_seconds < timeout:
        raise ValueError('case preparation exhausted its wall-clock budget')
    started = time.monotonic()
    remaining = timeout - setup_seconds
    deadline = started + remaining
    # Leave time for context managers and inventory, then reserve time for the
    # owner to stop the isolated engine if a fixture cannot release resources.
    abort_reserve = min(40, remaining / 5) if abort_lane is not None else 0
    cleanup_deadline = deadline - abort_reserve
    work_deadline = cleanup_deadline - min(inventory_reserve, remaining / 5)
    row = {'passed': False, 'cleanup': False, 'wall_budget_seconds': timeout}
    if setup_seconds:
        row['preparation_seconds'] = setup_seconds
    phase = 'setup'
    stage = 'work'
    cleanup_expired = False

    def arm(until):
        _case_deadline.set(until)
        signal.setitimer(signal.ITIMER_REAL, max(0.000001, until - time.monotonic()))

    def expired(_signum, _frame):
        nonlocal stage, cleanup_expired
        row['timed_out'] = True
        row.setdefault('timeout_phase', phase)
        if 'timeout_stack' not in row:
            frames = []
            while _frame and len(frames) < 16:
                code = _frame.f_code
                frames.append(f'{Path(code.co_filename).name}:{_frame.f_lineno} {code.co_name}')
                _frame = _frame.f_back
            row['timeout_stack'] = frames
        if stage == 'work':
            stage = 'fixture-cleanup'
            arm(cleanup_deadline)
            raise TimeoutError('compatibility case deadline exceeded')
        cleanup_expired = True
        # ExitStack invokes all registered callbacks even if a previous one
        # timed out. Keep interrupting blocked callbacks until the outer VM
        # launcher takes over and restores its own cleanup deadline.
        signal.setitimer(signal.ITIMER_REAL, 0.2)
        raise CleanupDeadline(f'compatibility {phase} deadline exceeded')

    # A cold launcher can own a second alarm outside this fixture. Save its
    # absolute expiry so entering the fixture cannot reset its work budget.
    delay, interval = signal.setitimer(signal.ITIMER_REAL, 0)
    outer_alarm = time.monotonic() + delay if delay else None
    previous = signal.signal(signal.SIGALRM, expired)
    deadline_token = _case_deadline.set(None)
    try:
        arm(work_deadline)
        session = CaseSession(connection, restart, engine_rss, published_tcp, bind_stager,
                              runtime_metrics, auth_registry, lost_reply, tls_registry,
                              mixed_pressure, host_gateway, vpn_proxy, release_rehearsal,
                              swarm_nodes, port_fixture)
        test.compatibility = session
        baseline = None
        try:
            baseline = session.resources()
            phase = 'test'
            result = CaseResult()
            test.run(result)
            row['passed'] = qualified(result, 1) and session.observation is not None
            if result.deadline_expired:
                row['timed_out'] = True
                row.setdefault('timeout_phase', phase)
            row['details'] = {
                name: [message for _, message in getattr(result, name)]
                for name in ('failures', 'errors', 'skipped', 'expectedFailures')
            }
            row['observation'] = session.observation
        except (Exception, KeyboardInterrupt) as error:
            row['error'] = f'{type(error).__name__}: {error}'
            if isinstance(error, KeyboardInterrupt) and not isinstance(error, CleanupDeadline):
                row['interrupted'] = True

        if not cleanup_expired and baseline is not None:
            phase = 'inventory cleanup'
            stage = 'fixture-cleanup'
            try:
                arm(cleanup_deadline)
                after = session.resources()
                row['cleanup'] = after == baseline
                if session.restarts and not row['cleanup']:
                    # The engines recreate their built-in bridge on restart.
                    row['cleanup'] = (ignore_engine_bridge_recreation(after)
                                      == ignore_engine_bridge_recreation(baseline))
                    if row['cleanup']:
                        row['engine_managed_bridge_recreated'] = True
                if not row['cleanup']:
                    row['resources'] = {'before': baseline, 'after': after}
            except (Exception, CleanupDeadline) as error:
                row['cleanup'] = False
                row['cleanup_error'] = f'{type(error).__name__}: {error}'

        if not row['cleanup'] and abort_lane is not None:
            phase = 'owned lane teardown'
            stage = 'lane-teardown'
            row['lane_aborted'] = True
            try:
                arm(deadline)
                row['owned_teardown'] = abort_lane()
            except (Exception, CleanupDeadline) as error:
                row['owned_teardown_error'] = f'{type(error).__name__}: {error}'
        if session.measurements:
            row['engine_rss_bytes'] = session.measurements
        if session.runtime_measurements:
            row['runtime_measurements'] = session.runtime_measurements
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)
        _case_deadline.reset(deadline_token)
        if outer_alarm is not None:
            signal.setitimer(signal.ITIMER_REAL, max(0.000001, outer_alarm - time.monotonic()), interval)

    row['elapsed_seconds'] = setup_seconds + (time.monotonic() - started)
    if row['elapsed_seconds'] > timeout:
        row['timed_out'] = True
        row.setdefault('timeout_phase', phase)
    row['passed'] = row['passed'] and row['cleanup'] and not row.get('timed_out', False)
    return row


def case_hash(case):
    files = [case['test_file'], *case.get('support_files', ())]
    if len(files) == 1:
        return sha256(HERE / files[0])
    manifest = {file: sha256(HERE / file) for file in files}
    return hashlib.sha256(json.dumps(manifest, sort_keys=True).encode()).hexdigest()


def runner_hashes():
    return {file: sha256(HERE / file) for file in RUNNER_FILES}


def same_engine_new_peer(before, after):
    old, new = before['endpoint'], after['endpoint']
    return (all(new[key] == old[key] for key in ('path', 'peer_path', 'peer_sha256'))
            and new['peer_pid'] != old['peer_pid']
            and after['version'] == before['version'])


def record_lane(profile, connection, executable, identity, timeout=60, restart_engine=None,
                engine_rss=None, published_tcp=None, bind_stager=None, runtime_metrics=None,
                auth_registry=None, lost_reply=None, tls_registry=None, mixed_pressure=None, host_gateway=None, vpn_proxy=None, release_rehearsal=None, swarm_nodes=None, port_fixture=None, *, abort_lane=None, case_setup_seconds=None, seed_alpine=True, work_deadline=None):
    matrix = sha256(MATRIX)
    harness = runner_hashes()
    selected = selection(profile)
    if not selected or not bounded_timeout(timeout):
        raise ValueError('a non-empty profile and bounded case timeout are required')
    setup = case_setup_seconds or {}
    if set(setup) - {case['id'] for case in selected}:
        raise ValueError('preparation receipt does not belong to the selected cases')
    fixtures = {case['id']: case_hash(case) for case in selected}
    tests = (load_tests(Path(selected[0]['test_file']).name)
             if work_deadline is not None and len(selected) == 1 else load_tests())
    rows = {}
    start = connection.capture(executable)
    if start != identity:
        raise RuntimeError('Docker endpoint changed before running the compatibility lane')
    live = start
    # Pull the immutable workload once per disposable lane. In-memory case
    # inventories still verify every resource relative to their own baseline.
    seeded = ensure_alpine(CaseSession(connection)) if seed_alpine else None
    transitions = []

    def restart(maintenance=None):
        nonlocal connection, live
        if maintenance is not None and (case['id'] != 'DC-014' or maintenance not in (ENTER, LEAVE)):
            raise ValueError('unexpected engine maintenance operation')
        if connection.capture(executable) != live:
            raise RuntimeError('Docker endpoint changed before the fixture restart')
        previous = live
        connection = restart_engine() if maintenance is None else restart_engine(maintenance)
        live = connection.capture(executable)
        if not same_engine_new_peer(previous, live):
            raise RuntimeError('restart did not restore the same engine in a new process')
        transitions.append({'case': case['id'], 'before': previous, 'after': live})
        return connection

    for case in selected:
        key = Path(case['test_file']).stem + '.' + case['test_name']
        fixture = fixtures[case['id']]
        if case_hash(case) != fixture:
            raise RuntimeError(f"fixture changed before running {case['id']}")
        prior_restarts = len(transitions)
        budget = case.get('timeout_seconds', timeout)
        if work_deadline is not None:
            budget = min(budget, work_deadline - time.monotonic())
            if budget <= 0:
                raise TimeoutError('no time remains for the compatibility fixture')
        row = execute_case(tests[key], connection, budget,
                           restart if restart_engine else None, engine_rss, published_tcp, bind_stager,
                           runtime_metrics, auth_registry, lost_reply, tls_registry, mixed_pressure, host_gateway, vpn_proxy, release_rehearsal, swarm_nodes, port_fixture,
                           abort_lane=abort_lane, setup_seconds=setup.get(case['id'], 0),
                           inventory_reserve=0.15 if work_deadline is not None else 20)
        count = len(transitions) - prior_restarts
        if count != case.get('required_restarts', 0):
            row['passed'] = False
            row['restart_error'] = f"expected {case.get('required_restarts', 0)} verified restarts, got {count}"
        row['fixture_sha256'] = fixture
        rows[case['id']] = row
        if row.get('interrupted') or not row['cleanup']:
            break
    if (matrix != sha256(MATRIX) or harness != runner_hashes()
            or any(case_hash(case) != fixtures[case['id']] for case in selected)):
        raise RuntimeError('compatibility harness changed while running the lane')
    return {'profile': profile, 'matrix_sha256': matrix, 'harness_sha256': harness, 'cases': rows,
            'seeded_alpine': seeded, 'restarts': transitions, 'endpoint_verified_after': bool(rows) and all(row['cleanup'] for row in rows.values())
            and connection.capture(executable) == live}


def compare(profile, candidate, reference):
    selected = selection(profile)
    expected = {case['id']: case_hash(case) for case in selected}
    matrix = sha256(MATRIX)
    harness = runner_hashes()
    receipt = {'matrix_sha256': matrix, 'harness_sha256': harness, 'profile': profile,
               'cases': {}, 'passed': False}
    for report in (candidate, reference):
        lane = report.get('compatibility', {})
        if (lane.get('profile') != profile or lane.get('matrix_sha256') != matrix
                or lane.get('harness_sha256') != harness
                or lane.get('endpoint_verified_after') is not True
                or set(lane.get('cases', {})) != expected.keys()):
            raise ValueError('missing or mismatched compatibility lane')
        for key, fixture in expected.items():
            if lane['cases'][key].get('fixture_sha256') != fixture:
                raise ValueError(f'fixture identity changed for {key}')
    left, right = (report['identity'] for report in (candidate, reference))
    if (left['endpoint']['path'] == right['endpoint']['path']
            or left['endpoint']['peer_sha256'] == right['endpoint']['peer_sha256']
            or left['version'].get('platform') != 'Conjet Native OCI'
            or right['version'].get('platform') != 'Docker Engine - Community'
            or left['version']['Arch'] != right['version']['Arch']
            or left['version']['Os'] != 'linux' or right['version']['Os'] != 'linux'):
        raise ValueError('expected distinct Conjet and full Docker Engine identities on the same Linux architecture')
    if (candidate.get('runtime_cleanup') is not True or candidate.get('production_unchanged') is not True
            or any(reference.get('cleanup', {}).get(key) is not True
                   for key in ('vm_removed', 'children_reaped', 'production_unchanged'))):
        raise ValueError('launcher cleanup evidence is incomplete')
    artifacts = {
        'candidate': {
            'app': candidate['app_executable_sha256'],
            'engine': candidate['sha256']['Conjet Core'],
            'guest': candidate['sha256']['conjet-launchd-linux-arm64'],
            'kernel': candidate['native_artifacts']['NativeCore/Image'],
        },
        'reference': {'engine': reference['engine_sha256'], 'kernel': reference['kernel_sha256']},
    }
    if (artifacts['candidate']['engine'] != left['endpoint']['peer_sha256']
            or any(not re.fullmatch(r'[a-f0-9]{64}', digest)
                   for role in artifacts.values() for digest in role.values())):
        raise ValueError('launcher artifact identity is incomplete or mismatched')
    receipt['identities'] = {'candidate': left, 'reference': right}
    receipt['artifacts'] = artifacts
    restart_counts = []
    receipt['restarts'] = {}
    for role, report in (('candidate', candidate), ('reference', reference)):
        transitions = report['compatibility'].get('restarts', [])
        latest = report['identity']
        counts = {}
        for transition in transitions:
            key, before, after = (transition[field] for field in ('case', 'before', 'after'))
            if key not in expected or before != latest or not same_engine_new_peer(before, after):
                raise ValueError('unexpected restart evidence for ' + role)
            counts[key] = counts.get(key, 0) + 1
            latest = after
        restart_counts.append(counts)
        receipt['restarts'][role] = transitions

    def inside_case_budget(row):
        budget = row.get('wall_budget_seconds')
        elapsed = row.get('elapsed_seconds')
        return (bounded_timeout(budget) and type(elapsed) in (int, float)
                and 0 <= elapsed <= budget and not row.get('timed_out'))

    for case in selected:
        key = case['id']
        a, b = (report['compatibility']['cases'][key] for report in (candidate, reference))
        observations = [json.dumps(row.get('observation'), sort_keys=True, allow_nan=False)
                        for row in (a, b)]
        receipt['cases'][key] = {
            'passed': (a.get('passed') is True and b.get('passed') is True
                       and all(counts.get(key, 0) == case.get('required_restarts', 0)
                               for counts in restart_counts)
                       and a.get('cleanup') is True and b.get('cleanup') is True
                       and all(inside_case_budget(row) for row in (a, b))
                       and bool(a.get('observation')) and observations[0] == observations[1]),
            'candidate': a, 'reference': b,
        }
    receipt['passed'] = (bool(expected) and candidate.get('passed') is True
                         and reference.get('passed') is True
                         and all(row['passed'] for row in receipt['cases'].values()))
    return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--check', action='store_true', help='validate inventory only; no compatibility claim')
    parser.add_argument('--profile', type=profile_argument, metavar='PROFILE_OR_CASES')
    parser.add_argument('--candidate', type=Path)
    parser.add_argument('--reference', type=Path)
    parser.add_argument('--evidence', type=Path)
    args = parser.parse_args()
    if args.check:
        print(f"Inventory valid: {len(selection('all'))} mapped contracts; runtime qualification NOT performed")
        return 0
    if not args.profile or not all((args.candidate, args.reference, args.evidence)):
        parser.error('runtime qualification requires a profile, both launcher receipts and a new evidence path')
    output = args.evidence.resolve()
    if not output.is_relative_to(SCRATCH):
        parser.error('write evidence under ExternalSSD scratch')
    files = {'candidate': args.candidate, 'reference': args.reference}
    os.umask(0o077)
    with output.open('x') as stream:
        receipt = {'passed': False}
        try:
            inputs = {name: path.read_bytes() for name, path in files.items()}
            receipt = compare(args.profile, **{name: json.loads(raw) for name, raw in inputs.items()})
            receipt['receipts'] = {name: {'path': str(files[name]), 'sha256': hashlib.sha256(raw).hexdigest()}
                                   for name, raw in inputs.items()}
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            receipt['error'] = str(error)
        json.dump(receipt, stream, indent=2)
        stream.write('\n')
    return 0 if receipt['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
