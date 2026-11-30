"""Exercise container image identity and deletion of two indexes sharing a leaf."""

import io
import json
import tarfile
import unittest
from uuid import uuid4

import image_archives
from support import container
from test_image_platforms import indexed_archive
from test_index_archive_load import blob_path
from test_registry_index_summary import INDEX, descriptor, encoded


def archive_with_shared_indexes(tag):
    base, original, leaf, _ = indexed_archive(tag)
    with tarfile.open(fileobj=io.BytesIO(base)) as archive:
        members = {entry.name: archive.extractfile(entry).read() for entry in archive}
    contents = json.loads(members[blob_path(original)])
    contents['annotations'] = {'org.opencontainers.image.description': 'same arm64 content'}
    sibling_bytes = encoded(contents)
    sibling = descriptor(sibling_bytes, INDEX)
    members[blob_path(sibling['digest'])] = sibling_bytes
    top = json.loads(members['index.json'])
    target, = top['manifests']
    target.pop('annotations')
    top['manifests'].append(sibling)
    members['index.json'] = encoded(top)
    payload = io.BytesIO()
    with tarfile.open(fileobj=payload, mode='w', format=tarfile.USTAR_FORMAT) as archive:
        for name, data in members.items():
            entry = tarfile.TarInfo(name)
            entry.size = len(data)
            archive.addfile(entry, io.BytesIO(data))
    return payload.getvalue(), original, sibling['digest'], leaf


class CompatibilityTests(unittest.TestCase):
    def test_container_and_shared_image_removal_by_id(self):
        session = self.compatibility
        name = 'conjet-img-id-life-' + uuid4().hex[:12]
        archive, unused, image, leaf = archive_with_shared_indexes(name + ':unused')
        short = image.split(':', 1)[1][:12]

        def remove(reference, expected):
            status, raw = session.request('DELETE', image_archives.image_path(reference))
            self.assertEqual(status, expected, raw)
            return json.loads(raw)

        def missing(reference):
            status, raw = session.request('GET', image_archives.image_path(reference) + '/json')
            self.assertEqual(status, 404, raw)

        try:
            image_archives.load(self, session, archive)
            with container(self, session, name, {
                    'Image': short, 'Cmd': ['/bin/true'], 'HostConfig': {'NetworkMode': 'none'},
            }) as (path, container_id):
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                detail = json.loads(raw)
                self.assertEqual(detail['Id'], container_id)
                self.assertEqual(detail['Image'], image)
                self.assertEqual(detail['Config']['Image'], short)
                self.assertEqual(detail['State']['Status'], 'created')

                self.assertIn({'Deleted': unused}, remove(unused, 200))
                missing(unused)
                self.assertEqual(image_archives.inspect(self, session, short)['Id'], image)
                self.assertIn('container', remove(short, 409)['message'])
            self.assertIn({'Deleted': image}, remove('sha256:' + short, 200))
            missing(image)
            missing(leaf)
            remove(image, 404)
        finally:
            for content in (unused, image, leaf):
                status, raw = session.request('DELETE', image_archives.image_path(
                    'conjet.local/archive@' + content))
                self.assertIn(status, (200, 404), raw)
        session.record({'engine_api_version': '1.44', 'created_by_short_index_id': True,
                        'inspect_index_id': True, 'independent_shared_index_removed': True,
                        'referenced_index_delete_conflict': True, 'final_target_removed': True})
