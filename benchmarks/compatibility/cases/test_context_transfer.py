"""Verify stock CLI Docker context export and import with an owned endpoint."""

import hashlib
import json
from pathlib import Path
import tarfile
from tempfile import TemporaryDirectory
import unittest
from uuid import uuid4

from support import API
from test_exec_cli import CLIENTS


class CompatibilityTests(unittest.TestCase):
    def test_context_transfer(self):
        session = self.compatibility
        docker, expected = CLIENTS['docker']
        with Path(docker).open('rb') as executable:
            self.assertEqual(hashlib.file_digest(executable, 'sha256').hexdigest(), expected)
        original, imported = 'context-original', 'context-imported'
        marker = 'conjet-context-transfer-' + uuid4().hex
        description = 'Conjet isolated context transfer'
        endpoint = f'unix://{session.connection.endpoint}'
        volume = API + '/volumes/' + marker
        labels = {'dev.conjet.fixture.context-transfer': marker}
        with TemporaryDirectory(dir=session.connection.root) as scratch:
            root = Path(scratch)
            config = root / 'config'
            config.mkdir(mode=0o700)
            env = {'HOME': str(root), 'PATH': '/usr/bin:/bin',
                   'DOCKER_CONFIG': str(config), 'TMPDIR': str(root)}

            def cli(*arguments, success=True):
                session.connection.connect()
                session.connection.close()
                result = session.run_host([docker, '--config', config, *arguments], env=env,
                                          cwd=root, timeout=12)
                session.connection.connect()
                session.connection.close()
                if success:
                    self.assertEqual(result.returncode, 0, (result.stdout, result.stderr))
                else:
                    self.assertNotEqual(result.returncode, 0, (result.stdout, result.stderr))
                return result.stdout.strip()

            def contexts():
                return set(cli('context', 'ls', '--format', '{{.Name}}').decode().splitlines())

            archive = root / 'endpoint.dockercontext'
            cli('context', 'create', original, '--description', description, '--docker', 'host=' + endpoint)
            cli('context', 'export', original, archive)
            with tarfile.open(archive) as context:
                metadata = context.extractfile('meta.json')
                self.assertIsNotNone(metadata)
                with metadata:
                    exported = json.load(metadata)
                self.assertEqual(exported['Name'], original)
                self.assertEqual(exported['Metadata']['Description'], description)
                self.assertEqual(exported['Endpoints']['docker']['Host'], endpoint)

            cli('context', 'import', imported, archive)
            cli('context', 'rm', original)
            self.assertEqual(contexts(), {'default', imported})
            selected, = json.loads(cli('context', 'inspect', imported))
            self.assertEqual(selected['Metadata']['Description'], description)
            self.assertEqual(selected['Endpoints']['docker']['Host'], endpoint)

            malformed = root / 'invalid.dockercontext'
            malformed.write_bytes(b'invalid context fixture')
            cli('context', 'import', 'invalid-context', malformed, success=False)
            self.assertEqual(contexts(), {'default', imported})

            status, raw = session.request('POST', API + '/volumes/create', {'Name': marker, 'Labels': labels})
            self.assertEqual(status, 201, raw)
            try:
                cli('context', 'use', imported)
                self.assertEqual(cli('context', 'show').decode(), imported)
                found, = json.loads(cli('volume', 'inspect', marker))
                self.assertEqual((found['Name'], found['Labels']), (marker, labels))
            finally:
                status, raw = session.request('DELETE', volume)
                self.assertEqual(status, 204, raw)
            cli('context', 'use', 'default')
            cli('context', 'rm', imported)
            self.assertEqual(contexts(), {'default'})
        session.record({'configuration_preserved': True, 'imported_endpoint_verified': True,
                        'invalid_import_left_no_context': True, 'temporary_contexts_removed': True})
