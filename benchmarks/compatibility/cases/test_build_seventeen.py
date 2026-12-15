"""FIX-008: one 17-target Compose Bake batch on the built-in driver."""

import hashlib
import json
import time
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import quote
from uuid import uuid4

from builders import BUILDKIT, BUILDX, DOCKER
from support import API


class CompatibilityTests(unittest.TestCase):
    def test_seventeen_compose_targets(self):
        session = self.compatibility
        baseline = session.resources()
        self.addCleanup(self.cleanup_builder, session, baseline)
        with TemporaryDirectory(dir=session.connection.root) as temporary:
            root = Path(temporary)
            config = root / 'docker'
            plugins = config / 'cli-plugins'
            plugins.mkdir(parents=True)
            (plugins / 'docker-buildx').symlink_to(BUILDX)
            for path, expected in (
                (DOCKER, 'cb59cf76741a247388e6a84f8defa5054c12dcd5e05d84a3ed8638dac2f34077'),
                (BUILDX, '32208f721e053f3cf56741e16c585019f9281e4a1cda9bbbeaee35a32fb0d28f'),
            ):
                with path.open('rb') as source:
                    self.assertEqual(hashlib.file_digest(source, 'sha256').hexdigest(), expected)
            services, expected, outputs = {}, {}, []
            for index in range(17):
                name = f'target{index:02d}'
                context = root / name
                context.mkdir()
                marker = f'{name}:{uuid4().hex}\n'.encode()
                (context / 'marker').write_bytes(marker)
                (context / 'Dockerfile').write_text('FROM scratch\nCOPY marker /marker\n')
                services[name] = {'build': {'context': str(context)}}
                expected[name] = marker
                outputs += ['--set', f'{name}.output=type=local,dest={root / "out" / name}']
            recipe = root / 'compose.yaml'
            recipe.write_text(json.dumps({'services': services}))
            env = {'HOME': str(root), 'DOCKER_CONFIG': str(config), 'PATH': '/usr/bin:/bin',
                   'DOCKER_HOST': 'unix://' + str(session.connection.endpoint)}
            session.connection.connect()
            session.connection.close()
            result = session.run_host(
                [DOCKER, '--host', env['DOCKER_HOST'], 'buildx', 'bake', '--builder', 'default',
                 '--file', recipe, '--progress', 'plain', *outputs, *services],
                env=env, cwd=root, text=True, timeout=40)
            observation = {'batch_exit': result.returncode, 'progress': (result.stdout + result.stderr)[-24000:]}
            self.addCleanup(session.record, observation)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertNotIn('connection draining', (result.stdout + result.stderr).lower())
            for name, marker in expected.items():
                self.assertEqual((root / 'out' / name / 'marker').read_bytes(), marker)
            observation.update({'compose_targets': 17, 'single_bake_batch': True,
                            'builder': 'default', 'independent_outputs_verified': True,
                            'connection_draining': False})

    def cleanup_builder(self, session, baseline):
        # The default worker owns its process until all clients have left.
        # Wait for its normal three-second idle expiry before deleting the
        # cache volume and pinned image created inside this private engine.
        until = time.monotonic() + 8
        while time.monotonic() < until:
            # Only containers change while waiting for the worker to expire.
            # Avoid repeatedly scanning every image and volume during the wait.
            status, body = session.request('GET', API + '/containers/json?all=1')
            self.assertEqual(status, 200, body)
            if sorted(item['Id'] for item in json.loads(body)) == baseline['containers']:
                break
            time.sleep(0.1)
        resources = session.resources()
        self.assertEqual(resources['containers'], baseline['containers'])
        for volume in set(resources['volumes']) - set(baseline['volumes']):
            self.assertTrue(volume.startswith('buildx_buildkit_conjet-cache-'), volume)
            status, raw = session.request('DELETE', API + '/volumes/' + quote(volume, safe=''))
            self.assertEqual(status, 204, raw)
        if resources['images'] != baseline['images']:
            status, raw = session.request('DELETE', API + '/images/' + quote(BUILDKIT, safe=''))
            self.assertEqual(status, 200, raw)
