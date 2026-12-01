"""Verify that a short image ID is resolved once, even across restarts."""

import io
import json
import tarfile
import unittest
from uuid import uuid4

import image_archives
from support import API, container
from test_image_index_identity import archive_with_colliding_indexes
from test_registry_index_summary import encoded


def archive_for_target(payload, target):
    result = io.BytesIO()
    with (tarfile.open(fileobj=io.BytesIO(payload)) as source,
          tarfile.open(fileobj=result, mode='w', format=tarfile.USTAR_FORMAT) as archive):
        for entry in source:
            data = source.extractfile(entry).read()
            if entry.name == 'index.json':
                index = json.loads(data)
                descriptor, = (item for item in index['manifests'] if item['digest'] == target)
                index['manifests'] = [descriptor]
                data = encoded(index)
                entry.size = len(data)
            archive.addfile(entry, io.BytesIO(data))
    return result.getvalue()


class CompatibilityTests(unittest.TestCase):
    def test_short_index_id_stays_pinned_after_restart(self):
        session = self.compatibility
        name = 'conjet-index-restart-' + uuid4().hex[:12]
        archive, (original, sibling, _), (leaf, _), prefix = archive_with_colliding_indexes(name + ':unused')
        config = {'Image': prefix, 'Cmd': ['/bin/true'], 'HostConfig': {'NetworkMode': 'none'}}

        def inspect(path, container_id):
            status, raw = session.request('GET', path + '/json')
            self.assertEqual(status, 200, raw)
            detail = json.loads(raw)
            self.assertEqual(detail['Id'], container_id)
            self.assertEqual(detail['Image'], original)
            self.assertEqual(detail['Config']['Image'], prefix)
            self.assertEqual(detail['State']['Status'], 'created')
            return detail['Created']

        def verify_ambiguous():
            status, raw = session.request('GET', image_archives.image_path(prefix) + '/json')
            self.assertEqual(status, 404, raw)
            self.assertIn('ambiguous', json.loads(raw)['message'])
            self.assertEqual(image_archives.inspect(self, session, sibling)['Id'], sibling)

        try:
            image_archives.load(self, session, archive_for_target(archive, original))
            with container(self, session, name, config) as (path, container_id):
                created = inspect(path, container_id)
                image_archives.load(self, session, archive_for_target(archive, sibling))
                verify_ambiguous()
                session.restart_engine()
                self.assertEqual(inspect(path, container_id), created)
                verify_ambiguous()
                status, raw = session.request('GET', API + '/containers/json?all=1')
                self.assertEqual(status, 200, raw)
                row, = (item for item in json.loads(raw) if item['Id'] == container_id)
                self.assertEqual(row['ImageID'], original)
                status, raw = session.request('DELETE', image_archives.image_path(original))
                self.assertEqual(status, 409, raw)
                self.assertIn('container', json.loads(raw)['message'])
        finally:
            for image in (original, sibling, leaf):
                status, raw = session.request('DELETE', image_archives.image_path(image))
                self.assertIn(status, (200, 404), raw)
        session.record({'engine_api_version': '1.44', 'short_id_became_ambiguous': True,
                        'container_index_id_preserved_on_restart': True,
                        'requested_short_id_preserved_on_restart': True,
                        'index_delete_conflicts_after_restart': True})
