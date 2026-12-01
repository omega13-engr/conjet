"""Compare health status transitions on the Docker event stream."""

from datetime import datetime
import json
import time
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from support import API, alpine, container, exec_command


class CompatibilityTests(unittest.TestCase):
    def test_health_status_events(self):
        session = self.compatibility
        name = 'health-events-' + uuid4().hex[:12]
        with alpine(self, session) as image:
            spec = {
                'Image': image,
                'Cmd': ['/bin/sleep', '60'],
                'HostConfig': {'NetworkMode': 'none'},
                'Healthcheck': {
                    'Test': ['CMD-SHELL', 'test -e /tmp/health-ready'],
                    'Interval': 100_000_000,
                    'Timeout': 300_000_000,
                    'Retries': 1,
                },
            }
            with container(self, session, name, spec) as (path, identifier):
                self.assertEqual(session.request('POST', path + '/start')[0], 204)

                def wait_for_two(expected, code):
                    end = time.monotonic() + 2
                    while True:
                        status, raw = session.request('GET', path + '/json')
                        self.assertEqual(status, 200, raw)
                        health = json.loads(raw)['State']['Health']
                        if (health['Status'] == expected
                                and [entry['ExitCode'] for entry in health['Log'][-2:]] == [code, code]):
                            return
                        self.assertLess(time.monotonic(), end, health)
                        time.sleep(0.025)

                wait_for_two('unhealthy', 1)
                self.assertEqual(exec_command(self, session, path, ['/bin/touch', '/tmp/health-ready'])[0], 0)
                wait_for_two('healthy', 0)
                self.assertEqual(exec_command(self, session, path, ['/bin/rm', '/tmp/health-ready'])[0], 0)
                wait_for_two('unhealthy', 1)
                status, raw = session.request('GET', API + '/info')
                self.assertEqual(status, 200, raw)
                timestamp = datetime.fromisoformat(json.loads(raw)['SystemTime']).timestamp()
                filters = json.dumps({'type': ['container'], 'container': [identifier]})
                query = urlencode({'since': '1', 'until': f'{timestamp:.6f}', 'filters': filters})
                status, raw = session.request('GET', API + '/events?' + query)
                self.assertEqual(status, 200, raw)
                events = [json.loads(line) for line in raw.splitlines()]
                health = [event for event in events if event['Action'].startswith('health_status: ')]
                self.assertEqual([event['Action'] for event in health],
                                 ['health_status: unhealthy', 'health_status: healthy', 'health_status: unhealthy'])
                self.assertTrue(all(event['Actor']['ID'] == identifier
                                    and event['Actor']['Attributes']['name'] == name for event in health))
                times = [event['timeNano'] for event in health]
                self.assertEqual(times, sorted(set(times)))
        session.record({'health_status_transitions_ordered': True, 'repeated_probes_emit_no_duplicate': True,
                        'event_actor_matches_container': True})
