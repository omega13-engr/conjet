"""Installed database and Core pressure compatibility fixtures."""
import hashlib
import json
import time
import unittest
import uuid

from support import API, container, demultiplex, exec_command, pinned_image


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
                    deadline = time.monotonic() + 30
                    while True:
                        result = exec_command(self, session, db, ['/usr/local/bin/pg_isready', '-h',
                            '127.0.0.1', '-U', db_user, '-d', db_user])
                        if result[0] == 0:
                            break
                        self.assertLess(time.monotonic(), deadline, result)
                        time.sleep(0.2)
                    execute(db, f'CREATE TABLE {table}(id int PRIMARY KEY, payload text NOT NULL);'
                            f'INSERT INTO {table} SELECT n, repeat(md5(n::text),16) '
                            f'FROM generate_series(1,{initial_rows}) n')
                    self.assertEqual(execute(db, select_data), first)
                    initial = sample('warmed')
                    started = time.monotonic()
                    for step in range(1, 19):
                        while (remaining := started + step * 5 - time.monotonic()) > 0:
                            time.sleep(remaining)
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
        'DC-033: Eight-hour idle-stack soak measures host footprint, guest pressure, faults and IO without recurring reclaim oscillation.'
        self.fail('UNIMPLEMENTED DC-033; no runtime compatibility evidence')

    def test_mixed_pressure(self):
        'DC-034: Concurrent database and build under pressure preserve checksums, limits and bounded preparation eviction.'
        self.fail('UNIMPLEMENTED DC-034; no runtime compatibility evidence')
