"""Verify deletion follows the locally committed image ancestry."""

from base64 import b64decode
import json
import unittest
from urllib.parse import urlencode
from uuid import uuid4

from guest_probe import compile_probe
import image_archives
from support import API, container, exec_command
from test_retained_image_removal import runnable_index


class CompatibilityTests(unittest.TestCase):
    def test_default_delete_prunes_untagged_commit_ancestors(self):
        session = self.compatibility
        token = 'conjet-image-ancestor-' + uuid4().hex[:12]
        tag = token + ':base'
        binary = compile_probe(self, session.connection, 'dc139-image-owner.S',
                               '345a07ca6986ad25441993df5c0d674a9e547c7d139c3373d45e7b5d8eb47fe0')
        payload, base, leaf = runnable_index(tag, b64decode(binary))
        images = []

        def commit_from(image, name, comments):
            with container(self, session, token + '-' + name, {
                    'Image': image, 'HostConfig': {'NetworkMode': 'none'},
            }) as (path, identifier):
                status, raw = session.request('POST', path + '/start')
                self.assertEqual(status, 204, raw)
                rows = []
                for comment in comments:
                    query = urlencode({'container': identifier, 'comment': comment, 'pause': 'false'})
                    status, raw = session.request('POST', API + '/commit?' + query)
                    self.assertEqual(status, 201, raw)
                    committed = json.loads(raw)['Id']
                    images.append(committed)
                    rows.append((committed, image_archives.inspect(self, session, committed)))
                self.assertEqual(exec_command(self, session, path, ['/probe', 'finish']), (0, b'', b''))
                status, raw = session.request('POST', path + '/wait?condition=not-running')
                self.assertEqual(status, 200, raw)
                self.assertEqual(json.loads(raw)['StatusCode'], 0)
                return rows

        def delete(reference, query=''):
            status, raw = session.request('DELETE', image_archives.image_path(reference) + query)
            self.assertEqual(status, 200, raw)
            return json.loads(raw)

        try:
            image_archives.load(self, session, payload)
            (parent, parent_info), = commit_from(tag, 'base', ['parent'])
            (first, first_info), (second, second_info) = commit_from(parent, 'parent', ['first', 'second'])
            self.assertNotEqual(first, second)

            kept = delete(first, '?noprune=true')
            self.assertEqual(image_archives.inspect(self, session, parent)['Id'], parent)
            self.assertEqual(image_archives.inspect(self, session, second)['Id'], second)
            pruned = delete(second)
            status, raw = session.request('GET', image_archives.image_path(parent) + '/json')
            self.assertEqual(status, 404, raw)
            self.assertEqual(image_archives.inspect(self, session, tag)['Id'], base)

            self.assertEqual(kept, [{'Deleted': first}])
            self.assertEqual(pruned, [{'Deleted': second}, {'Deleted': parent}])
            for identity, info, ancestor in ((parent, parent_info, base),
                                              (first, first_info, parent),
                                              (second, second_info, parent)):
                self.assertEqual((info['Id'], info['Parent']), (identity, ancestor))
        finally:
            for target in (*reversed(images), tag, base, leaf):
                status, raw = session.request('DELETE', image_archives.image_path(target) + '?noprune=true')
                self.assertIn(status, (200, 404), raw)

        session.record({'engine_api_version': '1.44', 'commit_parent_ids_verified': True,
                        'noprune_preserves_parent': True, 'default_prunes_untagged_parent': True,
                        'tagged_ancestor_preserved': True})
