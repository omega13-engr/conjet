"""Unimplemented conformance contracts; replace each failure with its real fixture."""
import base64
import gzip
import hashlib
import http.client
import io
import json
import os
import re
import socket
import subprocess
import sys
import tarfile
import time
import unittest
import uuid
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import quote, urlencode

import image_archives
import registry_tls_fixture
from registry_fixture import digest, seed_owned_registry
from registry_fixture import request as registry_request
from support import API, alpine, container, demultiplex, pinned_image


class CompatibilityTests(unittest.TestCase):
    def test_general_references(self):
        'DC-035: Pull real Docker Hub and private registry tags and immutable arm64 manifests.'
        session = self.compatibility
        prefix = 'conjet-registry-tags-' + uuid.uuid4().hex[:12]
        public = 'docker.io/library/busybox'
        public_tag = '1.36.1-musl'
        pinned = 'sha256:2f00809d318560dc1f14d7c10fffd18bfd4dd133b56b04f60fda7f45719b3950'
        registry_pin = 'sha256:fa647fc1e5d5df7d8d923fb6332aab8e78783f8fca1a1394efb4011f68f5a793'
        measurements = {}

        def pull(repository, selector):
            peer = type(session)(session.connection.peer(timeout=80))
            query = urlencode({'fromImage': repository, 'tag': selector, 'platform': 'linux/arm64'})
            status, result = peer.request('POST', API + '/images/create?' + query)
            self.assertEqual(status, 200, result)
            messages = [json.loads(entry) for entry in result.splitlines()]
            self.assertTrue(messages)
            self.assertFalse(any(message.get('error') or message.get('errorDetail')
                                 for message in messages), messages)

        def inspect(reference):
            image = image_archives.inspect(self, session, reference)
            self.assertEqual((image['Os'], image['Architecture']), ('linux', 'arm64'))
            self.assertRegex(image['Id'], r'^sha256:[0-9a-f]{64}$')
            return image

        def request(method, path, status, body=None):
            code, result = session.request(method, path, body)
            self.assertEqual(code, status, result)
            return result

        def clean(reference):
            code, raw = session.request('DELETE', image_archives.image_path(reference))
            self.assertIn(code, (200, 404), raw)

        with self.subTest(registry='Docker Hub'):
            mutable, immutable = f'{public}:{public_tag}', f'{public}@{pinned}'
            self.assertEqual(session.request('GET', image_archives.image_path(mutable) + '/json')[0], 404)
            try:
                pull(public, public_tag)
                tagged = inspect(mutable)
                pull(public, pinned)
                exact = inspect(immutable)
                self.assertEqual(tagged['RootFS'], exact['RootFS'])
                self.assertTrue(any(ref.endswith('@' + pinned) for ref in exact['RepoDigests']))
                for label, reference in (('tag', mutable), ('pin', immutable)):
                    with container(self, session, prefix + '-public-' + label, {
                            'Image': reference, 'Cmd': ['/bin/busybox', 'echo', 'owned-public'],
                            'HostConfig': {'NetworkMode': 'none'},
                    }) as (path, _):
                        request('POST', path + '/start', 204)
                        self.assertEqual(json.loads(request('POST', path + '/wait', 200))['StatusCode'], 0)
                        self.assertEqual(demultiplex(self, request('GET', path + '/logs?stdout=true&stderr=true', 200)),
                                         (b'owned-public\n', b''))
                measurements['public_manifest'] = pinned
            finally:
                clean(mutable)
                clean(immutable)

        with self.subTest(registry='owned distribution'):
            # The seeded images share verified Alpine layers but have distinct
            # process configurations. Each is a real pull from the owned service.
            with (alpine(self, session) as base,
                  pinned_image(self, session, 'registry', registry_pin) as registry):
                (_, config, layers), = image_archives.records(
                    self, image_archives.saved(self, session, base))
                compressed = [blob if blob.startswith(b'\x1f\x8b') else gzip.compress(blob, mtime=0)
                              for blob in layers]
                volume = prefix + '-store'
                request('POST', API + '/volumes/create', 201, {'Name': volume})
                try:
                    with container(self, session, prefix, {
                            'Image': registry, 'ExposedPorts': {'5000/tcp': {}},
                            'HostConfig': {'NetworkMode': 'bridge',
                                'Mounts': [{'Type': 'volume', 'Source': volume, 'Target': '/var/lib/registry'}],
                                'PortBindings': {'5000/tcp': [{'HostIp': '127.0.0.1', 'HostPort': ''}]}},
                    }) as (path, _):
                        request('POST', path + '/start', 204)
                        settings = json.loads(request('GET', path + '/json', 200))['NetworkSettings']
                        (binding,) = settings['Ports']['5000/tcp']
                        self.assertEqual(binding['HostIp'], '127.0.0.1')
                        port = int(binding['HostPort'])
                        repo = 'conjet-private/canary'
                        address = f'127.0.0.1:{port}/{repo}'
                        tag = address + ':mutable'
                        identities = []
                        references = []
                        try:
                            for version in ('first-image', 'second-image'):
                                changed = image_archives.variant(config, version)
                                manifest = seed_owned_registry(self, session, port, repo,
                                                               'mutable', changed, compressed)
                                reference = f'{address}@{manifest}'
                                references.append(reference)
                                pull(address, 'mutable')
                                selected = inspect(tag)
                                self.assertIn(reference, selected['RepoDigests'])
                                image_archives.runnable(self, session, prefix + '-' + version, tag, version)
                                pull(address, manifest)
                                by_digest = inspect(reference)
                                self.assertEqual(selected['RootFS'], by_digest['RootFS'])
                                (_, loaded, _), = image_archives.records(
                                    self, image_archives.saved(self, session, reference))
                                self.assertEqual(loaded, changed)
                                identities.append(hashlib.sha256(loaded).hexdigest())
                            self.assertNotEqual(identities[0], identities[1])
                            self.assertNotEqual(references[0], references[1])
                            image_archives.runnable(self, session, prefix + '-old-pin', references[0], 'first-image')
                            measurements['private_distinct_configs'] = identities
                        finally:
                            clean(tag)
                            for reference in reversed(references):
                                clean(reference)
                finally:
                    code, result = session.request('DELETE', API + '/volumes/' + volume)
                    self.assertIn(code, (204, 404), result)
        self.assertEqual(set(measurements), {'public_manifest', 'private_distinct_configs'})
        session.record(measurements)

    def test_auth_null_fields(self):
        'DC-036: Exercise a real SDK pull with null optionals, invalid credentials and an expired bearer token.'
        session = self.compatibility
        connection = session.connection
        repository = 'fixture/token'
        label = 'conjet-registry-auth-' + uuid.uuid4().hex[:12]
        marker = 'owned-authenticated-registry-image'

        base_pin = 'sha256:2f00809d318560dc1f14d7c10fffd18bfd4dd133b56b04f60fda7f45719b3950'
        with (pinned_image(self, session, 'busybox', base_pin) as base,
              TemporaryDirectory(dir=connection.root) as sdk_home):
            (_, source_config, layers), = image_archives.records(
                self, image_archives.saved(self, session, base))
            image = json.loads(image_archives.variant(source_config, marker))
            image['config']['Cmd'] = ['/bin/busybox', 'echo', marker]
            image_config = json.dumps(image, sort_keys=True, separators=(',', ':')).encode()
            compressed = [layer if layer.startswith(b'\x1f\x8b') else gzip.compress(layer, mtime=0)
                          for layer in layers]
            with session.auth_registry_fixture(image_config, compressed) as fixture:
                address = fixture.authority + '/' + repository
                tagged = address + ':local'
                image = image_archives.image_path(tagged)
                script = Path(__file__).with_name('registry_auth_sdk.py')
                endpoint = str(connection.endpoint)
                policy = ('(version 1) (allow default) (deny network-outbound) '
                          '(allow network-outbound (remote unix-socket (path-literal '
                          + json.dumps(endpoint) + ')))')
                malformed = 'invalid-' + uuid.uuid4().hex
                forbidden = [*fixture.forbidden, malformed]

                def pull(password):
                    auth = {'username': fixture.username, 'password': password, 'serveraddress': None,
                            'email': None, 'identitytoken': None, 'registrytoken': None}
                    connection.connect()
                    connection.close()
                    command = session.run_host(
                        ['/usr/bin/sandbox-exec', '-p', policy,
                         os.environ.get('CONJET_COMPAT_PYTHON', sys.executable), '-B', script,
                         'unix://' + endpoint, address, 'local'],
                        input=json.dumps({'auth': auth, 'forbidden': forbidden}).encode(),
                        stdin=subprocess.PIPE, timeout=60, cwd=sdk_home,
                        env={'HOME': sdk_home, 'TMPDIR': sdk_home, 'DOCKER_CONFIG': sdk_home,
                             'PATH': '/usr/bin:/bin'},
                    )
                    connection.connect()
                    connection.close()
                    for value in forbidden:
                        self.assertTrue(value.encode() not in command.stdout + command.stderr,
                                         'SDK process echoed a synthetic credential')
                    self.assertEqual(command.returncode, 0, 'pinned Docker SDK pull process failed')
                    result = json.loads(command.stdout)
                    self.assertIs(result['credential_echoed'], False)
                    return result

                def absent():
                    status, body = session.request('GET', image + '/json')
                    self.assertEqual(status, 404, 'failed authenticated pull published an image')
                    for value in forbidden:
                        self.assertTrue(value.encode() not in body, 'engine echoed a synthetic credential')

                try:
                    absent()
                    for password, witness in ((malformed, 'denied_basic'),
                                              (fixture.expired_password, 'denied_expired')):
                        first = len(fixture.measurements)
                        failure = pull(password)
                        self.assertIn(failure['status'], ('error', 401, 403, 500))
                        self.assertIs(failure['authentication_failure'], True, fixture.measurements[first:])
                        self.assertIn(witness, fixture.measurements[first:])
                        absent()

                    first = len(fixture.measurements)
                    valid = pull(fixture.valid_password)
                    self.assertEqual(valid, {'status': None, 'credential_echoed': False,
                                             'authentication_failure': False})
                    measurements = fixture.measurements[first:]
                    self.assertIn('issued_live', measurements)
                    self.assertIn('accepted_live', measurements)
                    details = image_archives.inspect(self, session, tagged)
                    self.assertIn(address + '@' + fixture.manifest_digest, details['RepoDigests'])
                    (_, saved_config, _), = image_archives.records(
                        self, image_archives.saved(self, session, tagged))
                    expected_config = hashlib.sha256(image_config).hexdigest()
                    self.assertEqual(hashlib.sha256(saved_config).hexdigest(), expected_config)
                    self.assertIn(details['Id'], ('sha256:' + expected_config, fixture.manifest_digest))
                    image_archives.runnable(self, session, label, tagged, marker)
                finally:
                    image_archives.clean(self, session, tagged)
                    immutable = image_archives.image_path(address + '@' + fixture.manifest_digest)
                    status, raw = session.request('DELETE', immutable)
                    self.assertIn(status, (200, 404), raw)
                    self.assertEqual(session.request('GET', immutable + '/json')[0], 404)
        session.record({'sdk': 'docker-py/7.1.0', 'null_fields_pull_ran_image': True,
                        'invalid_basic_denied': True, 'expired_bearer_denied': True,
                        'synthetic_credentials_echoed': False})

    def test_registry_tls(self):
        'DC-037: Pull with an owned CA and approved CONNECT, reject untrusted TLS and inspect credential isolation.'
        session = self.compatibility

        with alpine(self, session) as base:
            (_, config, layers), = image_archives.records(self, image_archives.saved(self, session, base))
            fixture_image = registry_tls_fixture.fixture_image(config, layers)
            with session.tls_registry_witness(fixture_image) as (fixture, connections):
                registry = fixture.origin + '/fixture/tls'
                blind = fixture.blind + '/fixture/tls'
                tag = registry + ':local'
                forbidden = fixture.password.encode()
                authorization = base64.urlsafe_b64encode(json.dumps({
                    'username': fixture.username, 'password': fixture.password, 'serveraddress': fixture.origin,
                }).encode())
                label = 'conjet-registry-tls-' + uuid.uuid4().hex[:12]

                def pull(name, *, authenticated):
                    peer = session.connection.peer(timeout=60)
                    headers = {'X-Registry-Auth': authorization.decode('ascii')} if authenticated else {}
                    route = API + '/images/create?' + urlencode({'fromImage': name, 'tag': 'local',
                                                                'platform': 'linux/arm64'})
                    try:
                        peer.request('POST', route, headers=headers)
                        with peer.getresponse() as reply:
                            data = reply.read(1024 * 1024 + 1)
                            self.assertLessEqual(len(data), 1024 * 1024)
                            self.assertTrue(forbidden not in data and authorization not in data,
                                            'Docker response echoed fixture credentials')
                            return reply.status, data
                    finally:
                        peer.close()

                try:
                    status, rejected = pull(blind, authenticated=False)
                    self.assertIn(status, (200, 500), rejected[:1024])
                    self.assertRegex(rejected.lower(), rb'certificate|unknown authority|x509')
                    code, _ = session.request('GET', image_archives.image_path(blind + ':local') + '/json')
                    self.assertEqual(code, 404, 'untrusted registry published an image')
                    self.assertNotIn('unexpected_untrusted_http', fixture.events)

                    status, transferred = pull(registry, authenticated=True)
                    self.assertEqual(status, 200, transferred[:1024])
                    lines = [json.loads(line) for line in transferred.splitlines() if line.strip()]
                    self.assertTrue(lines)
                    self.assertFalse(any(line.get('error') or line.get('errorDetail') for line in lines), lines)
                    inspected = image_archives.inspect(self, session, tag)
                    self.assertIn(registry + '@' + fixture.manifest, inspected['RepoDigests'])
                    (_, configuration, _), = image_archives.records(self, image_archives.saved(self, session, tag))
                    self.assertEqual('sha256:' + hashlib.sha256(configuration).hexdigest(), fixture.config)
                    image_archives.runnable(self, session, label, tag, 'owned-registry-tls-origin')
                    self.assertIn('origin_authenticated', fixture.events)
                    self.assertIn('redirected_blob', fixture.events)
                    self.assertIn('mirror_without_authorization', fixture.events)
                    self.assertNotIn('mirror_received_authorization', fixture.events)
                    self.assertEqual({target for kind, target in connections if kind == 'accepted'},
                                     set(fixture.routes))
                finally:
                    image_archives.clean(self, session, tag)
                    immutable = image_archives.image_path(registry + '@' + fixture.manifest)
                    status, raw = session.request('DELETE', immutable)
                    self.assertIn(status, (200, 404), raw)
                session.record({'scoped_ca_verified': True, 'untrusted_ca_rejected': True,
                                'approved_proxy_relayed_tls': True, 'redirected_blob_credential_free': True,
                                'verified_image_content_ran': True, 'manifest_digest': fixture.manifest,
                                'configuration_digest': fixture.config})

    def test_push_digests(self):
        'DC-038: Push and pull roundtrip preserve manifest identity; RepoDigests contains registry digest rather than config ID.'
        session = self.compatibility
        prefix = 'conjet-push-proof-' + uuid.uuid4().hex[:12]
        marker = 'owned-push-proof'
        repository = 'conjet-private/push-proof'
        tag = 'test'
        registry_pin = 'sha256:fa647fc1e5d5df7d8d923fb6332aab8e78783f8fca1a1394efb4011f68f5a793'
        accepted = ','.join((
            'application/vnd.oci.image.index.v1+json',
            'application/vnd.oci.image.manifest.v1+json',
            'application/vnd.docker.distribution.manifest.list.v2+json',
            'application/vnd.docker.distribution.manifest.v2+json',
        ))

        def checked(method, path, expected, body=None):
            status, raw = session.request(method, path, body)
            self.assertEqual(status, expected, raw)
            return raw

        with alpine(self, session) as base, pinned_image(self, session, 'registry', registry_pin) as registry:
            (_, original, layers), = image_archives.records(self, image_archives.saved(self, session, base))
            config = image_archives.variant(original, marker)
            config_id = digest(config)
            volume = prefix + '-data'
            checked('POST', API + '/volumes/create', 201, {'Name': volume})
            try:
                with container(self, session, prefix, {
                        'Image': registry, 'ExposedPorts': {'5000/tcp': {}},
                        'HostConfig': {'NetworkMode': 'bridge',
                            'Mounts': [{'Type': 'volume', 'Source': volume, 'Target': '/var/lib/registry'}],
                            'PortBindings': {'5000/tcp': [{'HostIp': '127.0.0.1', 'HostPort': ''}]}},
                }) as (path, _):
                    checked('POST', path + '/start', 204)
                    info = json.loads(checked('GET', path + '/json', 200))
                    (binding,) = info['NetworkSettings']['Ports']['5000/tcp']
                    self.assertEqual(binding['HostIp'], '127.0.0.1')
                    port = int(binding['HostPort'])
                    deadline = time.monotonic() + 12
                    while True:
                        try:
                            code, _, _ = registry_request(session, port, 'GET', '/v2/')
                            if code == 200:
                                break
                        except (OSError, http.client.HTTPException):
                            pass
                        self.assertLess(time.monotonic(), deadline, 'owned registry did not become ready')
                        time.sleep(0.1)
                    address = f'127.0.0.1:{port}/{repository}'
                    name = address + ':' + tag
                    reference = None

                    def fetch(kind, identity, *, bound=8192):
                        code, headers, raw = registry_request(
                            session, port, 'GET', f'/v2/{repository}/{kind}/{identity}',
                            accept=accepted if kind == 'manifests' else None, bound=bound)
                        self.assertEqual(code, 200, raw[:1024])
                        self.assertEqual(headers.get('Docker-Content-Digest'), digest(raw))
                        if identity.startswith('sha256:'):
                            self.assertEqual(identity, digest(raw))
                        return raw

                    try:
                        image_archives.load(self, session, image_archives.build_archive({name: config}, layers))
                        image_archives.runnable(self, session, prefix + '-local', name, marker)
                        client = session.connection.peer(timeout=80)
                        try:
                            endpoint = image_archives.image_path(address) + '/push?' + urlencode({'tag': tag})
                            client.request('POST', endpoint, body=b'',
                                           headers={'X-Registry-Auth': 'e30='})
                            with client.getresponse() as reply:
                                stream = reply.read(1024 * 1024 + 1)
                                self.assertEqual(reply.status, 200, stream[:1024])
                                self.assertLessEqual(len(stream), 1024 * 1024)
                        finally:
                            client.close()
                        events = [json.loads(row) for row in stream.splitlines()]
                        self.assertTrue(events)
                        self.assertFalse(any(event.get('error') or event.get('errorDetail')
                                             for event in events), events)
                        reported = {event['aux']['Digest'] for event in events
                                    if event.get('aux', {}).get('Digest')}
                        for event in events:
                            reported.update(re.findall(r'\bdigest: (sha256:[a-f0-9]{64})\b',
                                                       event.get('status', '')))
                        remote = fetch('manifests', tag)
                        manifest_id = digest(remote)
                        self.assertEqual(reported, {manifest_id}, events)
                        self.assertNotEqual(manifest_id, config_id)
                        self.assertEqual(fetch('manifests', manifest_id), remote)
                        model = json.loads(remote)
                        if 'manifests' in model:
                            (platform,) = [item for item in model['manifests']
                                          if item.get('platform', {}).get('architecture') == 'arm64'
                                          and item['platform']['os'] == 'linux']
                            model = json.loads(fetch('manifests', platform['digest']))
                        self.assertEqual(model['config']['digest'], config_id)
                        self.assertEqual(fetch('blobs', config_id, bound=64 * 1024), config)
                        for layer in model['layers']:
                            raw = fetch('blobs', layer['digest'], bound=image_archives.LIMIT)
                            self.assertEqual(len(raw), layer['size'])
                        reference = address + '@' + manifest_id
                        selected = image_archives.inspect(self, session, name)
                        self.assertIn(reference, selected['RepoDigests'])
                        self.assertNotIn(address + '@' + config_id, selected['RepoDigests'])
                        image_archives.clean(self, session, name)
                        if session.request('GET', image_archives.image_path(reference) + '/json')[0] == 200:
                            checked('DELETE', image_archives.image_path(reference), 200)
                        checked('GET', image_archives.image_path(reference) + '/json', 404)
                        pull_client = type(session)(session.connection.peer(timeout=80))
                        status, result = pull_client.request('POST', API + '/images/create?' + urlencode({
                            'fromImage': address, 'tag': manifest_id, 'platform': 'linux/arm64',
                        }))
                        self.assertEqual(status, 200, result)
                        self.assertFalse(any('error' in json.loads(line) for line in result.splitlines()), result)
                        pulled = image_archives.inspect(self, session, reference)
                        self.assertIn(reference, pulled['RepoDigests'])
                        (_, persisted, _), = image_archives.records(
                            self, image_archives.saved(self, session, reference))
                        self.assertEqual(persisted, config)
                        image_archives.runnable(self, session, prefix + '-pulled', reference, marker)
                    finally:
                        image_archives.clean(self, session, name)
                        if reference:
                            status, raw = session.request('DELETE', image_archives.image_path(reference))
                            self.assertIn(status, (200, 404), raw)
            finally:
                status, raw = session.request('DELETE', API + '/volumes/' + volume)
                self.assertIn(status, (204, 404), raw)
        session.record({'remote_manifest_verified_by_tag_and_digest': True,
                        'repodigest_distinct_from_config': True, 'config_sha256': config_id,
                        'fresh_pull_digest_and_runnable_verified': True})

    def test_diffids_scanner(self):
        'DC-039: Inspect RootFS diff IDs match saved archive; Trivy can scan through Docker API.'
        session = self.compatibility
        connection = session.connection
        trivy = Path(os.environ.get('CONJET_COMPAT_TRIVY', '/opt/homebrew/bin/trivy'))
        with trivy.open('rb') as source:
            self.assertIn(hashlib.file_digest(source, 'sha256').hexdigest(), {
                '0a9adc3d88209ab0bc8458f356a6c2a8d78aa22337397f1a167262d4913839ce',
                # trivy/0.77.0/bin/trivy from Homebrew's arm64_golden_gate bottle
                # sha256:3fbd13663328bc1128451e63ccc20892e9c52a203d93c069d7f92380e8d1842f
                '4bace0bdadc0985cb8bc1237bd61ba557c74cfac37760db993f16c2118d1a1a6',
            })
        repo = 'conjet-diffids-' + uuid.uuid4().hex[:16]
        tagged = repo + ':local'
        target = API + '/images/' + quote(tagged, safe='')
        size_limit = 16 * 1024 * 1024

        def fetch_archive():
            peer = connection.peer(timeout=20)
            try:
                peer.request('GET', API + '/images/get?' + urlencode({'names': tagged}))
                with peer.getresponse() as response:
                    self.assertEqual(response.status, 200)
                    data = response.read(size_limit + 1)
                    self.assertLessEqual(len(data), size_limit)
                    return data
            finally:
                peer.close()

        def archive_diff_ids(archive):
            def read(member):
                item = archive.getmember(member)
                self.assertTrue(item.isfile())
                self.assertLessEqual(item.size, size_limit)
                return archive.extractfile(item).read()

            item, = json.loads(read('manifest.json'))
            metadata = json.loads(read(item['Config']))
            actual_layers = []
            for path in item['Layers']:
                layer = read(path)
                if layer.startswith(b'\x1f\x8b'):
                    with gzip.GzipFile(fileobj=io.BytesIO(layer)) as stream:
                        layer = stream.read(48 * 1024 * 1024 + 1)
                self.assertLessEqual(len(layer), 48 * 1024 * 1024)
                actual_layers.append('sha256:' + hashlib.sha256(layer).hexdigest())
            self.assertEqual(metadata['rootfs']['type'], 'layers')
            self.assertEqual(metadata['rootfs']['diff_ids'], actual_layers)
            self.assertTrue(actual_layers)
            return actual_layers, metadata['history']

        with alpine(self, session) as image:
            try:
                status, raw = session.request('POST', API + '/images/' + quote(image, safe='')
                                              + '/tag?' + urlencode({'repo': repo, 'tag': 'local'}))
                self.assertEqual(status, 201, raw)
                status, raw = session.request('GET', target + '/json')
                self.assertEqual(status, 200, raw)
                metadata = json.loads(raw)
                with tarfile.open(fileobj=io.BytesIO(fetch_archive()), mode='r:*') as archive:
                    layers, history = archive_diff_ids(archive)
                self.assertEqual(metadata['RootFS'], {'Type': 'layers', 'Layers': layers})
                status, raw = session.request('GET', target + '/history')
                self.assertEqual(status, 200, raw)
                reported = json.loads(raw)
                self.assertTrue(reported)
                self.assertEqual(len(reported), len(history))
                commands = []
                for step, item in zip(reversed(history), reported, strict=True):
                    created = int(datetime.fromisoformat(step['created']).timestamp()) if step.get('created') else 0
                    self.assertEqual(item['Created'], created)
                    self.assertEqual(item['CreatedBy'], step.get('created_by', ''))
                    self.assertEqual(item['Comment'], step.get('comment', ''))
                    if step.get('empty_layer'):
                        self.assertEqual(item['Size'], 0)
                    commands.append(item['CreatedBy'])

                with TemporaryDirectory(dir=connection.root) as scratch:
                    connection.connect()
                    connection.close()
                    result = session.run_host([
                        trivy, '--cache-dir', Path(scratch) / 'cache', 'image', '--image-src', 'docker',
                        '--scanners', 'license', '--format', 'json', '--list-all-pkgs',
                        '--offline-scan', '--skip-db-update', '--skip-java-db-update',
                        '--skip-check-update', '--skip-version-check', '--disable-telemetry',
                        '--no-progress', tagged,
                    ], cwd=scratch, env={'HOME': scratch, 'PATH': '/usr/bin:/bin',
                                        'DOCKER_HOST': 'unix://' + str(connection.endpoint)},
                        text=True, timeout=25)
                    connection.connect()
                    connection.close()
                    self.assertEqual(result.returncode, 0, result.stderr)
                    report = json.loads(result.stdout)
                    self.assertEqual(report['ArtifactName'], tagged)
                    alpine_result, = (row for row in report['Results'] if row.get('Class') == 'os-pkgs'
                                       and row.get('Type') == 'alpine')
                    packages = sorted((pkg['Name'], pkg['Version']) for pkg in alpine_result['Packages'])
                    self.assertLessEqual({'busybox', 'musl', 'apk-tools'}, {name for name, _ in packages})
                    self.assertTrue(all(version for _, version in packages))
            finally:
                status, raw = session.request('DELETE', target)
                self.assertIn(status, (200, 404), raw)
        session.record({'diff_ids': layers, 'history_commands': commands,
                        'trivy_source': 'docker', 'apk_packages': packages})

    def test_archive_roundtrip(self):
        'DC-040: Save and load compressed and multi-image archives preserving tags, metadata and runnable contents.'
        session = self.compatibility
        prefix = 'conjet-image-archive-' + uuid.uuid4().hex[:12]
        expected = {prefix + ':alpha': 'neutral-archive-alpha', prefix + ':beta': 'neutral-archive-beta'}
        result = {}
        with alpine(self, session) as image:
            (_, base_config, layers), = image_archives.records(
                self, image_archives.saved(self, session, image))
            configs = {tag: image_archives.variant(base_config, marker) for tag, marker in expected.items()}
            try:
                for tag, config in configs.items():
                    image_archives.load(self, session, image_archives.build_archive({tag: config}, layers))
                    self.assertEqual(image_archives.inspect(self, session, tag)['Config']['Cmd'],
                                     ['/bin/echo', expected[tag]])
                archive = image_archives.saved(self, session, *expected)
                saved = image_archives.records(self, archive)
                self.assertEqual(len(saved), 2)
                saved_tags = set()
                for item, config, _ in saved:
                    tag, = item['RepoTags']
                    saved_tags.add(tag)
                    self.assertEqual(hashlib.sha256(config).hexdigest(),
                                     hashlib.sha256(configs[tag]).hexdigest())
                self.assertEqual(saved_tags, set(expected))

                for tag in expected:
                    image_archives.clean(self, session, tag)
                image_archives.load(self, session, gzip.compress(archive, mtime=0))
                for index, (tag, marker) in enumerate(expected.items()):
                    detail = image_archives.inspect(self, session, tag)
                    self.assertIn(tag, detail['RepoTags'])
                    self.assertEqual(detail['Architecture'], 'arm64')
                    self.assertEqual(detail['Os'], 'linux')
                    self.assertEqual(detail['Config']['Cmd'], ['/bin/echo', marker])
                    image_archives.runnable(self, session, prefix + '-' + str(index), tag, marker)
                    result[tag.rsplit(':', 1)[1]] = {
                        'config_sha256': hashlib.sha256(configs[tag]).hexdigest(), 'stdout': marker,
                    }
            finally:
                for tag in expected:
                    image_archives.clean(self, session, tag)
        session.record({'multi_image_tar_count': 2, 'gzip_load': True, 'images': result})

    def test_concurrent_ingest(self):
        'DC-041: Concurrent loads sharing layers and canceled transfers preserve atomic image publication and reference counts.'
        session = self.compatibility
        prefix = 'conjet-image-concurrent-' + uuid.uuid4().hex[:12]
        names = [prefix + ':first', prefix + ':second', prefix + ':canceled']
        markers = ['neutral-shared-first', 'neutral-shared-second', 'neutral-shared-canceled']
        with alpine(self, session) as image:
            (_, base_config, layers), = image_archives.records(
                self, image_archives.saved(self, session, image))
            inputs = [image_archives.build_archive({tag: image_archives.variant(base_config, marker)}, layers)
                      for tag, marker in zip(names, markers, strict=True)]
            try:
                with ThreadPoolExecutor(max_workers=2) as pool:
                    pending = [pool.submit(image_archives.load, self, session, payload)
                               for payload in inputs[:2]]
                    for result in pending:
                        result.result(timeout=25)

                owned = session.resources()
                abandoned = session.connection.peer(timeout=5)
                try:
                    abandoned.connect()
                    channel = abandoned.sock
                    target = API + '/images/load?quiet=false'
                    channel.sendall((
                        f'POST {target} HTTP/1.1\r\nHost: localhost\r\n'
                        f'Content-Length: {len(inputs[2])}\r\n'
                        'Content-Type: application/x-tar\r\nConnection: close\r\n\r\n'
                    ).encode())
                    channel.sendall(inputs[2][:65_536])
                    channel.shutdown(socket.SHUT_WR)
                    response = http.client.HTTPResponse(channel)
                    response.begin()
                    with response:
                        self.assertLessEqual(len(response.read(65_537)), 65_536)
                        self.assertIn(response.status, (200, 400, 408, 500))
                finally:
                    abandoned.close()
                self.assertEqual(session.resources(), owned)
                self.assertEqual(session.request('GET', image_archives.image_path(names[2]) + '/json')[0],
                                 404)

                first, second = [image_archives.inspect(self, session, tag) for tag in names[:2]]
                self.assertNotEqual(first['Id'], second['Id'])
                layer_ids = first['RootFS']['Layers']
                self.assertTrue(layer_ids)
                self.assertEqual(second['RootFS']['Layers'], layer_ids)
                image_archives.runnable(self, session, prefix + '-before', names[0], markers[0])
                image_archives.clean(self, session, names[0])
                image_archives.runnable(self, session, prefix + '-after', names[1], markers[1])
            finally:
                for tag in names:
                    image_archives.clean(self, session, tag)
        session.record({'shared_diff_ids': layer_ids, 'concurrent_images': 2,
                        'cancel_preserved_inventory': True, 'remaining_image_runnable': True})

    def test_prune_references(self):
        'DC-042: Prune and replacement reclaim only unused content; referenced image and layer data remain intact.'
        session = self.compatibility
        prefix = 'conjet-image-prune-' + uuid.uuid4().hex[:12]
        scope_label = 'io.conjet.compatibility.prune'
        replacement = prefix + ':moving'
        protected = prefix + ':protected'
        independent = prefix + ':independent'
        archived = {}
        closed = set()

        def prepare(config, layers, tag, marker, label_value):
            variant = json.loads(image_archives.variant(config, marker))
            variant['config']['Labels'] = {scope_label: label_value}
            encoded = json.dumps(variant, sort_keys=True, separators=(',', ':')).encode()
            image_archives.load(self, session, image_archives.build_archive({tag: encoded}, layers))
            detail = image_archives.inspect(self, session, tag)
            archived[marker] = (detail['Id'], next(iter(
                digest for digest in detail.get('RepoDigests') or () if digest.startswith('conjet.local/archive@')
            ), detail['Id']))
            self.assertTrue(detail['RootFS']['Layers'])
            return detail

        def prune(dangling):
            data = {'dangling': [str(dangling).lower()], 'label': [f'{scope_label}={prefix}']}
            target = API + '/images/prune?' + urlencode({'filters': json.dumps(data)})
            status, raw = session.request('POST', target)
            self.assertEqual(status, 200, raw)
            return json.loads(raw)

        def ids():
            return {ident for ident, _, _ in session.resources()['images']}

        with alpine(self, session) as image:
            (_, base_config, layers), = image_archives.records(
                self, image_archives.saved(self, session, image))
            try:
                old = prepare(base_config, layers, replacement, 'archive-old', prefix)
                preserve = prepare(base_config, layers, protected, 'archive-protected', prefix)
                other = prepare(base_config, layers, independent, 'archive-independent', 'other')
                replacement_detail = prepare(base_config, layers, replacement, 'archive-replacement', prefix)
                self.assertNotEqual(old['Id'], replacement_detail['Id'])
                self.assertEqual(image_archives.inspect(self, session, replacement)['Id'],
                                 replacement_detail['Id'])
                self.assertIn(old['Id'], ids())
                self.assertEqual(preserve['RootFS']['Layers'], replacement_detail['RootFS']['Layers'])
                self.assertEqual(other['RootFS']['Layers'], replacement_detail['RootFS']['Layers'])

                with container(self, session, prefix + '-reference', {
                        'Image': protected, 'HostConfig': {'NetworkMode': 'none'},
                }) as (path, _):
                    self.assertEqual(session.request('POST', path + '/start')[0], 204)
                    self.assertEqual(session.request('POST', path + '/wait?condition=not-running')[0], 200)
                    report = prune(True)
                    self.assertTrue(report['ImagesDeleted'])
                    self.assertGreater(report['SpaceReclaimed'], 0)
                    self.assertNotIn(old['Id'], ids())
                    closed.add(old['Id'])
                    for detail in (preserve, other, replacement_detail):
                        self.assertIn(detail['Id'], ids())
                    image_archives.runnable(self, session, prefix + '-replacement', replacement,
                                            'archive-replacement')

                    report = prune(False)
                    self.assertTrue(report['ImagesDeleted'])
                    self.assertGreater(report['SpaceReclaimed'], 0)
                    self.assertNotIn(replacement_detail['Id'], ids())
                    closed.add(replacement_detail['Id'])
                    self.assertEqual(session.request('GET', image_archives.image_path(replacement) + '/json')[0],
                                     404)
                    self.assertIn(preserve['Id'], ids())
                    self.assertIn(other['Id'], ids())
                    self.assertEqual(session.request('POST', path + '/start')[0], 204)
                    status, raw = session.request('POST', path + '/wait?condition=not-running')
                    self.assertEqual(status, 200, raw)
                    self.assertEqual(json.loads(raw)['StatusCode'], 0)
                    status, raw = session.request('GET', path + '/logs?stdout=true&stderr=true')
                    self.assertEqual(status, 200, raw)
                    stdout, stderr = demultiplex(self, raw)
                    self.assertEqual(stderr, b'')
                    self.assertEqual(stdout.splitlines()[-1], b'archive-protected')
                image_archives.runnable(self, session, prefix + '-independent', independent,
                                        'archive-independent')
            finally:
                for tag in (replacement, protected, independent):
                    image_archives.clean(self, session, tag)
                for ident, reference in archived.values():
                    if ident not in closed and ident in ids():
                        status, raw = session.request('DELETE', image_archives.image_path(reference))
                        self.assertIn(status, (200, 404), raw)
        session.record({'dangling_reclaimed': True, 'unreferenced_tag_reclaimed': True,
                        'stopped_container_restarted': True, 'shared_layer_runnable': True,
                        'independent_label_retained': True})
