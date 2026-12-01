"""Compare Compose Watch file materialization with and without a destination."""

import json
from pathlib import Path
import tempfile
import time
import unittest
import uuid

from support import API, alpine, exec_command
from test_compose import compose_command


class CompatibilityTests(unittest.TestCase):
    def test_missing_destination(self):
        session = self.compatibility
        project = 'conjet-watch-' + uuid.uuid4().hex[:12]
        with tempfile.TemporaryDirectory(dir=session.connection.root) as scratch, alpine(self, session) as image:
            root = Path(scratch)
            fixture = root / 'compose.json'
            targets = {'missing': '/tmp/missing/deeper', 'existing': '/tmp/existing/target'}
            service = {
                'image': image, 'pull_policy': 'never', 'network_mode': 'none',
                'user': '1234:2345', 'command': ['/bin/sleep', '90'],
            }
            services = {}
            for name, target in targets.items():
                (root / name).mkdir()
                services[name] = {**service, 'develop': {'watch': [
                    {'action': 'sync', 'path': './' + name, 'target': target},
                ]}}
            services['existing']['command'] = ['/bin/sh', '-c',
                'mkdir -p /tmp/existing/target; exec /bin/sleep 90']
            fixture.write_text(json.dumps({'services': services}))
            options = ('-f', fixture.name, '--ansi', 'never')
            call = compose_command(self, session.connection, root, project, options)
            foreground = compose_command(self, session.connection, root, project, options, foreground=True)

            def inspect(name):
                path = API + f'/containers/{project}-{name}-1'
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                info = json.loads(raw)
                self.assertTrue(info['State']['Running'])
                return path, (info['Id'], info['State']['StartedAt'])

            try:
                up = call('up', '--detach', '--pull', 'never')
                self.assertEqual(up.returncode, 0, up.stdout + up.stderr)
                containers = {name: inspect(name) for name in targets}
                missing = containers['missing'][0]
                self.assertEqual(exec_command(self, session, missing, [
                    '/bin/busybox', 'test', '!', '-e', targets['missing'],
                ]), (0, b'', b''))
                log = root / 'watch.log'
                with foreground(log, 'watch', '--no-up') as watch:
                    def wait_for(predicate):
                        deadline = time.monotonic() + 10
                        while not predicate():
                            self.assertIsNone(watch.poll(), log.read_text())
                            self.assertLess(time.monotonic(), deadline, log.read_text())
                            time.sleep(0.1)

                    wait_for(lambda: 'Watch enabled' in log.read_text())
                    for expected in (b'first contents\n', b'second contents\n'):
                        for name, target in targets.items():
                            source = root / name / 'message.txt'
                            pending = root / f'{name}.pending'
                            pending.write_bytes(expected)
                            pending.chmod(0o640)
                            pending.replace(source)
                            path = containers[name][0]
                            destination = target + '/message.txt'
                            wait_for(lambda: exec_command(
                                self, session, path, ['/bin/cat', destination],
                            ) == (0, expected, b''))
                            mode = exec_command(self, session, path, [
                                '/bin/busybox', 'stat', '-c', '%a:%u:%g', destination,
                            ])
                            self.assertEqual(mode, (0, b'640:1234:2345\n', b''))
                    self.assertNotIn('Error handling changed files', log.read_text())
                self.assertEqual({name: inspect(name) for name in targets}, containers)
                failure = call('cp', 'missing/message.txt', 'missing:/tmp/uncreated/parent/')
                self.assertNotEqual(failure.returncode, 0, failure.stdout + failure.stderr)
                self.assertEqual(exec_command(self, session, missing, [
                    '/bin/busybox', 'test', '!', '-e', '/tmp/uncreated',
                ]), (0, b'', b''))
            finally:
                down = call('down', '--timeout', '0')
                self.assertEqual(down.returncode, 0, down.stdout + down.stderr)
        session.record({'synced_targets': list(targets), 'updates': 2, 'ownership': '1234:2345',
                        'mode': '640', 'containers_unchanged': True, 'cp_missing_parent_rejected': True})
