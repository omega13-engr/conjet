"""Check verified source metadata independently of image names."""

from base64 import urlsafe_b64encode
from contextlib import closing, contextmanager
import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import API
from test_registry_login import tls_fixture_image


class CompatibilityTests(unittest.TestCase):
    @contextmanager
    def registry_image(self):
        scope = 'io.conjet.compatibility.scope'
        marker = 'conjet-pull-origin-' + uuid4().hex[:12]
        source, layers = tls_fixture_image()
        config = json.loads(source)
        config['config']['Labels'] = {scope: marker}
        configuration = json.dumps(config, separators=(',', ':')).encode()
        with self.compatibility.tls_registry_witness((configuration, layers), auth=True) as registry:
            yield registry, marker, f'{scope}={marker}'

    def pull(self, registry, selector):
        credentials = urlsafe_b64encode(json.dumps({
            'username': registry.username, 'password': registry.valid_password,
            'serveraddress': registry.authority,
        }).encode()).decode()
        query = urlencode({'fromImage': registry.authority + '/fixture/token', 'tag': selector})
        with closing(self.compatibility.connection.peer(timeout=5)) as peer:
            peer.request('POST', API + '/images/create?' + query,
                         headers={'X-Registry-Auth': credentials})
            with peer.getresponse() as response:
                self.assertEqual(response.status, 200, 'authenticated pull failed')
                payload = response.read(1024 * 1024 + 1)
        self.assertLessEqual(len(payload), 1024 * 1024)
        self.assertFalse(any('error' in json.loads(line) for line in payload.splitlines()),
                         'authenticated pull returned an error')

    def listing(self, scope, *, identity=True, **filters):
        filters['label'] = [scope]
        query = urlencode({'filters': json.dumps(filters), 'manifests': '1', 'identity': '1' if identity else '0'})
        status, raw = self.compatibility.request('GET', '/v1.57/images/json?' + query)
        self.assertEqual(status, 200)
        return json.loads(raw)

    def origin(self, row, registry):
        repository = registry.authority.rsplit(':', 1)[0] + '/fixture/token'
        manifest, = row['Manifests']
        self.assertEqual(manifest['ImageData'].get('Identity', {}).get('Pull'), [{'Repository': repository}])

    def clean(self, *names):
        for name in names:
            status, _ = self.compatibility.request('DELETE', image_archives.image_path(name))
            self.assertIn(status, (200, 404))

    def test_pull_origin_outlives_digest_name_and_restart(self):
        session = self.compatibility
        with self.registry_image() as (registry, marker, scope):
            repository = registry.authority + '/fixture/token'
            immutable = repository + '@' + registry.manifest_digest
            keeper = marker + ':keeper'
            archived = 'conjet.local/archive@' + registry.manifest_digest
            digest_path = image_archives.image_path(immutable)
            try:
                self.pull(registry, registry.manifest_digest)
                row, = self.listing(scope)
                self.origin(row, registry)
                tag_query = urlencode({'repo': marker, 'tag': 'keeper'})
                self.assertEqual(session.request('POST', digest_path + '/tag?' + tag_query)[0], 201)
                status, deleted = session.request('DELETE', digest_path)
                self.assertEqual(status, 200)
                self.assertEqual(json.loads(deleted), [{'Untagged': immutable}])

                session.restart_engine()
                self.assertEqual(session.request('GET', digest_path + '/json')[0], 404)
                self.assertEqual(self.listing(scope, reference=[repository]), [])
                kept, = self.listing(scope, reference=[keeper])
                self.assertEqual(kept['Id'], row['Id'])
                self.assertEqual(kept['RepoTags'], [keeper])
                self.origin(kept, registry)
            finally:
                self.clean(keeper, immutable, archived)
        session.record({'engine_api_version': '1.57', 'post_delete_restart': True,
                        'removed_name_absent': True, 'retained_pull_origin': True})

    def test_tagged_pull_has_verified_origin_and_stable_clock(self):
        session = self.compatibility
        with self.registry_image() as (registry, _, scope):
            repository = registry.authority + '/fixture/token'
            tagged = repository + ':local'
            immutable = repository + '@' + registry.manifest_digest
            archived = 'conjet.local/archive@' + registry.manifest_digest
            try:
                self.pull(registry, 'local')
                first, = self.listing(scope, reference=[tagged])
                self.assertEqual(first['RepoTags'], [tagged])
                self.origin(first, registry)
                status, raw = session.request('GET', API + '/info')
                self.assertEqual(status, 200)
                after_first = json.loads(raw)['SystemTime']

                self.pull(registry, 'local')
                again, = self.listing(scope, reference=[tagged], until=[after_first])
                self.assertEqual(again['Id'], first['Id'])
                self.origin(again, registry)
                ordinary, = self.listing(scope, reference=[tagged], identity=False)
                self.assertNotIn('Identity', ordinary['Manifests'][0]['ImageData'])
            finally:
                self.clean(tagged, immutable, archived)
        session.record({'engine_api_version': '1.57', 'tagged_pull_origin': True,
                        'repeat_tag_keeps_clock': True, 'identity_opt_in': True})
