"""Commit an isolated running container and run the retained image."""

import json
from pathlib import Path
import tempfile
import unittest
import uuid

from image_archives import image_path
from support import API, alpine, exec_command
from test_compose import DOCKER, compose_command


class CompatibilityTests(unittest.TestCase):
    def test_commit_writable_layer(self):
        session = self.compatibility
        project = 'conjet-commit-' + uuid.uuid4().hex[:12]
        name = project + '-probe-1'
        path = API + '/containers/' + name
        docker_tag = project + ':docker'
        compose_tag = project + ':compose'

        with tempfile.TemporaryDirectory(dir=session.connection.root) as scratch, alpine(self, session) as image:
            root = Path(scratch)
            (root / 'compose.json').write_text(json.dumps({
                'services': {'probe': {
                    'image': image, 'pull_policy': 'never', 'network_mode': 'none',
                    'command': ['/bin/sleep', '100'], 'volumes': ['data:/workload-volume'],
                    'environment': {'PRESERVED': 'original-value'},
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

            def cli(*args, checked=True):
                peer = session.connection.peer()
                try:
                    peer.connect()
                finally:
                    peer.close()
                result = session.run_host([*docker, *args], cwd=root, env=env, timeout=25)
                if checked:
                    self.assertEqual(result.returncode, 0, (args, result.stdout, result.stderr))
                return result.stdout

            def source():
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                item = json.loads(raw)
                self.assertTrue(item['State']['Running'])
                return item['Id'], item['State']['StartedAt'], item['State']['Paused']

            committed = set()

            def check_image(tag, expected_var, expected_result):
                item = json.loads(cli('image', 'inspect', tag))[0]
                for reference in item.get('RepoDigests') or ():
                    if reference.startswith('conjet.local/archive@'):
                        committed.add(reference)
                base = json.loads(cli('image', 'inspect', image))[0]
                original_layers = base['RootFS']['Layers']
                committed_layers = item['RootFS']['Layers']
                self.assertEqual(committed_layers[:-1], original_layers)
                self.assertEqual(len(committed_layers), len(original_layers) + 1)
                self.assertIn('PRESERVED=original-value', item['Config']['Env'])
                self.assertIn(f'{expected_var}={expected_result}', item['Config']['Env'])
                self.assertEqual(item['Config']['Cmd'], ['/bin/sleep', '100'])
                self.assertEqual(cli('run', '--rm', '--pull', 'never', '--network', 'none',
                    tag, '/bin/sh', '-c',
                    'test ! -e /workload-volume/private && test ! -e /etc/alpine-release && '
                    'test "$PRESERVED" = original-value && test "$(stat -c %a /tmp/committed)" = 640 && '
                    'cat /tmp/committed'), b'writable snapshot\n')

            try:
                checked_compose('up', '--detach', '--pull', 'never')
                original = source()
                self.assertFalse(original[2])
                response = exec_command(self, session, path, ['/bin/sh', '-c',
                    "printf 'writable snapshot\\n' >/tmp/committed && chmod 640 /tmp/committed "
                    "&& rm /etc/alpine-release && printf private >/workload-volume/private"])
                self.assertEqual(response, (0, b'', b''))

                result = cli('commit', '--change', 'ENV DOCKER_CHANGE=applied',
                             name, docker_tag)
                self.assertRegex(result, rb'^sha256:[0-9a-f]{64}\n$')
                self.assertEqual(source(), original)
                check_image(docker_tag, 'DOCKER_CHANGE', 'applied')

                cli('pause', name)
                self.assertTrue(source()[2])
                checked_compose('commit', '--pause=false', '--change', 'ENV COMPOSE_CHANGE=applied',
                                'probe', compose_tag)
                self.assertTrue(source()[2])
                cli('unpause', name)
                self.assertEqual(source(), original)
                check_image(compose_tag, 'COMPOSE_CHANGE', 'applied')
                self.assertEqual(exec_command(self, session, path, ['/bin/cat', '/workload-volume/private']),
                                 (0, b'private', b''))
            finally:
                cli('unpause', name, checked=False)
                checked_compose('down', '--volumes', '--timeout', '0')
                cli('image', 'rm', docker_tag, compose_tag, checked=False)
                for reference in committed:
                    status, raw = session.request('DELETE', image_path(reference))
                    self.assertIn(status, (200, 404), raw)

        session.record({'docker_commit': True, 'compose_commit': True, 'base_layers_preserved': True,
                        'added_diff_layer': True, 'retained_environment_and_command': True,
                        'changed_mode': '640', 'removed_base_file': True, 'mounted_bytes_excluded': True,
                        'source_lifecycle_preserved': True, 'prepaused_state_preserved': True})
