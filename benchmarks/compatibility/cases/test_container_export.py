"""Read Docker and Compose filesystem exports and cancel one live stream."""

import io
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import tarfile
import tempfile
import time
import unittest
import uuid

try:
    from compatibility.run import remaining_case_timeout
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from run import remaining_case_timeout

from support import API, alpine, exec_command
from test_compose import DOCKER, compose_command
from test_exec_cli import kill_group


class CompatibilityTests(unittest.TestCase):
    def test_streamed_filesystem(self):
        session = self.compatibility
        project = 'conjet-export-' + uuid.uuid4().hex[:12]
        name = project + '-probe-1'
        path = API + '/containers/' + name
        with tempfile.TemporaryDirectory(dir=session.connection.root) as scratch, alpine(self, session) as image:
            root = Path(scratch)
            (root / 'compose.json').write_text(json.dumps({
                'services': {'probe': {
                    'image': image, 'pull_policy': 'never', 'network_mode': 'none',
                    'command': ['/bin/sleep', '90'], 'volumes': ['data:/workload-volume'],
                }},
                'volumes': {'data': {}},
            }))
            compose = compose_command(self, session.connection, root, project, ('-f', 'compose.json'))
            env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(root / 'docker-config'),
                   'TMPDIR': str(root)}
            docker = [DOCKER, '--host', f'unix://{session.connection.endpoint}']

            def checked_compose(*args):
                result = compose(*args)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

            def inspect():
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                item = json.loads(raw)
                self.assertTrue(item['State']['Running'])
                return item['Id'], item['State']['StartedAt']

            def validate(payload):
                with tarfile.open(fileobj=io.BytesIO(payload), mode='r:') as archive:
                    members = {item.name.removeprefix('./'): item for item in archive}
                    changed = members['tmp/export-proof/payload']
                    self.assertTrue(changed.isreg())
                    self.assertEqual(changed.mode, 0o640)
                    with archive.extractfile(changed) as stream:
                        self.assertEqual(stream.read(128), b'filesystem contents\n')
                    link = members['tmp/export-proof/shortcut']
                    self.assertTrue(link.issym())
                    self.assertEqual(link.linkname, 'payload')
                    self.assertNotIn('workload-volume/private', members)

            try:
                checked_compose('up', '--detach', '--pull', 'never')
                initial = inspect()
                response = exec_command(self, session, path, ['/bin/sh', '-c',
                    "mkdir /tmp/export-proof && printf 'filesystem contents\\n' >/tmp/export-proof/payload "
                    "&& chmod 640 /tmp/export-proof/payload && ln -s payload /tmp/export-proof/shortcut "
                    "&& printf private >/workload-volume/private"])
                self.assertEqual(response, (0, b'', b''))

                result = session.run_host([*docker, 'export', name], cwd=root, env=env, timeout=20)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertGreater(len(result.stdout), 128 * 1024)
                validate(result.stdout)

                output = root / 'compose-export.tar'
                checked_compose('export', '--output', output, 'probe')
                validate(output.read_bytes())

                with subprocess.Popen([*docker, 'export', name], cwd=root, env=env,
                                      stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                      stdin=subprocess.DEVNULL, start_new_session=True) as process:
                    try:
                        remaining = len(result.stdout) // 2
                        deadline = time.monotonic() + remaining_case_timeout(15)
                        while remaining:
                            left = deadline - time.monotonic()
                            self.assertGreater(left, 0)
                            self.assertTrue(select.select([process.stdout], [], [], left)[0])
                            chunk = os.read(process.stdout.fileno(), min(remaining, 65536))
                            self.assertTrue(chunk, 'export ended before the cancellation point')
                            remaining -= len(chunk)
                        self.assertIsNone(process.poll())
                        self.assertEqual(kill_group(process), -signal.SIGKILL)
                    finally:
                        kill_group(process)
                self.assertEqual(inspect(), initial)
                self.assertEqual(exec_command(self, session, path, [
                    '/bin/cat', '/tmp/export-proof/payload',
                ]), (0, b'filesystem contents\n', b''))
            finally:
                checked_compose('down', '--volumes', '--timeout', '0')
        session.record({'docker_tar': True, 'compose_tar': True, 'payload': 'filesystem contents',
                        'mode': '640', 'symlink': 'payload', 'excluded_volume_files': True,
                        'midstream_cancellation': True, 'service_survived': True})
