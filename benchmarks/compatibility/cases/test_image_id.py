"""Exercise full and short IDs for an untagged OCI image index."""

import io
import json
import tarfile
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import API
from test_image_platforms import indexed_archive
from test_index_archive_load import blob_path


def untagged(payload):
    output = io.BytesIO()
    with tarfile.open(fileobj=io.BytesIO(payload)) as original, tarfile.open(fileobj=output, mode='w') as archive:
        for entry in original:
            contents = original.extractfile(entry).read()
            if entry.name == 'index.json':
                index = json.loads(contents)
                for target in index['manifests']:
                    del target['annotations']
                contents = json.dumps(index).encode()
                entry.size = len(contents)
            archive.addfile(entry, io.BytesIO(contents))
    return output.getvalue()


class CompatibilityTests(unittest.TestCase):
    def test_untagged_index_lookup_tag_and_save_by_id(self):
        session = self.compatibility
        repository = 'conjet-image-id-' + uuid4().hex[:12]
        tag = repository + ':indexed'
        archive, root, arm, amd = indexed_archive(tag)
        short = root.split(':', 1)[1][:12]

        def inspect(reference, names):
            details = image_archives.inspect(self, session, reference)
            self.assertEqual(details['Id'], root)
            self.assertEqual(details['RepoTags'] or [], names)
            self.assertEqual(details['Architecture'], 'arm64')

        def verify_save(payload, names, *, named):
            (row, _, _), = image_archives.records(self, payload)
            self.assertEqual(row['RepoTags'] or [], names)
            with tarfile.open(fileobj=io.BytesIO(payload)) as output:
                index = json.load(output.extractfile('index.json'))
                target, = index['manifests']
                self.assertEqual(target['digest'], root)
                self.assertEqual('io.containerd.image.name' in target.get('annotations', {}), named)
                self.assertIn(blob_path(arm), output.getnames())
                self.assertNotIn(blob_path(amd), output.getnames())
                if not named:
                    self.assertNotIn('repositories', output.getnames())

        try:
            logs = image_archives.load(self, session, untagged(archive))
            inspect(root, [])
            self.assertTrue(any(f'Loaded image ID: {root}' in row.get('stream', '') for row in logs), logs)
            inspect(short, [])
            inspect('sha256:' + short, [])
            status, raw = session.request('GET', '/v1.57/images/json?all=1')
            self.assertEqual(status, 200, raw)
            images = {row['Id']: row for row in json.loads(raw)}
            self.assertEqual(images[root]['RepoTags'], [])
            self.assertNotIn(arm, images)

            status, raw = session.request('GET', image_archives.image_path(short) + '/history')
            self.assertEqual(status, 200, raw)
            row, = json.loads(raw)
            self.assertEqual((row['Id'], row['CreatedBy']), (root, 'archive arm64'))
            status, raw = session.request('POST', image_archives.image_path('sha256:' + short) +
                                          '/tag?' + urlencode({'repo': repository, 'tag': 'indexed'}))
            self.assertEqual(status, 201, raw)
            inspect(root, [tag])
            inspect(tag, [tag])
            self.assertEqual(session.request('GET', image_archives.image_path('sha256:' + '0' * 64) + '/json')[0], 404)
            self.assertEqual(session.request('GET', image_archives.image_path(arm) + '/json')[0], 404)

            status, payload = image_archives.transfer(self, session, 'GET', image_archives.image_path(short) + '/get')
            self.assertEqual(status, 200, payload[:1024])
            verify_save(payload, [], named=False)
            verify_save(image_archives.saved(self, session, root), [], named=False)
            verify_save(image_archives.saved(self, session, tag), [tag], named=True)
        finally:
            for reference in (tag, 'conjet.local/archive@' + root, 'conjet.local/archive@' + arm):
                status, raw = session.request('DELETE', image_archives.image_path(reference))
                self.assertIn(status, (200, 404), raw)
        session.record({'engine_api_version': '1.44', 'untagged_index_list_api': '1.57',
                        'full_and_short_id': True, 'index_history_and_tag': True, 'save_by_id_without_names': True,
                        'leaf_without_image_record': 'absent'})
