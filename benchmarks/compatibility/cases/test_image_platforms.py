"""Compare explicit platform selection for indexed image operations."""

import io
import json
import tarfile
import unittest
from urllib.parse import quote, urlencode
from uuid import uuid4

import image_archives
from test_index_archive_load import blob_path
from test_registry_index_summary import CONFIG, INDEX, LAYER, MANIFEST, descriptor, encoded
from test_registry_login import tls_fixture_image


def indexed_archive(tag):
    base, layers = tls_fixture_image()
    descriptors = [descriptor(layer, LAYER) for layer in layers]
    members = {blob_path(item['digest']): data for item, data in zip(descriptors, layers, strict=True)}
    children = []
    for arch in ('arm64', 'amd64'):
        config = json.loads(base)
        config.update(architecture=arch, history=[{'created_by': 'archive ' + arch}])
        config = encoded(config)
        config_descriptor = descriptor(config, CONFIG)
        manifest = encoded({'schemaVersion': 2, 'mediaType': MANIFEST,
                            'config': config_descriptor, 'layers': descriptors})
        child = dict(descriptor(manifest, MANIFEST), platform={'os': 'linux', 'architecture': arch})
        children.append(child)
        if arch == 'arm64':
            members[blob_path(config_descriptor['digest'])] = config
            members[blob_path(child['digest'])] = manifest
    index = encoded({'schemaVersion': 2, 'mediaType': INDEX, 'manifests': children})
    root = descriptor(index, INDEX)
    members[blob_path(root['digest'])] = index
    members['oci-layout'] = encoded({'imageLayoutVersion': '1.0.0'})
    members['index.json'] = encoded({'schemaVersion': 2, 'manifests': [
        dict(root, annotations={'io.containerd.image.name': 'docker.io/library/' + tag})
    ]})
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode='w', format=tarfile.USTAR_FORMAT) as archive:
        for name, content in members.items():
            entry = tarfile.TarInfo(name)
            entry.size = len(content)
            archive.addfile(entry, io.BytesIO(content))
    return data.getvalue(), root['digest'], children[0]['digest'], children[1]['digest']


class CompatibilityTests(unittest.TestCase):
    def test_explicit_platforms_for_image_operations(self):
        session = self.compatibility
        tag = 'conjet-platform-' + uuid4().hex[:12] + ':test'
        archive, root, arm, amd = indexed_archive(tag)
        arm64 = json.dumps({'os': 'linux', 'architecture': 'arm64', 'variant': 'v8'})
        amd64 = json.dumps({'os': 'linux', 'architecture': 'amd64'})
        image = '/v1.57/images/' + quote(tag, safe='')
        load = '/v1.57/images/load'
        save = '/v1.57/images/get'

        def route(path, *platforms, names=()):
            return path + '?' + urlencode([('names', value) for value in names] +
                                          [('platform', value) for value in platforms])

        def verify_save(path, expected):
            status, raw = image_archives.transfer(self, session, 'GET', path)
            self.assertEqual(status, 200, raw[:1024])
            (row, config, _), = image_archives.records(self, raw)
            self.assertEqual(row['RepoTags'], [tag])
            self.assertEqual(json.loads(config)['architecture'], 'arm64')
            with tarfile.open(fileobj=io.BytesIO(raw)) as output:
                layout = json.load(output.extractfile('index.json'))
                self.assertEqual([item['digest'] for item in layout['manifests']], [expected])
                self.assertIn(blob_path(arm), output.getnames())
                self.assertNotIn(blob_path(amd), output.getnames())
                self.assertEqual(blob_path(root) in output.getnames(), expected == root)

        try:
            status, raw = image_archives.transfer(self, session, 'POST', route(load, amd64), archive)
            self.assertEqual(status, 200, raw)
            errors = [row['error'] for row in map(json.loads, raw.splitlines()) if row.get('error')]
            self.assertTrue(any('platform' in error and 'linux/amd64' in error for error in errors), raw)
            status, raw = session.request('GET', image_archives.image_path(tag) + '/json')
            self.assertEqual(status, 404, raw)

            status, raw = image_archives.transfer(self, session, 'POST', route(load, arm64), archive)
            self.assertEqual(status, 200, raw)
            rows = [json.loads(line) for line in raw.splitlines()]
            self.assertTrue(any(tag in row.get('stream', '') for row in rows), raw)
            self.assertFalse(any(row.get('error') for row in rows), raw)

            status, raw = session.request('GET', route(image + '/history', arm64))
            self.assertEqual(status, 200, raw)
            row, = json.loads(raw)
            self.assertEqual((row['Id'], row['CreatedBy']), (root, 'archive arm64'))
            for path in (image + '/history', image + '/get'):
                status, raw = session.request('GET', route(path, amd64))
                self.assertEqual(status, 404, raw)
                self.assertIn('linux/amd64', json.loads(raw)['message'])
                status, raw = session.request('GET', route(path, 'linux/arm64'))
                self.assertEqual(status, 400, raw)
            status, raw = image_archives.transfer(self, session, 'POST', route(load, '[]'), archive)
            self.assertEqual(status, 400, raw)
            verify_save(route(image + '/get', arm64), arm)
            verify_save(route(save, arm64, names=(tag,)), arm)
            verify_save(route(save, arm64, amd64, names=(tag,)), root)
            status, raw = image_archives.transfer(self, session, 'POST', route(load, arm64, amd64), archive)
            self.assertEqual(status, 200, raw)
            self.assertTrue(any(row.get('error') for row in map(json.loads, raw.splitlines())), raw)
        finally:
            for ref in (tag, 'conjet.local/archive@' + root, 'conjet.local/archive@' + arm):
                status, raw = session.request('DELETE', image_archives.image_path(ref))
                self.assertIn(status, (200, 404), raw)
        session.record({'engine_api_version': '1.57', 'explicit_platform_history': True,
                        'platform_save_leaf_and_index': True, 'explicit_platform_load': True,
                        'unavailable_and_invalid_platforms': True})
