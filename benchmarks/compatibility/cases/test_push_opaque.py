"""Run the official Docker CLI against non-UUID registry upload sessions."""

from contextlib import closing
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from urllib.parse import quote

from registry_push_fixture import digest
from support import API, alpine
from test_exec_cli import CLIENTS


class CompatibilityTests(unittest.TestCase):
    def test_opaque_upload_locations(self):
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
            remote = f'{registry.authority}/{registry.repository}'
            tag = remote + ':verified'
            denied = remote + ':denied'
            pulled = None

            def call(*args, timeout=20, checked=True):
                with closing(session.connection.peer()) as peer:
                    peer.connect()
                result = session.run_host([*command, *args], env=env, cwd=root, timeout=timeout)
                if checked:
                    self.assertEqual(result.returncode, 0, (args, result.stdout, result.stderr))
                return result

            def remove(reference):
                path = API + '/images/' + quote(reference, safe='')
                result, body = session.request('DELETE', path)
                self.assertIn(result, (200, 404), body)

            try:
                call('tag', image, tag)
                call('push', tag, timeout=40)
                self.assertGreaterEqual(len(registry.completed), 2)
                self.assertTrue(all(value.startswith('opaque.Conjet_~') and len(value) != 36
                                    for value in registry.completed))
                self.assertEqual(registry.uploads, {})
                manifest, _ = registry.manifests['verified']
                published = digest(manifest)
                refs = json.loads(manifest)
                for pointer in [refs['config'], *refs['layers']]:
                    self.assertEqual(digest(registry.blobs[pointer['digest']]), pointer['digest'])

                call('image', 'rm', tag)
                pulled = remote + '@' + published
                call('pull', '--platform', 'linux/arm64', pulled)
                inspected = json.loads(call('image', 'inspect', pulled).stdout)[0]
                self.assertIn(pulled, inspected['RepoDigests'])
                proof = call('run', '--rm', '--pull', 'never', '--network', 'none',
                             pulled, '/bin/busybox', 'echo', 'opaque-registry')
                self.assertEqual(proof.stdout, b'opaque-registry\n')

                call('tag', image, denied)
                registry.deny = True
                rejected = call('push', denied, timeout=30, checked=False)
                self.assertNotEqual(rejected.returncode, 0, rejected.stdout + rejected.stderr)
                self.assertNotIn('denied', registry.manifests)
                self.assertEqual(registry.uploads, {})
            finally:
                for reference in (tag, denied, pulled):
                    if reference:
                        remove(reference)
        session.record({'opaque_upload_id': True, 'query_state_preserved': True,
                        'blob_addresses_verified': True, 'retrieved_and_ran_by_digest': True,
                        'unauthorized_manifest_absent': True})
