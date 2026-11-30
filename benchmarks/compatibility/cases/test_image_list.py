"""Check image summary labels and dangling selection after replacing a tag."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import API, alpine


class CompatibilityTests(unittest.TestCase):
    def test_image_labels_and_dangling_filter(self):
        session = self.compatibility
        repo = 'conjet-image-list-' + uuid4().hex[:12]
        moving, stable = (repo + ':' + tag for tag in ('moving', 'stable'))
        scope_key, role_key = 'io.conjet.compatibility.scope', 'io.conjet.compatibility.role'
        old_labels = {scope_key: repo, role_key: 'old'}
        new_labels = {scope_key: repo, role_key: 'current'}
        archive_ids = []

        def list_images(filters=None):
            query = '?' + urlencode({'filters': json.dumps(filters)}) if filters is not None else ''
            status, raw = session.request('GET', API + '/images/json' + query)
            self.assertEqual(status, 200, raw)
            return {row['Id']: row for row in json.loads(raw)}

        with alpine(self, session) as image:
            (_, config, layers), = image_archives.records(self, image_archives.saved(self, session, image))
            configs = {}
            for tag, labels in ((moving, old_labels), (stable, new_labels)):
                variant = json.loads(image_archives.variant(config, tag))
                variant['config']['Labels'] = labels
                configs[tag] = json.dumps(variant, sort_keys=True, separators=(',', ':')).encode()
            try:
                image_archives.load(self, session, image_archives.build_archive(configs, layers))
                details = {}
                for tag in (moving, stable):
                    entry = image_archives.inspect(self, session, tag)
                    details[tag] = entry['Id']
                    archive_ids.append(next(iter(
                        digest for digest in entry.get('RepoDigests') or ()
                        if digest.startswith('conjet.local/archive@')
                    ), entry['Id']))
                old, current = details[moving], details[stable]
                self.assertNotEqual(old, current)
                request = image_archives.image_path(stable) + '/tag?' + urlencode({'repo': repo, 'tag': 'moving'})
                self.assertEqual(session.request('POST', request)[0], 201)

                with self.subTest('unfiltered summaries'):
                    all_images = list_images()
                    self.assertEqual(all_images[old]['Labels'], old_labels)
                    self.assertEqual(all_images[current]['Labels'], new_labels)
                    self.assertEqual(all_images[old]['RepoTags'] or [], [])
                    self.assertEqual(set(all_images[current]['RepoTags']), {moving, stable})

                with self.subTest('reference-filtered summary'):
                    only_moving = list_images({'reference': [moving]})
                    self.assertEqual(set(only_moving), {current})
                    self.assertEqual(only_moving[current]['Labels'], new_labels)
                    self.assertEqual(only_moving[current]['RepoTags'], [moving])

                label_filter = [f'{scope_key}={repo}']
                for dangling, expected in (('true', old), ('false', current)):
                    with self.subTest(dangling=dangling):
                        actual = list_images({'label': label_filter, 'dangling': [dangling]})
                        self.assertEqual(set(actual), {expected})
                        self.assertEqual(actual[expected]['Labels'], old_labels if expected == old else new_labels)

                with self.subTest('label negation'):
                    filtered = list_images({'label': label_filter, 'label!': [f'{role_key}=old']})
                    self.assertEqual(set(filtered), {current})
            finally:
                for tag in (moving, stable):
                    status, raw = session.request('DELETE', image_archives.image_path(tag))
                    self.assertIn(status, (200, 404), raw)
                for identity in archive_ids:
                    status, raw = session.request('DELETE', image_archives.image_path(identity))
                    self.assertIn(status, (200, 404), raw)
        session.record({'image_summary_labels': True, 'exact_reference_summary': True,
                        'dangling_filter_after_retag': True, 'negative_label_filter': True})
