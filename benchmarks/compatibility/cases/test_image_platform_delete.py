"""Verify platform deletion preserves index metadata and survives restart."""

import json
import unittest
from urllib.parse import quote, urlencode
from uuid import uuid4

import image_archives
from test_image_id_lifecycle import archive_with_shared_indexes


class CompatibilityTests(unittest.TestCase):
    def test_force_delete_platform_keeps_index_metadata(self):
        session = self.compatibility
        name = 'conjet-platform-delete-' + uuid4().hex[:12]
        archive, first, second, arm = archive_with_shared_indexes(name + ':unused')
        tags = [name + ':first', name + ':second']
        root = '/v1.57/images/' + quote(first, safe='')
        arm64 = json.dumps({'os': 'linux', 'architecture': 'arm64'})
        amd64 = json.dumps({'os': 'linux', 'architecture': 'amd64'})
        other = json.dumps({'os': 'linux', 'architecture': 'ppc64le'})

        def delete(*platforms, force=True):
            query = urlencode([('force', int(force)), *[('platforms', p) for p in platforms]])
            status, raw = session.request('DELETE', root + '?' + query)
            return status, json.loads(raw)

        def availability(available):
            status, raw = session.request('GET', '/v1.57/images/json?all=1&manifests=1')
            self.assertEqual(status, 200, raw)
            rows = {row['Id']: row for row in json.loads(raw)}
            for target, tag in zip((first, second), tags, strict=True):
                row = rows[target]
                self.assertEqual(row['RepoTags'], [tag])
                selected, = (item for item in row['Manifests'] if item['ID'] == arm)
                self.assertIs(selected['Available'], available)

        def inspect_missing():
            status, raw = session.request('GET', image_archives.image_path(tags[0]) + '/json')
            if status == 200:
                image = json.loads(raw)
                self.assertEqual(image['Id'], first)
                return status, image.get('Architecture') or ''
            self.assertEqual(status, 404, raw)
            return status, ''

        try:
            image_archives.load(self, session, archive)
            for target, label in zip((first, second), ('first', 'second'), strict=True):
                route = image_archives.image_path(target) + '/tag?' + urlencode({'repo': name, 'tag': label})
                status, raw = session.request('POST', route)
                self.assertEqual(status, 201, raw)
            availability(True)
            status, message = delete(arm64, force=False)
            self.assertEqual(status, 400, message)
            self.assertIn('force', message['message'].lower())
            self.assertEqual(delete('linux/arm64')[0], 400)
            self.assertEqual(delete(other)[0], 404)

            absent_status, absent_body = delete(amd64)
            self.assertIn(absent_status, (200, 404), absent_body)
            if absent_status == 200:
                self.assertIn(absent_body, (None, []))
            availability(True)
            self.assertEqual(delete(arm64), (200, [{'Deleted': arm}]))
            availability(False)
            inspected = inspect_missing()
            session.restart_engine()
            availability(False)
            self.assertEqual(inspect_missing(), inspected)
            image_archives.load(self, session, archive)
            availability(True)
        finally:
            for reference in (*tags, first, second, arm):
                status, raw = session.request('DELETE', image_archives.image_path(reference))
                self.assertIn(status, (200, 404), raw)

        session.record({'engine_api_version': '1.57', 'force_required': True,
                        'unstaged_advertised_platform_status': absent_status,
                        'unstaged_advertised_platform_body': absent_body if absent_status == 200 else None,
                        'shared_manifest_unavailable_across_restart': True,
                        'inspect_without_platform': inspected, 'reload_restores_platform': True})
