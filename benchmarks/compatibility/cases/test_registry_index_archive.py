"""Exercise legacy history and both save routes for a partially pulled OCI index."""

import io
import json
import tarfile
import unittest
from urllib.parse import urlencode

import image_archives
from registry_push_fixture import digest
from support import API
from test_registry_index_summary import CONFIG, INDEX, LAYER, MANIFEST, descriptor, encoded
from test_registry_login import tls_fixture_image


class CompatibilityTests(unittest.TestCase):
    def test_index_history_and_archive(self):
        session = self.compatibility
        base, layers = tls_fixture_image()
        created = '2020-01-02T03:04:05Z'
        comment = 'selected platform history'
        manifests = {}
        blobs = {digest(layer): layer for layer in layers}
        children = {}
        for architecture in ('amd64', 'arm64'):
            config = json.loads(base)
            config.update(architecture=architecture, created=created, history=[{
                'created': created, 'created_by': 'fixture ' + architecture, 'comment': comment,
            }])
            config = encoded(config)
            blobs[digest(config)] = config
            child = encoded({'schemaVersion': 2, 'mediaType': MANIFEST, 'config': descriptor(config, CONFIG),
                             'layers': [descriptor(layer, LAYER) for layer in layers]})
            platform = {'os': 'linux', 'architecture': architecture}
            if architecture == 'arm64':
                platform['variant'] = 'v8'
            children[architecture] = dict(descriptor(child, MANIFEST), platform=platform)
            manifests[digest(child)] = (child, MANIFEST)
        index = encoded({'schemaVersion': 2, 'mediaType': INDEX, 'manifests': list(children.values())})
        target = descriptor(index, INDEX)
        manifests[target['digest']] = (index, INDEX)
        manifests['indexed'] = (index, INDEX)
        arm = children['arm64']['digest']
        amd = children['amd64']['digest']

        def blob_path(content_digest):
            algorithm, value = content_digest.split(':', 1)
            return f'blobs/{algorithm}/{value}'

        def verify_archive(payload, names):
            (row, configuration, archived_layers), = image_archives.records(self, payload)
            self.assertEqual(sorted(row['RepoTags']), sorted(names))
            self.assertEqual(json.loads(configuration)['history'][0]['created_by'], 'fixture arm64')
            self.assertEqual(archived_layers, layers)
            with tarfile.open(fileobj=io.BytesIO(payload)) as archive:
                self.assertEqual(json.load(archive.extractfile('oci-layout')), {'imageLayoutVersion': '1.0.0'})
                layout = json.load(archive.extractfile('index.json'))
                self.assertEqual({item['digest'] for item in layout['manifests']}, {target['digest']})
                self.assertEqual(archive.extractfile(blob_path(target['digest'])).read(), index)
                self.assertEqual(archive.extractfile(blob_path(arm)).read(), manifests[arm][0])
                self.assertNotIn(blob_path(amd), archive.getnames())

        with session.tls_registry_witness((manifests, blobs), auth=True) as registry:
            repository = registry.authority + '/' + registry.repository
            name = repository + ':indexed'
            alias = repository + ':alias'
            index_ref = repository + '@' + target['digest']
            query = urlencode({'fromImage': repository, 'tag': 'indexed', 'platform': 'linux/arm64'})

            try:
                status, raw = session.request('POST', API + '/images/create?' + query)
                self.assertEqual(status, 200, raw)
                self.assertFalse(any('error' in json.loads(line) for line in raw.splitlines()), raw)
                status, raw = session.request('POST', image_archives.image_path(name) + '/tag?' +
                                              urlencode({'repo': repository, 'tag': 'alias'}))
                self.assertEqual(status, 201, raw)
                status, raw = session.request('GET', image_archives.image_path(name) + '/history')
                self.assertEqual(status, 200, raw)
                history, = json.loads(raw)
                self.assertEqual(history['Id'], target['digest'])
                self.assertEqual(history['CreatedBy'], 'fixture arm64')
                self.assertEqual(history['Created'], 1577934245)
                self.assertEqual(history['Comment'], comment)
                self.assertTrue({name, alias}.issubset(history['Tags']))
                status, payload = image_archives.transfer(
                    self, session, 'GET', image_archives.image_path(name) + '/get')
                self.assertEqual(status, 200, payload[:1024])
                verify_archive(payload, [name])
                verify_archive(image_archives.saved(self, session, name, alias), [name, alias])
            finally:
                for reference in (alias, name, index_ref, 'conjet.local/archive@' + arm):
                    status, _ = session.request('DELETE', image_archives.image_path(reference))
                    self.assertIn(status, (200, 404))
        session.record({'engine_api_version': '1.44', 'selected_platform_history': True,
                        'index_identity': True, 'single_name_oci_and_docker_archive': True,
                        'multiple_name_oci_and_docker_archive': True})
