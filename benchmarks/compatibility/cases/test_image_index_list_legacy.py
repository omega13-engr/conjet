"""Check the legacy list wire contract for independent OCI index targets."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import API
from test_image_id_lifecycle import archive_with_shared_indexes


class CompatibilityTests(unittest.TestCase):
    def test_legacy_index_listing_and_filters(self):
        session = self.compatibility
        repository = 'conjet-index-list-' + uuid4().hex[:12]
        tag = repository + ':selected'
        archive, named, dangling, leaf = archive_with_shared_indexes(tag)

        def images(filters=None, **options):
            if filters:
                options['filters'] = json.dumps(filters)
            status, raw = session.request('GET', API + '/images/json?' + urlencode(options))
            self.assertEqual(status, 200, raw)
            return {row['Id']: row for row in json.loads(raw)}

        def verify_summary(row, tags, digests):
            self.assertEqual(row['RepoTags'], tags)
            self.assertEqual(row['RepoDigests'], digests)
            self.assertEqual(row['Containers'], -1)
            self.assertEqual(row['ParentId'], '')
            self.assertGreater(row['Size'], 0)
            for field in ('Descriptor', 'Manifests', 'VirtualSize', 'Config'):
                self.assertNotIn(field, row)

        try:
            image_archives.load(self, session, archive)
            status, raw = session.request('POST', image_archives.image_path(named) + '/tag?' +
                                          urlencode({'repo': repository, 'tag': 'selected'}))
            self.assertEqual(status, 201, raw)
            all_rows = images(all='1', **{'shared-size': '1'})
            self.assertTrue({named, dangling}.issubset(all_rows), sorted(all_rows))
            self.assertNotIn(leaf, all_rows)
            verify_summary(all_rows[named], [tag], [repository + '@' + named])
            verify_summary(all_rows[dangling], [], [])
            for target in (named, dangling):
                self.assertEqual(all_rows[target]['SharedSize'], all_rows[target]['Size'])

            only_dangling = images({'dangling': ['true']})
            self.assertIn(dangling, only_dangling)
            self.assertNotIn(named, only_dangling)
            tagged = images({'dangling': ['false']})
            self.assertIn(named, tagged)
            self.assertNotIn(dangling, tagged)
            for pattern in (tag, repository + ':sel*'):
                rows = images({'reference': [pattern]})
                self.assertEqual(set(rows), {named})
                verify_summary(rows[named], [tag], [repository + '@' + named])
                self.assertEqual(rows[named]['SharedSize'], -1)
        finally:
            for ref in (tag, named, dangling):
                status, raw = session.request('DELETE', image_archives.image_path(ref))
                self.assertIn(status, (200, 404), raw)
        session.record({'engine_api_version': '1.44', 'distinct_shared_index_ids': True,
                        'tagged_and_dangling': True, 'reference_filters': True,
                        'shared_size': True, 'legacy_summary_fields': True})
