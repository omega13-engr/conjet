"""Compare identities for a multi-platform index and its selected manifest."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from registry_push_fixture import digest
from support import API
from test_registry_login import tls_fixture_image

INDEX = 'application/vnd.oci.image.index.v1+json'
MANIFEST = 'application/vnd.oci.image.manifest.v1+json'
CONFIG = 'application/vnd.oci.image.config.v1+json'
LAYER = 'application/vnd.oci.image.layer.v1.tar+gzip'


def encoded(document):
    return json.dumps(document, separators=(',', ':')).encode()


def descriptor(payload, media_type):
    return {'digest': digest(payload), 'size': len(payload), 'mediaType': media_type}


class CompatibilityTests(unittest.TestCase):
    def test_index_identity_and_partial_platform_inventory(self):
        session = self.compatibility
        label = 'io.conjet.compatibility.scope'
        scope = uuid4().hex
        configuration, layers = tls_fixture_image()
        blobs = {digest(layer): layer for layer in layers}
        manifests = {}
        children = {}
        for architecture in ('amd64', 'arm64'):
            model = json.loads(configuration)
            model['architecture'] = architecture
            model['config']['Labels'] = {label: scope}
            config = encoded(model)
            blobs[digest(config)] = config
            child = encoded({'schemaVersion': 2, 'mediaType': MANIFEST, 'config': descriptor(config, CONFIG),
                             'layers': [descriptor(layer, LAYER) for layer in layers]})
            manifests[digest(child)] = (child, MANIFEST)
            platform = {'os': 'linux', 'architecture': architecture}
            if architecture == 'arm64':
                platform['variant'] = 'v8'
            children[architecture] = dict(descriptor(child, MANIFEST), platform=platform)
        index = encoded({'schemaVersion': 2, 'mediaType': INDEX, 'manifests': list(children.values())})
        target = descriptor(index, INDEX)
        manifests[target['digest']] = (index, INDEX)
        arm = children['arm64']['digest']

        def rows(*, detailed, shared=False):
            filters = json.dumps({'label': [f'{label}={scope}']})
            query = urlencode({'filters': filters, 'manifests': '1' if detailed else '0',
                               'shared-size': '1' if shared else '0'})
            status, raw = session.request('GET', '/v1.57/images/json?' + query)
            self.assertEqual(status, 200, raw)
            return json.loads(raw)

        with session.tls_registry_witness((manifests, blobs), auth=True) as registry:
            repository = registry.authority + '/' + registry.repository
            index_ref = repository + '@' + target['digest']
            child_ref = repository + '@' + arm

            def pull(selected):
                query = urlencode({'fromImage': repository, 'tag': selected, 'platform': 'linux/arm64'})
                status, raw = session.request('POST', API + '/images/create?' + query)
                self.assertEqual(status, 200, raw)
                self.assertFalse(any('error' in json.loads(line) for line in raw.splitlines()), raw)

            try:
                pull(target['digest'])
                summary, = rows(detailed=False)
                self.assertEqual(summary['Id'], target['digest'])
                self.assertEqual(summary['RepoDigests'], [index_ref])
                self.assertEqual(summary['Descriptor'], target)
                self.assertNotIn('Manifests', summary)
                item, = rows(detailed=True)
                descriptors = {child['ID']: child for child in item['Manifests']}
                self.assertEqual(set(descriptors), {child['digest'] for child in children.values()})
                for platform, value in children.items():
                    child = descriptors[value['digest']]
                    self.assertEqual(child['Descriptor'], value)
                    self.assertIs(child['Available'], platform == 'arm64')
                    if platform == 'arm64':
                        self.assertEqual(child['Kind'], 'image')
                        self.assertGreater(child['Size']['Content'], 0)
                        self.assertEqual(item['Size'], child['Size']['Total'])
                    else:
                        self.assertEqual(child['Size'], {'Content': 0, 'Total': 0})

                pull(arm)
                separate = {row['Descriptor']['digest']: row for row in rows(detailed=True, shared=True)}
                self.assertEqual(set(separate), {target['digest'], arm})
                self.assertEqual(separate[target['digest']]['RepoDigests'], [index_ref])
                self.assertEqual(separate[arm]['RepoDigests'], [child_ref])
                self.assertEqual([child['ID'] for child in separate[arm]['Manifests']], [arm])
                for row in separate.values():
                    self.assertEqual(row['SharedSize'], row['Size'])
            finally:
                for name in (index_ref, child_ref, 'conjet.local/archive@' + arm):
                    status, _ = session.request('DELETE', image_archives.image_path(name))
                    self.assertIn(status, (200, 404))
        session.record({'engine_api_version': '1.57', 'index_descriptor': True, 'partial_platform_inventory': True,
                        'same_content_separate_named_targets': True, 'shared_package_size': True})
