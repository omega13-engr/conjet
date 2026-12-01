"""Compare startup grace, retry accounting and probe history."""

from datetime import datetime
import json
import time
import unittest
from uuid import uuid4

from support import API, alpine, container, exec_command


class CompatibilityTests(unittest.TestCase):
    def test_startup_grace_and_probe_history(self):
        session = self.compatibility
        healthcheck = {
            'Test': ['CMD-SHELL', "printf 'health-check'; test -e /tmp/health-ready"],
            'StartPeriod': 650_000_000,
            'StartInterval': 100_000_000,
            'Interval': 250_000_000,
            'Timeout': 300_000_000,
            'Retries': 2,
        }

        with alpine(self, session) as image:
            spec = {'Image': image, 'Cmd': ['/bin/sleep', '60'], 'Healthcheck': healthcheck,
                    'HostConfig': {'NetworkMode': 'none'}}
            with container(self, session, 'health-' + uuid4().hex[:12], spec) as (path, _):
                self.assertEqual(session.request('POST', path + '/start')[0], 204)

                def wait_for(predicate):
                    end = time.monotonic() + 2
                    while True:
                        status, raw = session.request('GET', path + '/json')
                        self.assertEqual(status, 200, raw)
                        data = json.loads(raw)
                        self.assertEqual(data['Config']['Healthcheck'], healthcheck)
                        health = data['State']['Health']
                        if predicate(health):
                            return health
                        self.assertLess(time.monotonic(), end, health)
                        time.sleep(0.025)

                initial = wait_for(lambda state: len(state['Log']) >= 2)
                self.assertEqual((initial['Status'], initial['FailingStreak']), ('starting', 0))
                self.assertTrue(all(entry['ExitCode'] == 1 for entry in initial['Log']))
                first, second = initial['Log'][:2]
                delta = datetime.fromisoformat(second['Start']) - datetime.fromisoformat(first['End'])
                self.assertLess(delta.total_seconds(), healthcheck['Interval'] / 1e9)

                unhealthy = wait_for(lambda state: state['Status'] == 'unhealthy')
                self.assertEqual(unhealthy['FailingStreak'], 2)
                first, second = unhealthy['Log'][-2:]
                delta = datetime.fromisoformat(second['Start']) - datetime.fromisoformat(first['End'])
                self.assertGreaterEqual(delta.total_seconds(), healthcheck['Interval'] / 1e9 - 0.005)
                self.assertEqual(exec_command(self, session, path,
                                              ['/bin/touch', '/tmp/health-ready'])[0], 0)
                healthy = wait_for(lambda state: state['Status'] == 'healthy')
                self.assertEqual(healthy['FailingStreak'], 0)
                self.assertEqual(len(healthy['Log']), 5)
                self.assertEqual(healthy['Log'][-1]['ExitCode'], 0)
                for entry in healthy['Log']:
                    self.assertEqual(entry['Output'], 'health-check')
                    self.assertLessEqual(datetime.fromisoformat(entry['Start']),
                                         datetime.fromisoformat(entry['End']))
        session.record({'startup_failures_ignored': True, 'startup_and_regular_intervals': True,
                        'retry_threshold_and_recovery': True, 'probe_history_verified': True})
