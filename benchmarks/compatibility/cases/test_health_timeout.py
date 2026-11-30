"""Compare health-check timeout diagnostics, termination and recovery."""

import json
import time
import unittest
from uuid import uuid4

from support import API, alpine, container, exec_command


class CompatibilityTests(unittest.TestCase):
    def test_timeout_retains_probe_output_and_terminates_process(self):
        session = self.compatibility
        command = ('test -e /tmp/health-ready && exit 0; '
                   'echo "$$" >/tmp/health-probe-pid; printf "probe-started\\n"; exec /bin/sleep 10')
        with alpine(self, session) as image:
            spec = {
                'Image': image,
                'Cmd': ['/bin/sleep', '60'],
                'HostConfig': {'NetworkMode': 'none'},
                'Healthcheck': {
                    'Test': ['CMD-SHELL', command],
                    'Interval': 350_000_000,
                    'Timeout': 200_000_000,
                    'Retries': 1,
                },
            }
            with container(self, session, 'health-timeout-' + uuid4().hex[:12], spec) as (path, identifier):
                self.assertEqual(session.request('POST', path + '/start')[0], 204)

                def wait_for(expected):
                    end = time.monotonic() + 2
                    while True:
                        status, raw = session.request('GET', path + '/json')
                        self.assertEqual(status, 200, raw)
                        container_state = json.loads(raw)
                        self.assertEqual(container_state['Id'], identifier)
                        state = container_state['State']
                        self.assertTrue(state['Running'])
                        if state['Health']['Status'] == expected:
                            return state
                        self.assertLess(time.monotonic(), end, state['Health'])
                        time.sleep(0.025)

                unhealthy = wait_for('unhealthy')
                self.assertEqual(unhealthy['Health']['FailingStreak'], 1)
                failure = unhealthy['Health']['Log'][-1]
                self.assertEqual(failure['ExitCode'], -1)
                self.assertEqual(failure['Output'], 'Health check exceeded timeout (200ms): probe-started\n')
                code, out, err = exec_command(self, session, path, [
                    '/bin/sh', '-ec',
                    'read -r probe </tmp/health-probe-pid; '
                    'test "$probe" -gt 1; test ! -e "/proc/$probe"; '
                    'touch /tmp/health-ready; printf "probe-removed"',
                ])
                self.assertEqual(code, 0, out + err)
                self.assertEqual(out, b'probe-removed')
                healthy = wait_for('healthy')
                self.assertEqual(healthy['StartedAt'], unhealthy['StartedAt'])
                self.assertEqual(healthy['Health']['FailingStreak'], 0)
                self.assertEqual(healthy['Health']['Log'][-1]['ExitCode'], 0)
        session.record({'timeout_diagnostic_retained_probe_output': True,
                        'timed_out_probe_reaped': True, 'same_container_recovered': True})
