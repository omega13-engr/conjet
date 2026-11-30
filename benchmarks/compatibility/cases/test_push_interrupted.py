"""Interrupt a blob upload and verify a clean retry through the official CLI."""

from contextlib import closing
import hashlib
from pathlib import Path
import tempfile
import unittest
from urllib.parse import quote

from registry_push_fixture import digest
from support import API, alpine
from test_exec_cli import CLIENTS


class CompatibilityTests(unittest.TestCase):
    def test_retry_interrupted_blob(self):
        session = self.compatibility
        docker, expected = CLIENTS['docker']
        with Path(docker).open('rb') as stream:
            self.assertEqual(hashlib.file_digest(stream, 'sha256').hexdigest(), expected)
        with (alpine(self, session) as image, session.push_registry_fixture() as registry,
              tempfile.TemporaryDirectory(dir=session.connection.root) as scratch):
            root = Path(scratch)
            config = root / 'docker'
            config.mkdir(mode=0o700)
            env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(config),
                   'TMPDIR': str(root)}
            command = [docker, '--host', f'unix://{session.connection.endpoint}']
            tag = f'{registry.authority}/{registry.repository}:interrupted'

            def call(*args):
                with closing(session.connection.peer()) as peer:
                    peer.connect()
                return session.run_host([*command, *args], env=env, cwd=root, timeout=45)

            try:
                tagged = call('tag', image, tag)
                self.assertEqual(tagged.returncode, 0, tagged.stderr)
                registry.drop_upload = True
                first = call('push', tag)
                self.assertNotEqual(first.returncode, 0, first.stdout + first.stderr)
                self.assertEqual(registry.dropped, 1)
                self.assertNotIn('interrupted', registry.manifests)
                # Discard incomplete uploads in the disposable registry. An
                # interrupted client's own upload cleanup is observed separately.
                session.runtime_measurements['abandoned_uploads'] = len(registry.uploads)
                registry.uploads.clear()
                registry.deny = False
                retry = call('push', tag)
                self.assertEqual(retry.returncode, 0, retry.stdout + retry.stderr)
                self.assertIn('interrupted', registry.manifests)
                self.assertEqual(registry.uploads, {})
            finally:
                references = [tag]
                if 'interrupted' in registry.manifests:
                    manifest, _ = registry.manifests['interrupted']
                    references.append(f'{registry.authority}/{registry.repository}@{digest(manifest)}')
                for reference in references:
                    result, raw = session.request('DELETE', API + '/images/' + quote(reference, safe=''))
                    self.assertIn(result, (200, 404), raw)
        session.record({'blob_connection_interrupted': True, 'no_partial_tag': True,
                        'uploaded_manifest_on_retry': True})
