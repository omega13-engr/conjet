"""Prove that an authenticated immutable pull becomes a named image record."""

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
    def test_digest_record_time_and_pull_identity(self):
        session = self.compatibility
        scope = 'io.conjet.compatibility.scope'
        marker = uuid4().hex
        source, layers = tls_fixture_image()
        config = json.loads(source)
        config['created'] = '2000-01-01T00:00:00Z'
        config['config']['Labels'] = {scope: marker}
        configuration = json.dumps(config, separators=(',', ':')).encode()

        def daemon_time():
            status, raw = session.request('GET', API + '/info')
            self.assertEqual(status, 200)
            return json.loads(raw)['SystemTime']

        def list_images(version='1.57', cutoff=None, **options):
            filters = {'label': [f'{scope}={marker}']}
            if cutoff is not None:
                filters['until'] = [cutoff]
            query = urlencode(dict(options, filters=json.dumps(filters)))
            status, raw = session.request('GET', f'/v{version}/images/json?' + query)
            self.assertEqual(status, 200)
            return json.loads(raw)

        with session.tls_registry_witness((configuration, layers), auth=True) as registry:
            repository = registry.authority + '/fixture/token'
            immutable = repository + '@' + registry.manifest_digest
            query = urlencode({'fromImage': repository, 'tag': registry.manifest_digest})
            credentials = urlsafe_b64encode(json.dumps({
                'username': registry.username, 'password': registry.valid_password,
                'serveraddress': registry.authority,
            }).encode()).decode()

            def pull():
                with closing(session.connection.peer(timeout=5)) as peer:
                    peer.request('POST', API + '/images/create?' + query,
                                 headers={'X-Registry-Auth': credentials})
                    with peer.getresponse() as response:
                        self.assertEqual(response.status, 200, 'authenticated digest pull failed')
                        payload = response.read(1024 * 1024 + 1)
                self.assertLessEqual(len(payload), 1024 * 1024)
                self.assertFalse(any('error' in json.loads(line) for line in payload.splitlines()),
                                 'authenticated digest pull returned an error')

            before = daemon_time()
            try:
                pull()
                after = daemon_time()
                self.assertEqual(list_images(cutoff=before), [])
                first, = list_images(version='1.44', cutoff=after)
                self.assertEqual(first['RepoDigests'], [immutable])

                pull()
                row, = list_images(cutoff=after, manifests='1', identity='1')
                self.assertEqual(row['Id'], first['Id'])
                self.assertEqual(row['RepoDigests'], [immutable])
                image, = row['Manifests']
                origin_repository = registry.authority.rsplit(':', 1)[0] + '/fixture/token'
                self.assertEqual(image['ImageData']['Identity']['Pull'], [{'Repository': origin_repository}])
                ordinary, = list_images(manifests='1')
                self.assertNotIn('Identity', ordinary['Manifests'][0]['ImageData'])
            finally:
                path = image_archives.image_path(immutable)
                status, _ = session.request('DELETE', path)
                self.assertIn(status, (200, 404))
            self.assertEqual(session.request('GET', path + '/json')[0], 404)
            self.assertEqual(list_images(), [])
        session.record({'engine_api_version': '1.57', 'stable_digest_clock': True, 'verified_pull_repository': True,
                        'local_digest_removed': True, 'identity_is_opt_in': True})
