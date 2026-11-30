"""Check explicit Docker API 1.57 image summaries against Engine."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import alpine, container


class CompatibilityTests(unittest.TestCase):
    def test_versioned_image_summaries_and_options(self):
        session = self.compatibility
        repo = 'conjet-image-api-' + uuid4().hex[:12]
        old, new = (repo + ':' + tag for tag in ('old', 'new'))
        scope = 'io.conjet.compatibility.scope'
        expected_label = {scope: repo}

        def listing(options, expect=200, reference=None):
            filters = {'label': [f'{scope}={repo}']}
            if reference:
                filters['reference'] = [reference]
            params = dict(options, filters=json.dumps(filters))
            status, raw = session.request('GET', '/v1.57/images/json?' + urlencode(params))
            self.assertEqual(status, expect, raw)
            return json.loads(raw)

        with alpine(self, session) as image:
            (_, config, layers), = image_archives.records(self, image_archives.saved(self, session, image))
            configs = {}
            seconds = {old: 1580601600, new: 1580688000}
            for day, name in enumerate((old, new), 2):
                variant = json.loads(image_archives.variant(config, name))
                variant['created'] = f'2020-02-0{day}T00:00:00Z'
                variant['config']['Labels'] = expected_label
                configs[name] = json.dumps(variant, sort_keys=True, separators=(',', ':')).encode()

            archive_ids = []
            try:
                image_archives.load(self, session, image_archives.build_archive(configs, layers))
                inspect_ids = {}
                for name in configs:
                    detail = image_archives.inspect(self, session, name)
                    inspect_ids[name] = detail['Id']
                    archive_ids.append(next((digest for digest in detail.get('RepoDigests') or ()
                                             if digest.startswith('conjet.local/archive@')), detail['Id']))
                spec = {'Image': new, 'Cmd': ['sleep', '30'], 'HostConfig': {'NetworkMode': 'none'}}
                with container(self, session, repo + '-created', spec) as (_, created):
                    with container(self, session, repo + '-running', spec) as (running_path, running):
                        status, raw = session.request('POST', running_path + '/start')
                        self.assertEqual(status, 204, raw)

                        defaults = listing({'all': 'true', 'digests': 'true'})
                        self.assertEqual([row['RepoTags'] for row in defaults], [[new], [old]])
                        for row, name in zip(defaults, (new, old), strict=True):
                            self.assertEqual(row['Id'], inspect_ids[name])
                            self.assertEqual(row['Created'], seconds[name])
                            self.assertEqual(row['Labels'], expected_label)
                            self.assertEqual(row['ParentId'], '')
                            self.assertEqual(row['Containers'], 2 if name == new else 0)
                            self.assertEqual(row['SharedSize'], -1)
                            self.assertNotIn('Manifests', row)
                            self.assertNotIn('Config', row)
                            self.assertRegex(row['Descriptor']['digest'], r'^sha256:[0-9a-f]{64}$')
                            self.assertGreater(row['Descriptor']['size'], 0)
                            self.assertEqual(row['RepoDigests'], [repo + '@' + row['Descriptor']['digest']])

                        rows = listing({'manifests': '1', 'identity': '1', 'shared-size': '1'})
                        self.assertEqual([row['Id'] for row in rows], [inspect_ids[new], inspect_ids[old]])
                        for row, expected_ids in zip(rows, ({created, running}, set()), strict=True):
                            manifest, = row['Manifests']
                            self.assertEqual(manifest['Kind'], 'image')
                            self.assertIs(manifest['Available'], True)
                            self.assertEqual(manifest['ID'], row['Descriptor']['digest'])
                            self.assertEqual(manifest['Descriptor']['digest'], manifest['ID'])
                            self.assertEqual(manifest['Descriptor']['size'], row['Descriptor']['size'])
                            platform = manifest['ImageData']['Platform']
                            self.assertEqual((platform['os'], platform['architecture']), ('linux', 'arm64'))
                            self.assertEqual(set(manifest['ImageData']['Containers'] or ()), expected_ids)
                            self.assertNotIn('Identity', manifest['ImageData'])
                            content = manifest['Size']['Content']
                            unpacked = manifest['ImageData']['Size']['Unpacked']
                            self.assertGreater(content, 0)
                            self.assertGreater(unpacked, 0)
                            self.assertEqual(manifest['Size']['Total'], content + unpacked)
                            self.assertEqual(row['Size'], manifest['Size']['Total'])
                            self.assertGreater(row['SharedSize'], 0)
                            self.assertLess(row['SharedSize'], row['Size'])
                        self.assertEqual(rows[0]['SharedSize'], rows[1]['SharedSize'])
                        only, = listing({'shared-size': '1'}, reference=new)
                        self.assertEqual((only['Id'], only['SharedSize']), (inspect_ids[new], 0))
                        error = listing({'identity': '1'}, expect=400)
                        self.assertIn('identity requires manifests=1', error['message'])
            finally:
                for name in [new, old, *archive_ids]:
                    status, raw = session.request('DELETE', image_archives.image_path(name))
                    self.assertIn(status, (200, 404), raw)
        session.record({'engine_api_version': '1.57', 'versioned_sorted_summary': True, 'manifest_sizes': True,
                        'live_and_stopped_containers': True, 'shared_filtered_content': True,
                        'identity_option_validation': True})
