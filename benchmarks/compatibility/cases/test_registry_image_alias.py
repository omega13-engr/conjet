"""Check persistent digest identity and removal while another tag owns the image."""

from base64 import urlsafe_b64encode
from contextlib import closing
import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import API
from test_registry_login import tls_fixture_image


class CompatibilityTests(unittest.TestCase):
    def test_restart_and_remove_digest_without_losing_another_tag(self):
        session = self.compatibility
        scope = 'io.conjet.compatibility.scope'
        alias_repo = 'conjet-digest-keeper-' + uuid4().hex[:12]
        keeper = alias_repo + ':local'
        source, layers = tls_fixture_image()
        config = json.loads(source)
        config['config']['Labels'] = {scope: alias_repo}
        configuration = json.dumps(config, separators=(',', ':')).encode()

        def listing(**filters):
            filters['label'] = [f'{scope}={alias_repo}']
            query = urlencode({'filters': json.dumps(filters), 'manifests': '1', 'identity': '1'})
            status, raw = session.request('GET', '/v1.57/images/json?' + query)
            self.assertEqual(status, 200)
            return json.loads(raw)

        with session.tls_registry_witness((configuration, layers), auth=True) as registry:
            repository = registry.authority + '/fixture/token'
            immutable = repository + '@' + registry.manifest_digest
            digest_path = image_archives.image_path(immutable)
            keeper_path = image_archives.image_path(keeper)
            query = urlencode({'fromImage': repository, 'tag': registry.manifest_digest})
            credentials = urlsafe_b64encode(json.dumps({
                'username': registry.username, 'password': registry.valid_password,
                'serveraddress': registry.authority,
            }).encode()).decode()
            archived = 'conjet.local/archive@' + registry.manifest_digest
            try:
                with closing(session.connection.peer(timeout=5)) as peer:
                    peer.request('POST', API + '/images/create?' + query,
                                 headers={'X-Registry-Auth': credentials})
                    with peer.getresponse() as response:
                        self.assertEqual(response.status, 200)
                        payload = response.read(1024 * 1024 + 1)
                self.assertLessEqual(len(payload), 1024 * 1024)
                self.assertFalse(any('error' in json.loads(line) for line in payload.splitlines()),
                                 'authenticated digest pull returned an error')
                identity = image_archives.inspect(self, session, immutable)['Id']
                status, raw = session.request('GET', API + '/info')
                self.assertEqual(status, 200)
                after_pull = json.loads(raw)['SystemTime']
                tag_query = urlencode({'repo': alias_repo, 'tag': 'local'})
                self.assertEqual(session.request('POST', digest_path + '/tag?' + tag_query)[0], 201)

                session.restart_engine()
                self.assertEqual(image_archives.inspect(self, session, immutable)['Id'], identity)
                self.assertEqual(image_archives.inspect(self, session, keeper)['Id'], identity)
                row, = listing(until=[after_pull])
                self.assertEqual(row['RepoDigests'], [immutable])
                self.assertNotIn(keeper, row['RepoTags'])
                origin = registry.authority.rsplit(':', 1)[0] + '/fixture/token'
                self.assertEqual(row['Manifests'][0]['ImageData']['Identity']['Pull'], [{'Repository': origin}])

                status, raw = session.request('DELETE', digest_path)
                self.assertEqual(status, 200)
                self.assertEqual(json.loads(raw), [{'Untagged': immutable}])
                self.assertEqual(session.request('GET', digest_path + '/json')[0], 404)
                self.assertEqual(listing(reference=[repository]), [])
                self.assertEqual(image_archives.inspect(self, session, keeper)['Id'], identity)
                (_, retained_config, _), = image_archives.records(self, image_archives.saved(self, session, keeper))
                self.assertEqual(json.loads(retained_config)['config']['Labels'], {scope: alias_repo})
            finally:
                for path in (keeper_path, digest_path, image_archives.image_path(archived)):
                    status, _ = session.request('DELETE', path)
                    self.assertIn(status, (200, 404))
        session.record({'engine_api_version': '1.57', 'post_pull_restart': True, 'digest_clock_retained': True,
                        'pull_identity_retained': True, 'removed_digest_absent': True, 'remaining_tag_readable': True})
