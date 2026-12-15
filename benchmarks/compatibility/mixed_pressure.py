"""Own bounded native and stock pressure probes for the differential matrix."""
from contextlib import ExitStack, contextmanager
import json
from pathlib import Path, PurePosixPath
import re
import runpy
import subprocess
import time

from .cases.core_metrics import native_sampler
from .cases.support import container as workload_container, exec_command as workload_exec
from .identity import socket_stat

mib = 1024 * 1024


def configure_native(environment):
    mode = environment.get('CONJET_NATIVE_QUALIFICATION')
    if mode is None:
        environment['CONJET_NATIVE_QUALIFICATION'] = 'compatibility-pressure'
    elif mode == 'compatibility-reply-loss' or mode.startswith('compatibility-registry:'):
        environment['CONJET_NATIVE_COMPAT_PRESSURE'] = '1'
    else:
        raise ValueError('mixed pressure requires a disposable compatibility profile')


def native_fixture():
    @contextmanager
    def provision(session, test, _base, prefix):
        session.connection.connect()
        session.connection.close()
        if not re.fullmatch(r'conjet-mixed-pressure-[0-9a-f]{12}', prefix):
            raise ValueError('invalid native pressure fixture owner')
        benchmark = Path(__file__).resolve().parents[1] / 'native-oci-live-install.py'
        probe = NativeProbe(session, test, runpy.run_path(str(benchmark)))
        try:
            yield probe
        finally:
            probe.close()
    return provision


def reference_fixture(guest):
    @contextmanager
    def provision(session, test, base, prefix):
        session.connection.connect()
        session.connection.close()
        if session.connection.server_version['platform'] != 'Docker Engine - Community':
            raise RuntimeError('reference pressure requires the pinned Docker endpoint')
        if not re.fullmatch(r'conjet-mixed-pressure-[0-9a-f]{12}', prefix):
            raise ValueError('invalid reference pressure fixture owner')
        with ExitStack() as resources:
            yield ReferenceProbe(guest, session, test, resources, base, prefix)
    return provision


class NativeProbe:
    def __init__(self, session, test, client):
        self.session, self.test, self.client = session, test, client
        docker = session.connection
        assert docker.server_version['platform'] == 'Conjet Native OCI'
        record = docker.root / 'h/logs/native-boot.jsonl'
        assert record.resolve(strict=True) == record
        with record.open('rb') as source:
            data = source.readline(64 * 1024 + 1)
        assert data.endswith(b'\n') and len(data) <= 64 * 1024
        ready = json.loads(data)
        self.location, self.pid = Path(ready['session']), ready['pid']
        assert type(self.pid) is int and self.pid > 1
        assert self.location.parent == docker.root / 'h/run'
        assert self.location.resolve(strict=True) == self.location
        actual = subprocess.run(['/bin/ps', '-p', str(self.pid), '-o', 'comm='],
                                check=True, capture_output=True, text=True, timeout=5).stdout.strip()
        assert Path(actual).resolve(strict=True) == Path(docker.identity.peer_path)
        self.handle = None
        self.disposed = False
        self.sampler = native_sampler(docker)

    @contextmanager
    def channel(self):
        docker = self.session.connection
        socket_stat(self.location / 'native-launch.sock', docker.root, docker.forbidden)
        with self.client['channel'](self.location, self.pid) as owned:
            yield owned

    def prepare_bounded_work(self):
        # Sample before admission so telemetry cannot consume the five-second
        # prepared lease while we are waiting to trigger eviction.
        self.low = self.sampler()
        with self.channel() as (stream, _):
            start = self.client['inspect'](stream)
            request = self.client['launch_request'](start, start['image_digest'],
                                               ['/bin/busybox', 'echo', 'owned-parked-oci-slot'])
            request['budget_ms'] = 4500
            prepared = self.client['exchange'](stream, 17, request, 13)
            self.handle = prepared['handle']
            deadline = time.monotonic() + 3
            while prepared['phase'] != 'prepared_ready':
                self.test.assertNotIn(prepared['phase'], ('removed', 'cleanup_failed'))
                self.test.assertLess(time.monotonic(), deadline, 'OCI prepared lease did not reach its barrier')
                prepared = self.client['exchange'](stream, 9, {'handle': self.handle, 'budget_ms': 500}, 13)
                time.sleep(0.02)
            self.test.assertFalse(prepared['prepared_claimed'])
            self.test.assertFalse(prepared['prepared_expired'])
            fresh = self.client['inspect'](stream)
            duplicate = self.client['launch_request'](fresh, fresh['image_digest'], ['/bin/busybox', 'true'])
            self.client['exchange'](stream, 17, duplicate, 15, 'busy')
        before = self.memory()
        self.evictions = before['pressure_evictions']
        lease = before['prepared']
        self.test.assertEqual((lease['handle'], lease['limit_bytes'], lease['scope']),
                              (self.handle, 16 * mib, 'prepared'))
        self.test.assertTrue(lease['sample_valid'] and lease['populated'])

    def memory(self, **request):
        with self.channel() as (stream, boot):
            return self.client['exchange'](stream, 19, {'boot_id': boot, 'budget_ms': 1000, **request}, 19)

    @contextmanager
    def activate(self):
        try:
            started = self.memory(pressure=True)
            self.test.assertTrue(started['requested_pressure'])
            self.test.assertEqual(started['pressure_evictions'], self.evictions + 1)
            until = time.monotonic() + 8
            while True:
                self.high = self.sampler()
                if (self.high['guest']['service_cgroup_memory_events_high'] >
                        self.low['guest']['service_cgroup_memory_events_high']):
                    break
                self.test.assertLess(time.monotonic(), until, 'owned pressure fixture did not cross memory.high')
                time.sleep(0.1)
            yield
        finally:
            self.test.assertFalse(self.memory(pressure=False)['requested_pressure'])

    def verify_bounded_work_disposition(self):
        with self.channel() as (stream, _):
            state = self.client['terminal'](stream, self.handle)
        self.test.assertEqual(state['cleanup'], 'complete')
        self.test.assertFalse(state['prepared_claimed'])
        self.test.assertFalse(state['prepared_expired'])
        during = self.memory()
        self.test.assertTrue(during['requested_pressure'])
        self.test.assertEqual(during['pressure_evictions'], self.evictions + 1)
        self.test.assertIsNone(during['prepared'])
        self.disposed = True

    def verify_recovered(self):
        state = self.memory()
        self.test.assertFalse(state['requested_pressure'])
        self.test.assertIsNone(state['prepared'])
        self.test.assertTrue(self.disposed)
        self.test.assertEqual(state['pressure_evictions'], self.evictions + 1)
        sample = self.sampler()
        self.test.assertTrue(sample['controller']['memory_ledger']['ok'])
        self.test.assertEqual(sample['controller']['balloon']['reclaim_failures'], 0)
        self.session.runtime_measurements['native_mixed_pressure'] = {
            'prepared_evicted': True,
            'pressure_high_delta': (self.high['guest']['service_cgroup_memory_events_high'] -
                                    self.low['guest']['service_cgroup_memory_events_high']),
            'single_eviction': state['pressure_evictions'] - self.evictions,
            'pressure_disabled_and_prepared_slot_removed': True,
        }

    def close(self):
        if self.handle is None or self.disposed:
            return
        with self.channel() as (stream, _):
            self.client['exchange'](stream, 11, {'handle': self.handle, 'budget_ms': 1000}, 13)
            removed = self.client['terminal'](stream, self.handle)
            self.test.assertEqual(removed['cleanup'], 'complete')


class ReferenceProbe:
    def __init__(self, guest, session, test, resources, base, prefix):
        self.guest = guest
        self.session = session
        self.test = test
        self.resources = resources
        self.base = base
        self.prefix = prefix
        self.path = None
        self.pending = None
        self.baseline = None
        self.high = None
        self.observations = {}

    def request(self, method, path, code, body=None):
        status, raw = self.session.request(method, path, body)
        self.test.assertEqual(status, code, raw)
        return json.loads(raw) if raw else None

    def command(self, path, args):
        code, out, err = workload_exec(self.test, self.session, path, args)
        self.test.assertEqual((code, err), (0, b''), out)
        return out

    def new_workload(self, suffix, mem, command, mounts=None):
        settings = {'NetworkMode': 'none', 'Memory': mem, 'MemorySwap': mem}
        if mounts:
            settings['Tmpfs'] = mounts
        return self.resources.enter_context(workload_container(
            self.test, self.session, f'{self.prefix}-{suffix}', {
                'Image': self.base, 'Cmd': command, 'HostConfig': settings,
            }))

    def prepare_bounded_work(self):
        self.pending, _ = self.new_workload('pending', 16 * mib, ['/bin/busybox', 'true'])
        self.verify_bounded_work_disposition()

    def verify_bounded_work_disposition(self):
        # Stock Engine implements configured, inactive containers. Native
        # warm preparation is tested independently by its role's provider.
        model = self.request('GET', self.pending + '/json', 200)
        self.test.assertEqual((model['State']['Status'], model['State']['Pid']), ('created', 0))
        self.test.assertEqual(model['HostConfig']['Memory'], 16 * mib)
        self.observations['reference_configured_pending_work_remained_unstarted'] = True

    def read(self, leaf):
        return self.guest('sudo', '-n', 'cat', str(self.path / leaf), timeout=5)

    def set_high(self, value):
        assert value in ('max', str(8 * mib))
        self.guest('sudo', '-n', 'python3', '-c',
                   ('import os,sys;fd=os.open(sys.argv[1],os.O_WRONLY|os.O_NONBLOCK);'
                    'os.write(fd,sys.argv[2].encode());os.close(fd)'),
                   str(self.path / 'memory.high'), value, timeout=5)
        assert self.read('memory.high') == value

    def events(self):
        return {name: int(value) for name, value in
                (line.split() for line in self.read('memory.events').splitlines())}

    @contextmanager
    def activate(self):
        canary = r'''
set -eu
trap '/bin/busybox dd if=/dev/zero of=/memory/touch bs=4096 count=1 status=none && printf "%s\n" complete >/tmp/pressure-complete' USR1
printf '%s\n' ready >/tmp/pressure-ready
while :; do /bin/busybox sleep 0.1; done
'''
        workload, identifier = self.new_workload('canary', 48 * mib, ['/bin/sh', '-ec', canary],
                                                 {'/memory': f'size={32 * mib}'})
        self.request('POST', workload + '/start', 204)
        exec_command = workload_exec
        until = time.monotonic() + 4
        while exec_command(self.test, self.session, workload,
                           ['/bin/busybox', 'cat', '/tmp/pressure-ready'])[1] != b'ready\n':
            self.test.assertLess(time.monotonic(), until, 'owned pressure process did not arm its signal')
            time.sleep(0.05)
        model = self.request('GET', workload + '/json', 200)
        pid = model['State']['Pid']
        assert model['Id'] == identifier and re.fullmatch('[a-f0-9]{64}', identifier)
        assert type(pid) is int and pid > 1
        (scope,) = self.guest('sudo', '-n', 'cat', f'/proc/{pid}/cgroup', timeout=5).splitlines()
        assert scope.startswith('0::/')
        relative = PurePosixPath(scope[3:])
        assert '..' not in relative.parts
        assert relative.name in (identifier, 'docker-' + identifier + '.scope')
        self.path = PurePosixPath('/sys/fs/cgroup') / relative.relative_to('/')
        assert self.read('memory.max') == str(48 * mib) and self.read('memory.high') == 'max'
        self.command(workload, ['/bin/busybox', 'dd', 'if=/dev/zero', 'of=/memory/proof',
                                'bs=1048576', 'count=24', 'status=none'])
        self.test.assertGreaterEqual(int(self.read('memory.current')), 24 * mib)
        self.baseline = self.events()
        signalled = False
        try:
            self.set_high(str(8 * mib))
            self.request('POST', workload + '/kill?signal=USR1', 204)
            signalled = True
            limit = time.monotonic() + 6
            while True:
                self.high = self.events()
                if self.high['high'] > self.baseline['high']:
                    break
                self.test.assertLess(time.monotonic(), limit, 'owned stock cgroup did not cross memory.high')
                time.sleep(0.05)
            self.test.assertEqual(self.high['oom_kill'], self.baseline['oom_kill'])
            self.test.assertGreaterEqual(int(self.read('memory.current')), 24 * mib)
            yield
        finally:
            self.set_high('max')
            if signalled:
                limit = time.monotonic() + 5
                while True:
                    status, result, _ = exec_command(self.test, self.session, workload,
                                     ['/bin/busybox', 'cat', '/tmp/pressure-complete'])
                    if status == 0 and result == b'complete\n':
                        break
                    self.test.assertLess(time.monotonic(), limit, 'owned pressure process did not finish')
                    time.sleep(0.05)
            self.command(workload, ['/bin/busybox', 'rm', '-f', '/memory/proof', '/memory/touch'])

    def verify_recovered(self):
        until = time.monotonic() + 6
        while int(self.read('memory.current')) >= 16 * mib:
            self.test.assertLess(time.monotonic(), until, 'pressure cgroup retained its canary pages')
            time.sleep(0.1)
        final = self.events()
        self.test.assertEqual(final['oom_kill'], self.baseline['oom_kill'])
        self.observations.update({'pressure_high_events': self.high['high'] - self.baseline['high'],
                                  'oom_delta': final['oom_kill'] - self.baseline['oom_kill'],
                                  'owned_cgroup_reclaimed': True})
        self.session.runtime_measurements['reference_mixed_pressure'] = self.observations
