"""Extract official Compose Bridge templates after resolving a cold mutable tag."""

import hashlib
import json
import tempfile
import unittest
from contextlib import closing
from pathlib import Path
from urllib.parse import quote

from support import API
from test_compose import DOCKER, compose_command

# Exercise registry tag resolution against the same release as the recorded index.
TRANSFORMER = 'docker/compose-bridge-kubernetes:v0.0.7'
INDEX = 'sha256:8520c84287a5c051d6e8eba03fc51c1d7cdc08ac12d5dd2a0fb63078eb6272b4'
ARM64 = 'sha256:223d8210a27b8e942c71645a68724925d2611ac4d756f1f0cadd7a414f4a2b27'
PINNED = 'docker/compose-bridge-kubernetes@' + INDEX


class CompatibilityTests(unittest.TestCase):
    def test_create_transformation(self):
        session = self.compatibility
        with tempfile.TemporaryDirectory(dir=session.connection.root) as scratch:
            root = Path(scratch)
            compose = compose_command(self, session.connection, root, 'conjet-bridge-create', ())
            env = {'HOME': str(root), 'PATH': '/usr/bin:/bin',
                   'DOCKER_CONFIG': str(root / 'docker-config'), 'TMPDIR': str(root)}
            docker = [DOCKER, '--host', f'unix://{session.connection.endpoint}']

            def cli(*args, timeout=15):
                with closing(session.connection.peer()) as peer:
                    peer.connect()
                result = session.run_host([*docker, *args], cwd=root, env=env, timeout=timeout)
                self.assertEqual(result.returncode, 0, (args, result.stdout, result.stderr))
                return result.stdout

            def image_path(reference):
                return API + '/images/' + quote(reference, safe='')

            status, raw = session.request('GET', image_path(TRANSFORMER) + '/json')
            self.assertEqual(status, 404, raw)
            cold = compose('bridge', 'transformations', 'create', '--from', TRANSFORMER, root / 'cold')
            self.assertNotEqual(cold.returncode, 0, cold.stdout + cold.stderr)
            self.assertNotIn('Transformer created', cold.stdout)

            try:
                cli('pull', '--platform', 'linux/arm64', TRANSFORMER, timeout=100)
                prior = json.loads(cli('image', 'inspect', TRANSFORMER))[0]
                self.assertIn(PINNED, [value.removeprefix('docker.io/') for value in prior['RepoDigests']])
                self.assertEqual(prior['Architecture'], 'arm64')
                output = root / 'transformation'
                result = compose('bridge', 'transformations', 'create', '--from', TRANSFORMER, output)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn('Transformer created', result.stdout)
                dockerfile = (output / 'Dockerfile').read_text()
                self.assertIn('LABEL com.docker.compose.bridge=transformation', dockerfile)
                templates = output / 'templates'
                files = sorted(path for path in templates.rglob('*') if path.is_file())
                self.assertGreater(len(files), 1, files)
                rendered = {}
                for path in files:
                    self.assertFalse(path.is_symlink())
                    with path.open('rb') as source:
                        rendered[str(path.relative_to(templates))] = hashlib.file_digest(source, 'sha256').hexdigest()
            finally:
                for reference in (TRANSFORMER, PINNED, 'docker/compose-bridge-kubernetes@' + ARM64):
                    status, raw = session.request('DELETE', image_path(reference))
                    self.assertIn(status, (200, 404), raw)
        session.record({'cold_missing_image_rejected': True, 'tag_resolved_to': INDEX,
                        'arm64_templates': rendered, 'generated_dockerfile': dockerfile})
