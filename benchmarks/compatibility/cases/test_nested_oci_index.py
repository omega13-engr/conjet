"""Verify a nested OCI image index survives Docker archive operations."""

import io
import json
import tarfile
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from test_image_platforms import indexed_archive
from test_index_archive_load import blob_path
from test_registry_index_summary import INDEX, descriptor, encoded


def nested_archive(tag):
    raw, inner, arm, amd = indexed_archive(tag)
    with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
        members = {entry.name: archive.extractfile(entry).read() for entry in archive}
    nested = descriptor(members[blob_path(inner)], INDEX)
    index = encoded({'schemaVersion': 2, 'mediaType': INDEX, 'manifests': [nested]})
    root = descriptor(index, INDEX)
    members[blob_path(root['digest'])] = index
    members['index.json'] = encoded({'schemaVersion': 2, 'manifests': [
        dict(root, annotations={'io.containerd.image.name': 'docker.io/library/' + tag})
    ]})
    result = io.BytesIO()
    with tarfile.open(fileobj=result, mode='w', format=tarfile.USTAR_FORMAT) as archive:
        for name, content in members.items():
            entry = tarfile.TarInfo(name)
            entry.size = len(content)
            archive.addfile(entry, io.BytesIO(content))
    chain = {blob_path(index): members[blob_path(index)] for index in (root['digest'], inner)}
    return result.getvalue(), root['digest'], chain, arm, amd


class CompatibilityTests(unittest.TestCase):
    def test_nested_oci_index_archive_round_trip(self):
        session = self.compatibility
        tag = 'conjet-nested-oci-' + uuid4().hex[:12] + ':test'
        raw, root, chain, arm, amd = nested_archive(tag)

        def remove_image():
            for target in (tag, root, 'conjet.local/archive@' + root):
                status, body = session.request('DELETE', image_archives.image_path(target))
                self.assertIn(status, (200, 404), body)

        def verify_image():
            self.assertEqual(image_archives.inspect(self, session, tag)['Id'], root)
            status, body = session.request('GET', image_archives.image_path(tag) + '/history')
            self.assertEqual(status, 200, body)
            row, = json.loads(body)
            self.assertEqual((row['Id'], row['CreatedBy']), (root, 'archive arm64'))
            query = urlencode({'manifests': 1, 'filters': json.dumps({'reference': [tag]})})
            status, body = session.request('GET', '/v1.57/images/json?' + query)
            self.assertEqual(status, 200, body)
            row, = json.loads(body)
            self.assertEqual(row['Id'], root)
            self.assertEqual({child['ID']: child['Available'] for child in row['Manifests']},
                             {arm: True, amd: False})

        try:
            image_archives.load(self, session, raw)
            verify_image()
            saved = image_archives.saved(self, session, tag)
            (record, config, _), = image_archives.records(self, saved)
            self.assertEqual(record['RepoTags'], [tag])
            self.assertEqual(json.loads(config)['architecture'], 'arm64')
            with tarfile.open(fileobj=io.BytesIO(saved)) as archive:
                layout = json.load(archive.extractfile('index.json'))
                self.assertEqual([entry['digest'] for entry in layout['manifests']], [root])
                for name, content in chain.items():
                    self.assertEqual(archive.extractfile(name).read(), content)
                self.assertIn(blob_path(arm), archive.getnames())
                self.assertNotIn(blob_path(amd), archive.getnames())
            remove_image()
            self.assertEqual(session.request('GET', image_archives.image_path(root) + '/json')[0], 404)
            image_archives.load(self, session, saved)
            verify_image()
        finally:
            remove_image()
        session.record({'engine_api_version': '1.57', 'nested_index_identity': True,
                        'descendant_manifest_summaries': True, 'nested_index_archive_round_trip': True})
