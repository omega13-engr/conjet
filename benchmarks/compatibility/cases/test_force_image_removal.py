"""Exercise forced tag and index removal without discarding shared content."""

import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

import image_archives
from support import container
from test_image_id_lifecycle import archive_with_shared_indexes


class CompatibilityTests(unittest.TestCase):
    def test_forced_alias_and_index_removal(self):
        session = self.compatibility
        name = 'conjet-force-image-' + uuid4().hex[:12]
        archive, index, sibling, leaf = archive_with_shared_indexes(name + ':unused')
        aliases = [name + ':first', name + '-second:latest']
        control = name + ':control'

        def tag(image, name):
            repository, label = name.rsplit(':', 1)
            route = image_archives.image_path(image) + '/tag?' + urlencode({'repo': repository, 'tag': label})
            status, raw = session.request('POST', route)
            self.assertEqual(status, 201, raw)

        def delete(target, *, force=False, expected=200):
            query = '?force=true&noprune=true' if force else ''
            status, raw = session.request('DELETE', image_archives.image_path(target) + query)
            self.assertEqual(status, expected, raw)
            return json.loads(raw)

        def missing(target):
            status, raw = session.request('GET', image_archives.image_path(target) + '/json')
            self.assertEqual(status, 404, raw)

        try:
            image_archives.load(self, session, archive)
            for alias in aliases:
                tag(index, alias)
            tag(sibling, control)
            self.assertIn('multiple', delete(index, expected=409)['message'])
            self.assertEqual(delete(aliases[0], force=True), [{'Untagged': aliases[0]}])
            missing(aliases[0])
            self.assertEqual(image_archives.inspect(self, session, aliases[1])['Id'], index)

            tag(index, aliases[0])
            short = index.split(':', 1)[1][:12]
            rows = delete(short, force=True)
            self.assertCountEqual(rows, [{'Untagged': name} for name in aliases] + [{'Deleted': index}])
            for target in (index, *aliases):
                missing(target)
            self.assertEqual(image_archives.inspect(self, session, control)['Id'], sibling)

            with container(self, session, name, {
                    'Image': control, 'Cmd': ['/bin/true'], 'HostConfig': {'NetworkMode': 'none'},
            }) as (path, _):
                self.assertEqual(delete(control, force=True), [{'Untagged': control}])
                missing(control)
                self.assertEqual(image_archives.inspect(self, session, sibling)['Id'], sibling)
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                self.assertEqual(json.loads(raw)['Image'], sibling)

            tag(sibling, control)
            self.assertEqual(delete(control, force=True), [{'Untagged': control}, {'Deleted': sibling}])
            for target in (control, sibling, leaf):
                missing(target)
        finally:
            for target in (*aliases, control, index, sibling, leaf):
                status, raw = session.request('DELETE', image_archives.image_path(target))
                self.assertIn(status, (200, 404), raw)

        session.record({'engine_api_version': '1.44', 'force_alias_preserves_other_tags': True,
                        'force_index_id_removes_all_tags': True, 'sibling_index_stays_available': True,
                        'force_alias_preserves_container_owned_index': True,
                        'force_last_unowned_alias_deletes_index': True})
