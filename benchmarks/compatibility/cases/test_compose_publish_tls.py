"""Publish a synthetic Compose model to a disposable trusted HTTPS registry."""

from contextlib import closing
import gzip
import hashlib
import json
from pathlib import Path
import ssl
import tempfile
import unittest
from urllib.parse import quote
from urllib.request import urlopen

import image_archives
from registry_push_fixture import digest
from support import API, alpine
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

            with session.tls_registry_witness(publish=True) as (registry, ca, unrelated_ca):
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
                # Check that the TLS endpoint works before exercising Compose.
                context = ssl.create_default_context(cafile=str(ca))
                with urlopen(f'https://{authority}/v2/', context=context, timeout=5) as response:
                    self.assertEqual(response.status, 200)
                session.runtime_measurements['fixture_ca_verified'] = True
                empty_certs = root / 'empty-certs'
                empty_certs.mkdir()
                # The pinned Go 1.27 Compose build opts into older macOS root
                # selection by default. Explicitly use the fixture roots.
                env = {'HOME': str(root), 'PATH': '/usr/bin:/bin', 'DOCKER_CONFIG': str(config),
                       'TMPDIR': str(root), 'SSL_CERT_FILE': str(ca), 'SSL_CERT_DIR': str(empty_certs),
                       'GODEBUG': 'x509sslcertoverrideplatform=1'}
                docker = [CLIENTS['docker'][0], '--host', f'unix://{session.connection.endpoint}',
                          'compose', '--project-name', name, '--env-file', '/dev/null']

                def invoke(*args, roots=ca):
                    with closing(session.connection.peer()) as peer:
                        peer.connect()
                    return session.run_host([*docker, *args], env={**env, 'SSL_CERT_FILE': str(roots)},
                                            cwd=root, timeout=20)

                def call(*args):
                    result = invoke(*args)
                    self.assertEqual(result.returncode, 0, (result.stdout, result.stderr))
                    return result.stdout

                rejected = invoke('-f', 'compose.json', 'publish', '--yes', target, roots=unrelated_ca)
                self.assertNotEqual(rejected.returncode, 0, (rejected.stdout, rejected.stderr))
                self.assertIn(b'certificate signed by unknown authority', rejected.stderr)
                self.assertNotIn('model', registry.manifests)
                session.runtime_measurements['unrelated_ca_rejected'] = True

                call('-f', 'compose.json', 'publish', '--yes', target)
                manifest, _ = registry.manifests['model']
                described = json.loads(manifest)
                self.assertTrue(described['layers'])
                config = json.loads(call('-f', 'oci://' + target, 'config', '--format', 'json'))
                effective = config['services']['probe']
                self.assertEqual({key: effective[key] for key in service}, service)

                session.runtime_measurements['model_published_and_rendered'] = True

                def distribution(reference):
                    return session.request('GET', API + '/distribution/' + quote(reference, safe='') + '/json')

                def inspect(reference, descriptor, platforms):
                    status, payload = distribution(reference)
                    self.assertEqual(status, 200, payload)
                    self.assertEqual(json.loads(payload), {'Descriptor': descriptor, 'Platforms': platforms})

                descriptor = {'digest': digest(encoded), 'size': len(encoded), 'mediaType': media}
                inspect(service['image'], descriptor, None)
                inspect(remote + '@' + descriptor['digest'], descriptor, None)

                def fixture_manifest(tag, kind, document):
                    payload = json.dumps({'schemaVersion': 2, 'mediaType': kind, **document},
                                         separators=(',', ':')).encode()
                    registry.manifests[tag] = registry.manifests[digest(payload)] = (payload, kind)
                    return {'mediaType': kind, 'digest': digest(payload), 'size': len(payload)}

                docker_image = fixture_manifest('docker-image',
                    'application/vnd.docker.distribution.manifest.v2+json', {
                        'config': {**base['config'], 'mediaType': 'application/vnd.docker.container.image.v1+json'},
                        'layers': [{**layer, 'mediaType': 'application/vnd.docker.image.rootfs.diff.tar.gzip'}
                                   for layer in base['layers']],
                    })
                image_settings = json.loads(image_config)
                platform = {key: image_settings[key] for key in ('os', 'architecture', 'variant', 'os.version', 'os.features')
                            if image_settings.get(key)}
                self.assertEqual((platform['os'], platform['architecture']), ('linux', 'arm64'))
                inspect(remote + ':docker-image', docker_image, [platform])

                docker_list = fixture_manifest('docker-list',
                    'application/vnd.docker.distribution.manifest.list.v2+json',
                    {'manifests': [{**docker_image, 'platform': platform}]})
                inspect(remote + ':docker-list', docker_list, [platform])

                status, payload = distribution(remote + ':missing')
                self.assertEqual(status, 404, payload)
                session.runtime_measurements['registry_manifest_metadata_verified'] = True

                app_target = remote + ':app'
                call('-f', 'compose.json', 'publish', '--yes', '--app', app_target)
                app_manifest, _ = registry.manifests['app']
                app_digest = digest(app_manifest)
                indexes = (json.loads(content) for key, (content, content_type) in registry.manifests.items()
                           if key.startswith('sha256:') and content_type == 'application/vnd.oci.image.index.v1+json')
                index, = (item for item in indexes if item.get('subject', {}).get('digest') == app_digest)
                service_descriptor, = index['manifests']
                self.assertEqual({key: service_descriptor[key] for key in descriptor}, descriptor)
                config = json.loads(call('-f', 'oci://' + app_target, 'config', '--format', 'json'))
                self.assertEqual(config['services']['probe']['command'], service['command'])
                self.assertEqual(config['services']['probe']['image'], service['image'] + '@' + descriptor['digest'])

        session.record({'trusted_https_publish': True, 'oci_model_loaded': True,
                        'services_unchanged': True, 'published_index_contains_service': True})
