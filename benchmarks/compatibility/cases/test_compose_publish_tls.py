"""Publish a synthetic Compose model to a disposable trusted HTTPS registry."""

from contextlib import closing
import gzip
import hashlib
import json
from pathlib import Path
import ssl
import tempfile
import unittest
from urllib.request import urlopen

import image_archives
from registry_auth_fixture import reserve_registry
from registry_push_fixture import digest, push_registry
from registry_tls_certs import chains
from support import alpine
from test_exec_cli import CLIENTS


class CompatibilityTests(unittest.TestCase):
    def test_compose_oci_publish(self):
        session = self.compatibility
        with (tempfile.TemporaryDirectory(dir=session.connection.root) as scratch,
              alpine(self, session) as image):
            root = Path(scratch)
            config = root / 'config'
            plugins = config / 'cli-plugins'
            plugins.mkdir(parents=True, mode=0o700)
            for key in ('docker', 'compose'):
                executable, expected = CLIENTS[key]
                with Path(executable).open('rb') as stream:
                    self.assertEqual(hashlib.file_digest(stream, 'sha256').hexdigest(), expected)
                if key == 'compose':
                    (plugins / 'docker-compose').symlink_to(executable)

            with (chains(root) as (server_context, ca, _),
                  reserve_registry() as listener,
                  push_registry(listener, tls_context=server_context) as registry):
                authority = registry.authority
                remote = f'{authority}/{registry.repository}'
                name = 'conjet-tls-compose'
                target = remote + ':model'
                (_, image_config, layers), = image_archives.records(
                    self, image_archives.saved(self, session, image))

                def blob(content, media):
                    reference = digest(content)
                    registry.blobs[reference] = content
                    return {'mediaType': media, 'digest': reference, 'size': len(content)}

                media = 'application/vnd.oci.image.manifest.v1+json'
                base = {'schemaVersion': 2, 'mediaType': media,
                        'config': blob(image_config, 'application/vnd.oci.image.config.v1+json'),
                        'layers': [blob(layer if layer.startswith(b'\x1f\x8b') else gzip.compress(layer, mtime=0),
                                        'application/vnd.oci.image.layer.v1.tar+gzip') for layer in layers]}
                encoded = json.dumps(base, separators=(',', ':')).encode()
                registry.manifests['service'] = registry.manifests[digest(encoded)] = (encoded, media)
                service = {'image': remote + ':service', 'command': ['echo', 'synthetic']}
                (root / 'compose.json').write_text(json.dumps({'services': {'probe': service}}))
                # Independently verify the test CA without touching the host
                # keychain or assuming the stock Compose client will use it.
                context = ssl.create_default_context(cafile=str(ca))
                with urlopen(f'https://{authority}/v2/', context=context, timeout=5) as response:
                    self.assertEqual(response.status, 200)
                session.runtime_measurements['fixture_ca_verified'] = True
                env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(config),
                       'TMPDIR': str(root), 'SSL_CERT_FILE': str(ca)}
                docker = [CLIENTS['docker'][0], '--host', f'unix://{session.connection.endpoint}',
                          'compose', '--project-name', name, '--env-file', '/dev/null']

                def call(*args):
                    with closing(session.connection.peer()) as peer:
                        peer.connect()
                    result = session.run_host([*docker, *args], env=env, cwd=root, timeout=20)
                    self.assertEqual(result.returncode, 0, (result.stdout, result.stderr))
                    return result.stdout

                call('-f', 'compose.json', 'publish', '--yes', target)
                manifest, _ = registry.manifests['model']
                described = json.loads(manifest)
                self.assertTrue(described['layers'])
                config = json.loads(call('-f', 'oci://' + target, 'config', '--format', 'json'))
                effective = config['services']['probe']
                self.assertEqual({key: effective[key] for key in service}, service)

                app_target = remote + ':app'
                call('-f', 'compose.json', 'publish', '--yes', '--app', app_target)
                index, _ = registry.manifests['app']
                descriptors = json.loads(index)['manifests']
                self.assertGreaterEqual(len(descriptors), 2)
                self.assertTrue(any(entry['digest'] == digest(encoded) for entry in descriptors))
                config = json.loads(call('-f', 'oci://' + app_target, 'config', '--format', 'json'))
                self.assertEqual(config['services']['probe']['command'], service['command'])

        session.record({'trusted_https_publish': True, 'oci_model_loaded': True,
                        'services_unchanged': True, 'published_index_contains_service': True})
