"""Compare image creation summaries and strict before/since filters."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import API, alpine


class CompatibilityTests(unittest.TestCase):
    def test_image_creation_times_and_strict_bounds(self):
        session = self.compatibility
        repo = 'conjet-image-time-' + uuid4().hex[:12]
        early, middle, late, undated = (repo + ':' + tag for tag in ('early', 'middle', 'late', 'undated'))
        times = {
            early: '2020-01-02T03:04:05.1Z',
            middle: '2020-01-02T03:04:05.400000000Z',
            late: '2020-01-02T04:04:05.800000000+01:00',
            undated: None,
        }
        label_key = 'io.conjet.compatibility.scope'
        scope = [f'{label_key}={repo}']

        def list_images(status=200, **filters):
            query = urlencode({'filters': json.dumps(filters)})
            actual, raw = session.request('GET', API + '/images/json?' + query)
            self.assertEqual(actual, status, raw)
            if status == 200:
                return {row['Id']: row['Created'] for row in json.loads(raw)}

        with alpine(self, session) as image:
            (_, config, layers), = image_archives.records(self, image_archives.saved(self, session, image))
            configs = {}
            for tag, created in times.items():
                variant = json.loads(image_archives.variant(config, tag))
                variant['config']['Labels'] = {label_key: repo}
                if created is None:
                    variant.pop('created', None)
                else:
                    variant['created'] = created
                configs[tag] = json.dumps(variant, sort_keys=True, separators=(',', ':')).encode()

            archive_ids = []
            try:
                image_archives.load(self, session, image_archives.build_archive(configs, layers))
                ids = {}
                for tag in times:
                    entry = image_archives.inspect(self, session, tag)
                    ids[tag] = entry['Id']
                    archive_ids.append(next((digest for digest in entry.get('RepoDigests') or ()
                                             if digest.startswith('conjet.local/archive@')), entry['Id']))
                self.assertEqual(len(set(ids.values())), len(times))
                summaries = {ids[tag]: 1577934245 if created else 0 for tag, created in times.items()}

                with self.subTest('summary creation time'):
                    self.assertEqual(list_images(label=scope), summaries)
                    self.assertEqual(list_images(reference=[late]), {ids[late]: summaries[ids[late]]})
                with self.subTest('strict bounds'):
                    self.assertEqual(set(list_images(label=scope, before=[middle])), {ids[early]})
                    self.assertEqual(set(list_images(label=scope, since=[ids[middle]])), {ids[late]})
                with self.subTest('intersecting bounds'):
                    self.assertEqual(set(list_images(label=scope, before=[late, middle], since=[undated])),
                                     {ids[early]})
                    self.assertEqual(set(list_images(label=scope, before=[late], since=[early])), {ids[middle]})
                    self.assertEqual(list_images(label=scope, before=[middle], since=[middle]), {})
                with self.subTest('missing and undated anchors'):
                    self.assertEqual(list_images(label=scope, before=[undated]), summaries)
                    list_images(status=404, since=[repo + ':missing'])
            finally:
                for name in [*times, *archive_ids]:
                    status, raw = session.request('DELETE', image_archives.image_path(name))
                    self.assertIn(status, (200, 404), raw)
        session.record({'creation_seconds': True, 'subsecond_bounds': True, 'image_id_anchor': True,
                        'multiple_bounds': True, 'undated_and_missing_anchors': True})
