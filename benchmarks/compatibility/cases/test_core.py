"""Installed database and Core pressure compatibility fixtures."""
from contextlib import ExitStack
import hashlib
import json
from pathlib import Path
import re
from tempfile import TemporaryDirectory
import time
import unittest
import uuid

from builders import WAIT_FOR_RELEASE, buildkit, release_build
from support import API, alpine, container, demultiplex, exec_command, pinned_image
from test_build import scratch_shell


def wait_for_idle_sample(session, target):
    # Keep absolute sample times so telemetry overhead cannot accumulate.
    while (remaining := target - time.monotonic()) > 0:
        if session.remaining_timeout(remaining) < remaining:
            raise TimeoutError('idle observation exceeds remaining case budget')
        time.sleep(remaining)


class CompatibilityTests(unittest.TestCase):
    def test_idle_burst(self):
        'DC-032: Keep an initialized PostgreSQL service healthy across idle reclamation and real query bursts.'
        session = self.compatibility
        prefix = 'conjet-idle-database-' + uuid.uuid4().hex[:12]
        network, volume = prefix + '-net', prefix + '-data'
        api_network, api_volume = API + '/networks/' + network, API + '/volumes/' + volume
        reference = 'sha256:f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d'
        db_user, db_password = 'fixture', 'disposable-db-idle-only'
        initial_rows = 8192
        burst_rows = 4096
        table = 'compatibility_canary'

        def checked(method, path, expected, body=None):
            status, raw = session.request(method, path, body)
            self.assertEqual(status, expected, raw)
            return raw

        def execute(db, statement, expected=None):
            args = ['/usr/local/bin/psql', '-U', db_user, '-d', db_user, '-At',
                    '-v', 'ON_ERROR_STOP=1', '-c', statement]
            code, out, err = exec_command(self, session, db, args)
            self.assertEqual(code, 0, out + err)
            if expected is not None:
                self.assertEqual(out, expected)
            return out

        def fingerprint(rows):
            aggregate = ''.join(hashlib.md5(str(index).encode()).hexdigest() * 16
                                for index in range(1, rows + 1))
            return (hashlib.md5(aggregate.encode()).hexdigest() + '\n').encode()

        sample = session.runtime_sampler()
        select_data = f'SELECT md5(string_agg(payload, \'\' ORDER BY id)) FROM {table}'
        first = fingerprint(initial_rows)
        last = fingerprint(initial_rows + burst_rows)
        with pinned_image(self, session, 'postgres', reference) as image:
            try:
                checked('POST', API + '/networks/create', 201,
                        {'Name': network, 'Driver': 'bridge', 'Internal': True})
                checked('POST', API + '/volumes/create', 201, {'Name': volume})
                database = {
                    'Image': image,
                    'Env': [f'POSTGRES_USER={db_user}', f'POSTGRES_DB={db_user}',
                            f'POSTGRES_PASSWORD={db_password}'],
                    'HostConfig': {'NetworkMode': network, 'CgroupParent': 'conjet-services.slice',
                                   'Mounts': [{'Type': 'volume', 'Source': volume,
                                               'Target': '/var/lib/postgresql/data'}]},
                    'NetworkingConfig': {'EndpointsConfig': {network: {'Aliases': ['fixture-db']}}},
                }
                with container(self, session, prefix, database) as (db, identifier):
                    checked('POST', db + '/start', 204)
                    deadline = time.monotonic() + session.remaining_timeout(30)
                    while True:
                        result = exec_command(self, session, db, ['/usr/local/bin/pg_isready', '-h',
                            '127.0.0.1', '-U', db_user, '-d', db_user])
                        if result[0] == 0:
                            break
                        self.assertLess(time.monotonic(), deadline, result)
                        time.sleep(session.remaining_timeout(0.2))
                    execute(db, f'CREATE TABLE {table}(id int PRIMARY KEY, payload text NOT NULL);'
                            f'INSERT INTO {table} SELECT n, repeat(md5(n::text),16) '
                            f'FROM generate_series(1,{initial_rows}) n')
                    self.assertEqual(execute(db, select_data), first)
                    initial = sample('warmed')
                    started = time.monotonic()
                    for step in range(1, 19):
                        wait_for_idle_sample(session, started + step * 5)
                        idle = sample(f'idle-{step:02d}')
                    # Conjet's controller must reclaim actual backing with the
                    # database cgroup still populated. Record the reference's
                    # independent Linux counters over the identical idle phase.
                    if 'controller' in idle:
                        before, after = initial['controller'], idle['controller']
                        self.assertGreater(after['core_memory']['service_shrinks'],
                                           before['core_memory']['service_shrinks'])
                        self.assertLess(after['target_mib'], before['target_mib'])
                        self.assertGreater(after['memory_ledger']['balloon_owned_bytes'], 0)
                        self.assertIs(idle['guest']['service_cgroup_populated'], True)
                    else:
                        self.assertEqual(idle['linux']['oom_kills'], initial['linux']['oom_kills'])
                        self.assertGreater(idle['linux']['MemAvailable'], 64 * 1024 * 1024)
                    finish = initial_rows + burst_rows
                    sql = (
                        f'INSERT INTO {table} SELECT n, repeat(md5(n::text),16) '
                        f'FROM generate_series({initial_rows + 1},{finish}) n;'
                        f'{select_data}; SELECT pg_sleep(2);'
                    )
                    burst = {
                        'Image': image, 'Entrypoint': ['/usr/local/bin/psql'],
                        'Cmd': ['-h', 'fixture-db', '-U', db_user, '-d', db_user,
                                '-v', 'ON_ERROR_STOP=1', '-qAt', '-c', sql],
                        'Env': [f'PGPASSWORD={db_password}'],
                        'HostConfig': {'NetworkMode': network, 'Tmpfs': {
                            '/var/lib/postgresql/data': 'size=1048576'}},
                    }
                    with container(self, session, prefix + '-burst', burst) as (path, _):
                        checked('POST', path + '/start', 204)
                        growth = sample('burst')
                        if 'controller' in growth:
                            self.assertGreater(growth['controller']['target_mib'],
                                               idle['controller']['target_mib'])
                            self.assertGreater(growth['controller']['core_memory']['workload_expansions'],
                                               idle['controller']['core_memory']['workload_expansions'])
                        waiting = type(session)(session.connection.peer(timeout=12))
                        code, raw = waiting.request('POST', path + '/wait?condition=not-running')
                        self.assertEqual(code, 200, raw)
                        self.assertEqual(json.loads(raw)['StatusCode'], 0, raw)
                        raw = checked('GET', path + '/logs?stdout=true&stderr=true', 200)
                        self.assertEqual(demultiplex(self, raw), (last + b'\n', b''))
                    model = json.loads(checked('GET', db + '/json', 200))
                    self.assertEqual(model['Id'], identifier)
                    self.assertEqual(model['HostConfig']['CgroupParent'], 'conjet-services.slice')
                    self.assertTrue(model['State']['Running'])
                    self.assertEqual(execute(db, select_data), last)
            finally:
                for target in (api_volume, api_network):
                    status, raw = session.request('DELETE', target)
                    self.assertIn(status, (204, 404), raw)
        session.record({'warm_data_sha256': hashlib.sha256(first).hexdigest(),
                        'final_data_sha256': hashlib.sha256(last).hexdigest(),
                        'same_database_remained_healthy': True, 'idle_seconds': 90,
                        'burst_rows_committed_and_verified': burst_rows})

    def test_reclaim_stability(self):
        'DC-033: 150 seconds of idle PostgreSQL and Redis with guest faults, pressure, I/O and host memory checks.'
        session = self.compatibility
        prefix = 'conjet-idle-stack-' + uuid.uuid4().hex[:12]
        duration = 150
        interval = 15
        postgres_pin = 'sha256:f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d'
        redis_pin = 'sha256:52d1ea8a654b10f06af3ecda4e9dbcd035c7868b5c49ee7975de917f81de13db'
        volumes = {name: prefix + '-' + name for name in ('postgres', 'redis')}
        network = prefix + '-net'

        def checked(method, path, expected, body=None):
            status, raw = session.request(method, path, body)
            self.assertEqual(status, expected, raw)
            return raw

        def command(path, args):
            code, output, stderr = exec_command(self, session, path, args)
            self.assertEqual(code, 0, output + stderr)
            return output

        # Read the Linux counters inside the long-lived guest. Docker exec would
        # introduce admissions during the interval and perturb Core's idle policy.
        collector = r'''
set -eu
index=0
count=$1
interval=$2
while [ "$index" -le "$count" ]; do
    /bin/busybox awk '{print "uptime", $1}' /proc/uptime
    /bin/busybox awk '$1 ~ /^(pgmajfault|pgpgin|pgpgout|oom_kill)$/ {print $1, $2}' /proc/vmstat
    /bin/busybox awk '{print "psi_" $1, $2, $5}' /proc/pressure/memory
    [ "$index" -lt "$count" ] || break
    index=$((index+1))
    /bin/sleep "$interval"
done
'''
        with (pinned_image(self, session, 'postgres', postgres_pin) as postgres,
              pinned_image(self, session, 'redis', redis_pin) as redis,
              alpine(self, session) as probe):
            images = {'postgres': postgres, 'redis': redis, 'probe': probe}
            paths, ids = {}, {}
            try:
                checked('POST', API + '/networks/create', 201,
                        {'Name': network, 'Driver': 'bridge', 'Internal': True})
                for volume in volumes.values():
                    checked('POST', API + '/volumes/create', 201, {'Name': volume})
                setup = {
                    'postgres': {'Env': ['POSTGRES_USER=fixture', 'POSTGRES_DB=fixture',
                                         'POSTGRES_PASSWORD=disposable-idle-stack-only']},
                    'redis': {'Cmd': ['redis-server', '--appendonly', 'yes', '--appendfsync', 'always']},
                    'probe': {'Cmd': ['/bin/sh', '-ec', collector, 'fixture',
                                      str(duration // interval), str(interval)]},
                }
                points = {'postgres': '/var/lib/postgresql/data', 'redis': '/data'}
                with ExitStack() as workloads:
                    for name in ('postgres', 'redis', 'probe'):
                        options = {'NetworkMode': 'none', 'CgroupParent': 'conjet-services.slice'}
                        if name in points:
                            options['NetworkMode'] = network
                            options['Mounts'] = [{'Type': 'volume', 'Source': volumes[name],
                                                  'Target': points[name]}]
                        paths[name], ids[name] = workloads.enter_context(container(self, session, prefix + '-' + name,
                            {'Image': images[name], 'HostConfig': options, **setup[name]}))
                    for name in ('postgres', 'redis'):
                        checked('POST', paths[name] + '/start', 204)
                    ready = ['/usr/local/bin/pg_isready', '-h', '127.0.0.1', '-U', 'fixture', '-d', 'fixture']
                    deadline = time.monotonic() + session.remaining_timeout(30)
                    while exec_command(self, session, paths['postgres'], ready)[0] != 0:
                        self.assertLess(time.monotonic(), deadline)
                        time.sleep(session.remaining_timeout(0.2))
                    sql = ['/usr/local/bin/psql', '-U', 'fixture', '-d', 'fixture', '-qAt', '-v', 'ON_ERROR_STOP=1', '-c']
                    command(paths['postgres'], [*sql, "CREATE TABLE soak(value text); INSERT INTO soak VALUES ('stable');"])
                    redis_cli = ['/usr/local/bin/redis-cli']
                    self.assertEqual(command(paths['redis'], [*redis_cli, 'SET', 'fixture', 'steady']), b'OK\n')

                    checked('POST', paths['probe'] + '/start', 204)
                    start = time.monotonic()
                    sample = session.runtime_sampler()
                    epochs = []
                    for step in range(duration // interval + 1):
                        wait_for_idle_sample(session, start + step * interval)
                        epochs.append(sample(f'idle-{step:02d}'))
                    self.assertGreaterEqual(time.monotonic() - start, duration)
                    peer = type(session)(session.connection.peer(timeout=40))
                    status, raw = peer.request('POST', paths['probe'] + '/wait?condition=not-running')
                    self.assertEqual(status, 200, raw)
                    self.assertEqual(json.loads(raw)['StatusCode'], 0, raw)
                    raw = checked('GET', paths['probe'] + '/logs?stdout=true&stderr=true', 200)
                    out, err = demultiplex(self, raw)
                    self.assertEqual(err, b'')
                    guest = {key: [] for key in ('uptime', 'pgmajfault', 'pgpgin', 'pgpgout',
                                                  'oom_kill', 'psi_some', 'psi_full')}
                    for line in out.decode().splitlines():
                        key, value = line.split(' ', 1)
                        if key.startswith('psi_'):
                            rate, total = value.split()
                            parsed = (float(rate.removeprefix('avg10=')), int(total.removeprefix('total=')))
                        elif key == 'uptime':
                            parsed = float(value)
                        else:
                            parsed = int(value)
                        guest[key].append(parsed)
                    for key, values in guest.items():
                        self.assertEqual(len(values), duration // interval + 1, key)
                        counters = [value[1] if isinstance(value, tuple) else value for value in values]
                        self.assertEqual(counters, sorted(counters), key)
                    self.assertGreaterEqual(guest['uptime'][-1] - guest['uptime'][0], duration)
                    self.assertEqual(len(set(guest['oom_kill'])), 1)
                    session.runtime_measurements['guest_interval_counters'] = guest

                    # Keep the absolute target and memory counters for every sample.
                    # Repeated direction changes after three settle windows are
                    # the indicator of reclaim oscillation.
                    if 'controller' in epochs[0]:
                        controllers = [epoch['controller'] for epoch in epochs]
                        footprints = [item['host_memory']['physical_footprint_bytes'] for item in controllers]
                        targets = [item['target_mib'] for item in controllers[3:]]
                        movements = [(end > begin) - (end < begin) for begin, end in zip(targets, targets[1:])]
                        movements = [movement for movement in movements if movement]
                        reversals = sum(a != b for a, b in zip(movements, movements[1:]))
                        self.assertLessEqual(reversals, 1, targets)
                        self.assertTrue(all(epoch['guest']['service_cgroup_populated'] for epoch in epochs[3:]))
                        self.assertGreater(controllers[-1]['core_memory']['service_probes'],
                                           controllers[0]['core_memory']['service_probes'])
                        for state in controllers:
                            self.assertEqual(state['balloon']['reclaim_failures'], 0)
                    else:
                        footprints = [epoch['host_resident_bytes'] for epoch in epochs]
                    self.assertTrue(all(type(value) is int and value > 0 for value in footprints))
                    for name in ('postgres', 'redis'):
                        checked_model = json.loads(checked('GET', paths[name] + '/json', 200))
                        self.assertEqual((checked_model['Id'], checked_model['State']['Running']),
                                         (ids[name], True))
                    rows = command(paths['postgres'], [*sql, 'SELECT value FROM soak'])
                    cache = command(paths['redis'], [*redis_cli, 'GET', 'fixture'])
                    self.assertEqual((rows, cache), (b'stable\n', b'steady\n'))
            finally:
                for volume in volumes.values():
                    code, raw = session.request('DELETE', API + '/volumes/' + volume)
                    self.assertIn(code, (204, 404), raw)
                code, raw = session.request('DELETE', API + '/networks/' + network)
                self.assertIn(code, (204, 404), raw)
        session.record({'full_guest_idle_seconds': duration, 'pressure_fault_and_io_measured': True,
                        'host_memory_measured': True, 'database_redis_sha256': hashlib.sha256(rows + cache).hexdigest()})

    def test_mixed_pressure(self):
        'DC-034: Overlap PostgreSQL transactions and a BuildKit RUN with real pressure, then confirm reclaim and preparation eviction.'
        session = self.compatibility
        # The raw native prepare uses one guest admission sequence. Reset the
        # disposable engine after all fixture resources have been returned.
        self.addCleanup(session.restart_engine)
        prefix = 'conjet-mixed-pressure-' + uuid.uuid4().hex[:12]
        pin = 'sha256:f2f98726820d0342055351c6e9d36e705f5bfffb3dd53ff556325114b08afb6d'
        limit = 128 * 1024 * 1024
        final_rows = 3072
        build_marker = b'owned-build-during-database-pressure\n'
        expected_sql = hashlib.md5(''.join(
            hashlib.md5(str(number).encode()).hexdigest() * 8
            for number in range(1, final_rows + 1)).encode()).hexdigest().encode() + b'\n'

        def api(method, path, expected, body=None):
            code, raw = session.request(method, path, body)
            self.assertIn(code, (expected,) if type(expected) is int else expected, raw)
            return json.loads(raw) if raw else None

        def execute(path, program):
            code, output, errors = exec_command(self, session, path, program)
            self.assertEqual(code, 0, output + errors)
            self.assertEqual(errors, b'')
            return output

        def sql(path, text):
            return execute(path, ['/usr/local/bin/psql', '-U', 'fixture', '-d', 'fixture',
                                  '-v', 'ON_ERROR_STOP=1', '-qAt', '-c', text])

        control_path = '/sys/fs/cgroup'
        def limits(path):
            actual = execute(path, ['/bin/cat', control_path + '/memory.max',
                                    control_path + '/memory.swap.max'])
            self.assertEqual(actual, f'{limit}\n0\n'.encode())
            config = api('GET', path + '/json', 200)['HostConfig']
            self.assertEqual((config['Memory'], config['MemorySwap']), (limit, limit))

        with (TemporaryDirectory(dir=session.connection.root, prefix='mixed-pressure-') as directory,
              alpine(self, session) as base,
              pinned_image(self, session, 'postgres', pin) as postgres):
            root = Path(directory)
            context = root / 'context'
            context.mkdir()
            scratch_shell(self, session, base, context)
            instructions = (
                'FROM scratch AS busybox\n'
                'COPY busybox /bin/busybox\nCOPY loader /lib/ld-musl-aarch64.so.1\n'
                'SHELL ["/bin/busybox", "sh", "-c"]\n'
                'RUN --mount=type=cache,id=fixture-gate,target=/gate '
                'printf "owned-build-overlap-begins\\n" >&2; ' + WAIT_FOR_RELEASE +
                'printf "owned-build-during-database-pressure\\n" > /build-proof\n'
                'FROM scratch\nCOPY --from=busybox /build-proof /proof\n'
            )
            (context / 'Dockerfile').write_text(instructions)
            volume = prefix + '-data'
            volume_path = API + '/volumes/' + volume
            api('POST', API + '/volumes/create', 201, {'Name': volume})
            inspect_sql = "SELECT md5(string_agg(data, '' ORDER BY id)) FROM mixed_fixture"
            try:
                config = {'Image': postgres,
                          'Env': ['POSTGRES_USER=fixture', 'POSTGRES_DB=fixture',
                                  'POSTGRES_PASSWORD=local-mixed-fixture'],
                          'HostConfig': {'NetworkMode': 'none', 'Memory': limit, 'MemorySwap': limit,
                              'CgroupParent': 'conjet-services.slice',
                              'Mounts': [{'Type': 'volume', 'Source': volume,
                                          'Target': '/var/lib/postgresql/data'}]}}
                with container(self, session, prefix, config) as (db, identifier):
                    api('POST', db + '/start', 204)
                    # Let initdb run while the independent builder starts.
                    with buildkit(self, session, root, 'mixed-pressure') as worker:
                        deadline = time.monotonic() + session.remaining_timeout(30)
                        while True:
                            status, process, error = exec_command(
                                self, session, db, ['/bin/cat', '/proc/1/comm'])
                            self.assertEqual((status, error), (0, b''))
                            if process == b'postgres\n':
                                status, ready, error = exec_command(self, session, db, [
                                    '/usr/local/bin/psql', '-h', '/var/run/postgresql',
                                    '-U', 'fixture', '-d', 'fixture', '-X', '-qAt', '-c', 'SELECT 1'])
                                if (status, ready, error) == (0, b'1\n', b''):
                                    break
                            if time.monotonic() >= deadline:
                                model = api('GET', db + '/json', 200)['State']
                                self.fail(f'PostgreSQL PID 1 did not accept SQL over its Unix socket: {model!r}')
                            time.sleep(session.remaining_timeout(0.2))
                        limits(db)
                        self.assertEqual(sql(db, 'CREATE TABLE mixed_fixture(id int PRIMARY KEY, data text NOT NULL);'
                                             "INSERT INTO mixed_fixture SELECT n, repeat(md5(n::text), 8) "
                                             "FROM generate_series(1, 1024) n"), b'')
                        log = root / 'mixed-build.log'
                        result = root / 'output'
                        with session.mixed_pressure_probe(self, base, prefix) as pressure:
                            with worker.start(log, '--no-cache', '--output', f'type=local,dest={result}',
                                              str(context)) as building:
                                # Plain progress also echoes the Dockerfile instruction.
                                # Require the timestamped output of the running process.
                                marker = re.compile(rb'(?m)^#\d+ \d+(?:\.\d+)? owned-build-overlap-begins$')
                                end = time.monotonic() + session.remaining_timeout(45)
                                while not marker.search(output := log.read_bytes()):
                                    self.assertIsNone(building.poll(), output[-4096:])
                                    self.assertLess(time.monotonic(), end, output[-4096:])
                                    time.sleep(session.remaining_timeout(0.10))
                                pressure.prepare_bounded_work()
                                with pressure.activate():
                                    self.assertIsNone(building.poll())
                                    self.assertEqual(sql(db, 'BEGIN; INSERT INTO mixed_fixture '
                                        "SELECT n, repeat(md5(n::text), 8) FROM generate_series(1025, 3072) n; COMMIT;"), b'')
                                    self.assertEqual(sql(db, inspect_sql), expected_sql)
                                    limits(db)
                                    pressure.verify_bounded_work_disposition()
                                    self.assertIsNone(building.poll(), 'database and pressure did not overlap active BuildKit RUN')
                                release_build(worker, context)
                                self.assertEqual(building.wait(timeout=session.remaining_timeout(35)), 0, log.read_bytes()[-4096:])
                            pressure.verify_recovered()
                        self.assertEqual((result / 'proof').read_bytes(), build_marker)
                        self.assertEqual(sql(db, inspect_sql), expected_sql)
                        limits(db)
                        model = api('GET', db + '/json', 200)
                        self.assertEqual(model['Id'], identifier)
                        self.assertTrue(model['State']['Running'])
            finally:
                api('DELETE', volume_path, (204, 404))
        session.record({'database_checksum_sha256': hashlib.sha256(expected_sql).hexdigest(),
                        'build_output_sha256': hashlib.sha256(build_marker).hexdigest(),
                        'database_limit_bytes': limit, 'database_swap_bytes': 0,
                        'pressure_overlapped_build_and_committed_write': True,
                        'database_and_build_recovered_after_pressure': True})
