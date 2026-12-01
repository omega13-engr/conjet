"""Cancel an official CLI pull at a controlled registry response boundary."""

import base64
from contextlib import closing
import gzip
import hashlib
import json
from pathlib import Path
import signal
import subprocess
import tempfile
import threading
import unittest
import uuid

try:
    from compatibility.run import remaining_case_timeout
except ModuleNotFoundError as error:
    if error.name != 'compatibility':
        raise
    from run import remaining_case_timeout

import image_archives
from support import alpine, container, exec_command
from test_exec_cli import CLIENTS, kill_group


class CompatibilityTests(unittest.TestCase):
    def test_cancel_before_manifest_publication(self):
        session = self.compatibility
        name = 'conjet-pull-cancel-' + uuid.uuid4().hex[:10]
        entered = threading.Event()
        release = threading.Event()
        marker = 'cancelled-pull-retried'

        def manifest_gate():
            entered.set()
            if not release.wait(12):
                raise TimeoutError('cancelled pull fixture did not release the manifest')

        with alpine(self, session) as base:
            (_, original, layers), = image_archives.records(
                self, image_archives.saved(self, session, base))
            image_config = image_archives.variant(original, marker)
            compressed = [layer if layer.startswith(b'\x1f\x8b') else gzip.compress(layer, mtime=0)
                          for layer in layers]
            with container(self, session, name, {
                'Image': base, 'Cmd': ['/bin/sleep', '90'],
                'HostConfig': {'NetworkMode': 'none'},
            }) as (container_path, _):
                status, body = session.request('POST', container_path + '/start')
                self.assertEqual(status, 204, body)
                with (session.auth_registry_fixture(image_config, compressed, manifest_gate=manifest_gate) as registry,
                      tempfile.TemporaryDirectory(dir=session.connection.root) as scratch):
                    root = Path(scratch)
                    config = root / 'docker'
                    config.mkdir(mode=0o700)
                    auth = base64.b64encode(f'{registry.username}:{registry.valid_password}'.encode())
                    (config / 'config.json').write_text(json.dumps({'auths': {
                        registry.authority: {'auth': auth.decode()},
                    }}))
                    env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(config),
                           'TMPDIR': str(root)}
                    reference = f'{registry.authority}/fixture/token:local'
                    digest_reference = f'{registry.authority}/fixture/token@{registry.manifest_digest}'
                    docker, expected_hash = CLIENTS['docker']
                    with Path(docker).open('rb') as stream:
                        self.assertEqual(hashlib.file_digest(stream, 'sha256').hexdigest(), expected_hash)
                    pull = [docker, '--host', f'unix://{session.connection.endpoint}',
                            'pull', '--platform', 'linux/arm64', reference]

                    def verify():
                        with closing(session.connection.peer(timeout=remaining_case_timeout(5))) as peer:
                            peer.connect()

                    def absent():
                        status, body = session.request('GET', image_archives.image_path(reference) + '/json')
                        self.assertEqual(status, 404, body)

                    try:
                        absent()
                        verify()
                        with subprocess.Popen(pull, cwd=root, env=env, stdin=subprocess.DEVNULL,
                                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                              start_new_session=True) as process:
                            try:
                                self.assertTrue(entered.wait(remaining_case_timeout(8)),
                                                'pull did not reach the held registry response')
                                self.assertIsNone(process.poll())
                                self.assertEqual(kill_group(process), -signal.SIGKILL)
                            finally:
                                release.set()
                                kill_group(process)
                        absent()
                        status, stdout, stderr = exec_command(
                            self, session, container_path, ['/bin/busybox', 'echo', 'live-service'])
                        self.assertEqual((status, stdout, stderr), (0, b'live-service\n', b''))
                        verify()
                        result = session.run_host(pull, cwd=root, env=env, timeout=25)
                        self.assertEqual(result.returncode, 0, 'retry of owned registry pull failed')
                        verify()
                        image_archives.runnable(self, session, name + '-image', reference, marker)
                    finally:
                        release.set()
                        for image in (reference, digest_reference):
                            status, raw = session.request('DELETE', image_archives.image_path(image))
                            self.assertIn(status, (200, 404), raw)
        session.record({'cancelled_at_registry_response': True, 'tag_absent_after_cancel': True,
                        'service_stdout': 'live-service', 'recovered_image_stdout': marker})
