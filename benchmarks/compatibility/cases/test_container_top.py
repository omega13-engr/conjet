"""Compare Docker and Compose process listings against owned workloads."""

import json
from pathlib import Path
import re
import tempfile
import time
import unittest
import uuid

from support import API, alpine, exec_command
from test_compose import DOCKER, compose_command


class CompatibilityTests(unittest.TestCase):
    def test_process_listing(self):
        session = self.compatibility
        project = 'conjet-top-' + uuid.uuid4().hex[:12]
        with tempfile.TemporaryDirectory(dir=session.connection.root) as scratch, alpine(self, session) as image:
            root = Path(scratch)
            service = {'image': image, 'pull_policy': 'never', 'network_mode': 'none'}
            (root / 'compose.json').write_text(json.dumps({'services': {
                'probe': {**service, 'command': ['/bin/sh', '-c',
                    'sleep 71 & printf "%s\\n" "$$!" >/tmp/first.pid; sleep 83 & wait']},
                'sibling': {**service, 'command': ['/bin/sleep', '89']},
            }}))
            compose = compose_command(self, session.connection, root, project, ('-f', 'compose.json'))
            env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(root / 'docker-config'),
                   'TMPDIR': str(root)}
            probe = project + '-probe-1'
            sibling = project + '-sibling-1'

            def cli_top(name):
                connection = session.connection.peer()
                try:
                    connection.connect()
                    result = session.run_host([DOCKER, '--host', f'unix://{connection.endpoint}',
                                               'top', name, '-eo', 'pid,ppid,comm,args'],
                                              cwd=root, env=env, timeout=8, text=True)
                finally:
                    connection.close()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                headers, *lines = result.stdout.splitlines()
                self.assertEqual(headers.split(), ['PID', 'PPID', 'COMMAND', 'COMMAND'])
                markers = []
                for line in lines:
                    pid, parent, command, arguments = line.split(maxsplit=3)
                    self.assertRegex(pid, r'^[1-9][0-9]*$')
                    self.assertRegex(parent, r'^[0-9]+$')
                    if command == 'sleep':
                        match = re.fullmatch(r'(?:/bin/)?sleep (71|83|89)', arguments)
                        if match:
                            markers.append(match[1])
                return sorted(markers)

            def wait_for(actual, expected):
                deadline = time.monotonic() + 8
                while (found := actual()) != expected:
                    self.assertLess(time.monotonic(), deadline, (found, expected))
                    time.sleep(0.1)

            try:
                up = compose('up', '--detach', '--pull', 'never')
                self.assertEqual(up.returncode, 0, up.stdout + up.stderr)
                wait_for(lambda: cli_top(probe), ['71', '83'])
                self.assertEqual(cli_top(sibling), ['89'])

                first = compose('top', 'probe')
                self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
                for duration in ('71', '83'):
                    self.assertRegex(first.stdout, rf'(?m)\bsleep +{duration}\s*$')
                self.assertNotRegex(first.stdout, r'(?m)\bsleep +89\s*$')

                status, stdout, stderr = exec_command(self, session, API + '/containers/' + probe, [
                    '/bin/sh', '-c', 'kill -TERM "$(cat /tmp/first.pid)"',
                ])
                self.assertEqual((status, stdout, stderr), (0, b'', b''))
                wait_for(lambda: cli_top(probe), ['83'])
                final = compose('top', 'probe')
                self.assertEqual(final.returncode, 0, final.stdout + final.stderr)
                self.assertRegex(final.stdout, r'(?m)\bsleep +83\s*$')
                self.assertNotRegex(final.stdout, r'(?m)\bsleep +(71|89)\s*$')
                self.assertEqual(cli_top(sibling), ['89'])
            finally:
                down = compose('down', '--timeout', '0')
                self.assertEqual(down.returncode, 0, down.stdout + down.stderr)
        session.record({'columns': ['PID', 'PPID', 'COMMAND', 'COMMAND'],
                        'probe_before': ['71', '83'], 'probe_after': ['83'],
                        'sibling': ['89'], 'compose_top': True})
