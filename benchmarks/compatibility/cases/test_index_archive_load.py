"""Load an OCI archive with a partial index and round-trip the original identity."""

import gzip
import io
import json
import tarfile
import unittest
from uuid import uuid4

import image_archives
from test_registry_index_summary import CONFIG, INDEX, LAYER, MANIFEST, descriptor, encoded
from test_registry_login import tls_fixture_image


def blob_path(content_digest):
    algorithm, value = content_digest.split(':', 1)
    return f'blobs/{algorithm}/{value}'


class CompatibilityTests(unittest.TestCase):
    def test_load_preserves_partial_index_through_save(self):
        session = self.compatibility
        repository = 'conjet-index-load-' + uuid4().hex[:12]
        tags = [repository + ':one', repository + ':two']
        config, layers = tls_fixture_image()
        layer_descriptors = [descriptor(layer, LAYER) for layer in layers]
        blobs = {blob_path(entry['digest']): payload
                 for payload, entry in zip(layers, layer_descriptors, strict=True)}
        children = []
        for arch in ('arm64', 'amd64'):
            model = json.loads(config)
            model.update(architecture=arch, history=[{'created_by': 'archive ' + arch}])
            configuration = encoded(model)
            manifest = encoded({'schemaVersion': 2, 'mediaType': MANIFEST,
                                'config': descriptor(configuration, CONFIG),
                                'layers': layer_descriptors})
            entry = dict(descriptor(manifest, MANIFEST), platform={'os': 'linux', 'architecture': arch})
            children.append(entry)
            if arch == 'arm64':
                blobs[blob_path(descriptor(configuration, CONFIG)['digest'])] = configuration
                blobs[blob_path(entry['digest'])] = manifest
        index = encoded({'schemaVersion': 2, 'mediaType': INDEX, 'manifests': children})
        target = descriptor(index, INDEX)
        blobs[blob_path(target['digest'])] = index
        named = [dict(target, annotations={'io.containerd.image.name': 'docker.io/library/' + tag,
                                          'org.opencontainers.image.ref.name': tag.rsplit(':', 1)[1]})
                 for tag in tags]
        payload = io.BytesIO()
        with tarfile.open(fileobj=payload, mode='w', format=tarfile.USTAR_FORMAT) as archive:
            members = {'oci-layout': encoded({'imageLayoutVersion': '1.0.0'}),
                       'index.json': encoded({'schemaVersion': 2, 'manifests': named}), **blobs}
            for name, data in members.items():
                item = tarfile.TarInfo(name)
                item.size = len(data)
                archive.addfile(item, io.BytesIO(data))

        def history():
            for tag in tags:
                status, raw = session.request('GET', image_archives.image_path(tag) + '/history')
                self.assertEqual(status, 200, raw)
                row, = json.loads(raw)
                self.assertEqual(row['Id'], target['digest'])
                self.assertEqual(row['CreatedBy'], 'archive arm64')
                self.assertEqual(set(row['Tags']), set(tags))

        def remove_tags():
            for tag in tags:
                status, raw = session.request('DELETE', image_archives.image_path(tag))
                self.assertIn(status, (200, 404), raw)

        try:
            image_archives.load(self, session, gzip.compress(payload.getvalue(), mtime=0))
            history()
            saved = image_archives.saved(self, session, *tags)
            with tarfile.open(fileobj=io.BytesIO(saved)) as archive:
                for name, data in blobs.items():
                    self.assertEqual(archive.extractfile(name).read(), data)
                self.assertNotIn(blob_path(children[1]['digest']), archive.getnames())
            remove_tags()
            for tag in tags:
                self.assertEqual(session.request('GET', image_archives.image_path(tag) + '/json')[0], 404)
            image_archives.load(self, session, saved)
            history()
        finally:
            remove_tags()
            for content_digest in (target['digest'], children[0]['digest']):
                status, raw = session.request('DELETE', image_archives.image_path(
                    'conjet.local/archive@' + content_digest))
                self.assertIn(status, (200, 404), raw)
        session.record({'engine_api_version': '1.44', 'gzip_oci_only_load': True,
                        'retained_index_and_blobs': True, 'aliases_restored': True,
                        'docker_save_load_round_trip': True})
