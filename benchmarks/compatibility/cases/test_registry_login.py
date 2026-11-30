"""Exercise registry authentication with the pinned CLI and an owned helper."""

from base64 import b64encode
from contextlib import closing, ExitStack
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory
import unittest
from urllib.parse import quote

import image_archives
from support import API, alpine
from test_exec_cli import CLIENTS


HELPER = """
import json
import os
from pathlib import Path
import sys

root = Path(os.environ['DOCKER_CONFIG'])
store = root / 'credentials'
operation, = sys.argv[1:]
value = sys.stdin.read()
with (root / 'helper-events').open('a') as events:
    print(operation, file=events)
if operation == 'store':
    if (root / 'reject-store').exists():
        print('owned credential helper rejected the write')
        raise SystemExit(1)
    config = json.loads(value)
    assert set(config) == {'ServerURL', 'Username', 'Secret'}
    with os.fdopen(os.open(store, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600), 'w') as output:
        json.dump(config, output)
elif operation in ('erase', 'get'):
    config = json.loads(store.read_text()) if store.exists() else None
    if config is None or config['ServerURL'] != value.strip():
        if operation == 'get':
            print('credentials not found in native keychain')
            raise SystemExit(1)
    elif operation == 'get':
        print(json.dumps({key: config[key] for key in ('Username', 'Secret')}))
    else:
        store.unlink()
else:
    raise SystemExit('unsupported fixture helper operation')
"""


def tls_fixture_image():
    data = b'private registry compatibility fixture\n'
    layer = io.BytesIO()
    with tarfile.open(fileobj=layer, mode='w', format=tarfile.USTAR_FORMAT) as archive:
        marker = tarfile.TarInfo('registry-proof.txt')
        marker.size = len(data)
        marker.mode = 0o644
        archive.addfile(marker, io.BytesIO(data))
    raw = layer.getvalue()
    config = {
        'architecture': 'arm64',
        'os': 'linux',
        'config': {},
        'rootfs': {'type': 'layers', 'diff_ids': ['sha256:' + hashlib.sha256(raw).hexdigest()]},
    }
    return json.dumps(config, separators=(',', ':')).encode(), [gzip.compress(raw, mtime=0)]


class CompatibilityTests(unittest.TestCase):
    def test_private_registry_login(self):
        self.check_login(tls=False)

    def test_private_registry_https_login(self):
        self.check_login(tls=True)

    def test_private_registry_https_basic_login(self):
        self.check_login(tls=True, basic=True)

    def test_private_registry_https_separate_token_authority(self):
        self.check_login(tls=True, separate_issuer=True)

    def check_login(self, *, tls, basic=False, separate_issuer=False):
        session = self.compatibility
        docker, expected = CLIENTS['docker']
        with Path(docker).open('rb') as executable:
            self.assertEqual(hashlib.file_digest(executable, 'sha256').hexdigest(), expected)
        with ExitStack() as fixtures:
            if tls:
                config, layers = tls_fixture_image()
            else:
                base = fixtures.enter_context(alpine(self, session))
                (_, config, layers), = image_archives.records(self, image_archives.saved(self, session, base))
            registry_context = (session.tls_registry_witness((config, layers), auth=True) if tls
                                else session.auth_registry_fixture(config, layers))
            with (registry_context as registry, TemporaryDirectory(dir=session.connection.root) as owned):
                root = Path(owned)
                state = root / 'config'
                state.mkdir(mode=0o700)
                (state / 'config.json').write_text(json.dumps(
                    {'credHelpers': {registry.authority: 'conjet-fixture'}}
                ))
                helper = root / 'docker-credential-conjet-fixture'
                helper.write_text(f'#!{sys.executable}\n' + HELPER)
                helper.chmod(0o700)
                env = {'HOME': str(root), 'DOCKER_CONFIG': str(state), 'DOCKER_API_VERSION': '1.44',
                       'TMPDIR': str(root),
                       'PATH': os.pathsep.join((str(root), '/usr/bin', '/bin'))}
                command = [docker, '--host', f'unix://{session.connection.endpoint}']
                address = registry.authority
                tag = f'{address}/fixture/token:local'
                immutable = f'{address}/fixture/token@{registry.manifest_digest}'
                pull_ref = immutable if basic or separate_issuer else tag
                credential = state / 'credentials'
                wrong = secrets.token_urlsafe(24)
                passwords = (*registry.forbidden, wrong)
                forbidden = tuple(value.encode() for value in passwords) + tuple(
                    b64encode(f'{registry.username}:{value}'.encode()) for value in passwords
                )

                def cli(*args, password=None):
                    with closing(session.connection.peer()) as peer:
                        peer.connect()
                    result = session.run_host(
                        [*command, *args], env=env, cwd=root, timeout=25,
                        stdin=subprocess.PIPE if password is not None else subprocess.DEVNULL,
                        input=None if password is None else password.encode() + b'\n',
                    )
                    self.assertFalse(any(secret in result.stdout + result.stderr for secret in forbidden),
                                     'Docker printed a fixture credential')
                    return result

                def login(password):
                    return cli('login', '--username', registry.username, '--password-stdin',
                               address, password=password)

                def clean(reference):
                    status, _ = session.request('DELETE', image_archives.image_path(reference))
                    self.assertIn(status, (200, 404))

                try:
                    response_code, response = session.request('POST', API + '/auth', {
                        'username': registry.username, 'password': registry.valid_password,
                        'serveraddress': address,
                    })
                    self.assertFalse(any(secret in response for secret in forbidden),
                                     'Engine echoed a fixture credential')
                    self.assertEqual(response_code, 200, 'Engine rejected valid registry credentials')
                    self.assertEqual(json.loads(response)['Status'], 'Login Succeeded')
                    self.assertFalse(credential.exists(), 'Engine wrote to the CLI credential helper')

                    begin = len(registry.measurements)
                    invalid = login(wrong)
                    self.assertNotEqual(invalid.returncode, 0)
                    self.assertIn('denied_basic', registry.measurements[begin:],
                                  invalid.stderr.decode(errors='replace')[:512])
                    self.assertFalse(credential.exists())
                    begin = len(registry.measurements)
                    accepted = login(registry.valid_password)
                    self.assertEqual(accepted.returncode, 0, accepted.stderr.decode(errors='replace')[:512])
                    self.assertIn(b'Login Succeeded', accepted.stdout)
                    self.assertIn('accepted_live', registry.measurements[begin:])
                    self.assertTrue(credential.is_file(), 'credential helper did not store the login')
                    self.assertEqual(credential.stat().st_mode & 0o777, 0o600)
                    stored = json.loads(credential.read_text())
                    self.assertEqual(stored['ServerURL'], address)
                    self.assertEqual(stored['Username'], registry.username)
                    self.assertTrue(stored['Secret'] == registry.valid_password, 'wrong stored credential')
                    events = state / 'helper-events'
                    self.assertIn('store', events.read_text().splitlines())

                    pulled = cli('pull', pull_ref)
                    self.assertEqual(pulled.returncode, 0, pulled.stderr.decode(errors='replace')[:512])
                    details = image_archives.inspect(self, session, pull_ref)
                    self.assertIn(immutable, details['RepoDigests'])
                    self.assertIn('get', events.read_text().splitlines())
                    clean(tag)
                    clean(immutable)

                    self.assertEqual(cli('logout', address).returncode, 0, 'logout failed')
                    self.assertIn('erase', events.read_text().splitlines())
                    self.assertFalse(credential.exists(), 'logout did not erase the stored credential')
                    self.assertNotEqual(cli('pull', pull_ref).returncode, 0, 'pull succeeded after logout')
                    path = API + '/images/' + quote(pull_ref, safe='') + '/json'
                    self.assertEqual(session.request('GET', path)[0], 404)

                    (state / 'reject-store').touch()
                    rejected = login(registry.valid_password)
                    self.assertNotEqual(rejected.returncode, 0)
                    self.assertIn(b'owned credential helper rejected the write', rejected.stderr)
                    self.assertFalse(credential.exists())
                    settings = (state / 'config.json').read_bytes()
                    self.assertFalse(any(secret in settings for secret in forbidden),
                                     'Docker persisted a fixture credential in config.json')
                    if basic:
                        self.assertIn('basic_challenged', registry.measurements)
                        self.assertNotIn('issued_live', registry.measurements)
                    if separate_issuer:
                        self.assertIsNotNone(registry.token_authority)
                        self.assertNotEqual(registry.token_authority, registry.authority)
                        self.assertIn('separate_authority_issued_token', registry.measurements)
                        self.assertNotIn('registry_received_password', registry.measurements)
                finally:
                    clean(tag)
                    clean(immutable)
        session.record({
            **({'trusted_https': True} if tls else {}),
            **({'basic_challenge_verified': True} if basic else {}),
            **({'separate_token_authority_verified': True} if separate_issuer else {}),
            'engine_auth_verified': True, 'invalid_credentials_rejected': True,
            'helper_stored_login': True,
            'helper_enabled_private_pull': True, 'logout_erased_login': True,
            'pull_denied_after_logout': True, 'helper_failure_propagated': True,
        })
