"""Check manifest-based container counts and ambiguous time-filter anchors."""

import io
import json
import tarfile
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import API, container
from test_image_platforms import indexed_archive
from test_index_archive_load import blob_path
from test_registry_index_summary import INDEX, MANIFEST, descriptor, encoded


def archive_with_colliding_indexes(tag):
    base, original, leaf, _ = indexed_archive(tag)
    with tarfile.open(fileobj=io.BytesIO(base)) as archive:
        members = {entry.name: archive.extractfile(entry).read() for entry in archive}
    parent = json.loads(members.pop(blob_path(original)))
    candidates = {}
    for serial in range(65537):
        parent['annotations'] = {'org.opencontainers.image.description': str(serial)}
        data = encoded(parent)
        index = descriptor(data, INDEX)
        prefix = index['digest'].split(':')[1][:4]
        if prefix in candidates:
            pairs = [candidates[prefix], (index, data)]
            break
        candidates[prefix] = (index, data)
    else:
        raise AssertionError('fixture did not produce a four-character collision')

    manifest = json.loads(members[blob_path(leaf)])
    manifest['annotations'] = {'org.opencontainers.image.description': 'separate manifest'}
    data = encoded(manifest)
    alternative = descriptor(data, MANIFEST)
    members[blob_path(alternative['digest'])] = data
    alternative['platform'] = {'os': 'linux', 'architecture': 'arm64'}
    parent['manifests'][0] = alternative
    data = encoded(parent)
    pairs.append((descriptor(data, INDEX), data))
    for index, data in pairs:
        members[blob_path(index['digest'])] = data
    members['index.json'] = encoded({'schemaVersion': 2, 'manifests': [index for index, _ in pairs]})

    payload = io.BytesIO()
    with tarfile.open(fileobj=payload, mode='w', format=tarfile.USTAR_FORMAT) as archive:
        for name, data in members.items():
            item = tarfile.TarInfo(name)
            item.size = len(data)
            archive.addfile(item, io.BytesIO(data))
    return payload.getvalue(), [index['digest'] for index, _ in pairs], [leaf, alternative['digest']], prefix


class CompatibilityTests(unittest.TestCase):
    def test_counts_and_time_filters_respect_image_identity(self):
        session = self.compatibility
        name = 'conjet-index-identity-' + uuid4().hex[:12]
        payload, indexes, leaves, prefix = archive_with_colliding_indexes(name + ':unused')
        try:
            image_archives.load(self, session, payload)
            with container(self, session, name, {
                    'Image': indexes[0], 'Cmd': ['/bin/true'], 'HostConfig': {'NetworkMode': 'none'},
            }) as (_, container_id):
                with self.subTest('manifest counts'):
                    status, raw = session.request('GET', '/v1.57/images/json?all=1&manifests=1')
                    self.assertEqual(status, 200, raw)
                    rows = {row['Id']: row for row in json.loads(raw)}
                    for index, leaf, count in zip(indexes, [leaves[0], *leaves], (1, 1, 0), strict=True):
                        row = rows[index]
                        self.assertEqual(row['Containers'], count, index)
                        selected, = [child for child in row['Manifests'] if child['ID'] == leaf]
                        self.assertEqual(selected['ImageData'].get('Containers') or [], [container_id] if count else [])

                for key in ('before', 'since'):
                    with self.subTest(filter=key):
                        def listing(anchor):
                            query = urlencode({'filters': json.dumps({key: [anchor]})})
                            return session.request('GET', API + '/images/json?' + query)
                        status, raw = listing(prefix)
                        self.assertEqual(status, 404, raw)
                        self.assertIn('ambiguous', json.loads(raw)['message'])
                        for index in indexes[:2]:
                            status, raw = listing(index)
                            self.assertEqual(status, 200, raw)
        finally:
            for image in [*indexes, *leaves]:
                status, raw = session.request('DELETE', image_archives.image_path(image))
                self.assertIn(status, (200, 404), raw)
        session.record({'engine_api_version': '1.57', 'manifest_container_attribution': True,
                        'shared_manifest_counts': True, 'legacy_time_filter_ambiguity': True})
