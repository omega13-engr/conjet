"""Verify a qualified digest affects only its repository and target."""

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
    def test_force_delete_qualified_digest_scopes_aliases(self):
        session = self.compatibility
        marker = 'conjet-force-digest-' + uuid4().hex[:12]
        configuration, layers = tls_fixture_image()
        keeper = marker + ':keeper'
        with session.tls_registry_witness((configuration, layers), auth=True) as registry:
            repository = registry.authority + '/fixture/token'
            immutable = repository + '@' + registry.manifest_digest
            digest_path = image_archives.image_path(immutable)
            local_content = 'conjet.local/archive@' + registry.manifest_digest
            aliases = [repository + ':first', repository + ':second']
            unrelated = repository + ':different-target'
            unrelated_id = None

            def pull():
                query = urlencode({'fromImage': repository, 'tag': registry.manifest_digest})
                credentials = urlsafe_b64encode(json.dumps({
                    'username': registry.username, 'password': registry.valid_password,
                    'serveraddress': registry.authority,
                }).encode()).decode()
                with closing(session.connection.peer(timeout=5)) as peer:
                    peer.request('POST', API + '/images/create?' + query,
                                 headers={'X-Registry-Auth': credentials})
                    with peer.getresponse() as response:
                        self.assertEqual(response.status, 200)
                        payload = response.read(1024 * 1024 + 1)
                self.assertLessEqual(len(payload), 1024 * 1024)
                self.assertFalse(any('error' in json.loads(line) for line in payload.splitlines()),
                                 'authenticated digest pull returned an error')

            def delete(reference, force=False):
                status, raw = session.request('DELETE', image_archives.image_path(reference) +
                                              ('?force=true&noprune=true' if force else ''))
                self.assertEqual(status, 200, raw)
                return json.loads(raw)

            def missing(reference):
                status, raw = session.request('GET', image_archives.image_path(reference) + '/json')
                self.assertEqual(status, 404, raw)

            try:
                pull()
                identity = image_archives.inspect(self, session, immutable)['Id']
                for tag in (*aliases, keeper):
                    repo, version = tag.rsplit(':', 1)
                    status, raw = session.request('POST', digest_path + '/tag?' +
                                                  urlencode({'repo': repo, 'tag': version}))
                    self.assertEqual(status, 201, raw)
                alternative = image_archives.variant(configuration, marker)
                image_archives.load(self, session, image_archives.build_archive({unrelated: alternative}, layers))
                unrelated_id = image_archives.inspect(self, session, unrelated)['Id']
                self.assertNotEqual(unrelated_id, identity)

                self.assertCountEqual(delete(immutable, force=True),
                                      [{'Untagged': name} for name in (immutable, *aliases)])
                for name in (immutable, *aliases):
                    missing(name)
                self.assertEqual(image_archives.inspect(self, session, keeper)['Id'], identity)
                self.assertEqual(image_archives.inspect(self, session, unrelated)['Id'], unrelated_id)
                (_, exported, _), = image_archives.records(self, image_archives.saved(self, session, keeper))
                self.assertEqual(json.loads(exported)['architecture'], 'arm64')

                pull()
                delete(keeper)
                self.assertCountEqual(delete(immutable, force=True),
                                      [{'Untagged': immutable}, {'Deleted': registry.manifest_digest}])
                missing(immutable)
                self.assertEqual(image_archives.inspect(self, session, unrelated)['Id'], unrelated_id)
            finally:
                for name in (immutable, *aliases, keeper, unrelated, unrelated_id, local_content):
                    if name is not None:
                        status, raw = session.request('DELETE', image_archives.image_path(name))
                        self.assertIn(status, (200, 404), raw)

        session.record({'engine_api_version': '1.44', 'same_repository_aliases_removed': True,
                        'other_repository_content_retained': True, 'different_target_retained': True,
                        'final_digest_removes_image_by_target': True})
