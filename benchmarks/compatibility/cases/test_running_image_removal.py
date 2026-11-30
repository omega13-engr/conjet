"""Verify forced deletion cannot take a running container's image."""

from base64 import b64decode
import json
import unittest
from uuid import uuid4

from guest_probe import compile_probe
import image_archives
from support import container, exec_command
from test_retained_image_removal import runnable_index


class CompatibilityTests(unittest.TestCase):
    def test_force_delete_cannot_remove_running_image(self):
        session = self.compatibility
        name = 'conjet-running-image-' + uuid4().hex[:12]
        tag = name + ':local'
        program = compile_probe(self, session.connection, 'dc139-image-owner.S',
                                '345a07ca6986ad25441993df5c0d674a9e547c7d139c3373d45e7b5d8eb47fe0')
        payload, root, leaf = runnable_index(tag, b64decode(program))
        image = image_archives.image_path(root)

        try:
            image_archives.load(self, session, payload)
            with container(self, session, name, {
                    'Image': tag, 'HostConfig': {'NetworkMode': 'none'},
            }) as (path, identifier):
                status, raw = session.request('POST', path + '/start')
                self.assertEqual(status, 204, raw)
                status, raw = session.request('DELETE', image + '?force=true')
                self.assertEqual(status, 409, raw)
                self.assertIn('running container', json.loads(raw)['message'])
                self.assertEqual(image_archives.inspect(self, session, tag)['Id'], root)
                self.assertEqual(image_archives.inspect(self, session, root)['Id'], root)
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                details = json.loads(raw)
                self.assertEqual((details['Id'], details['Image']), (identifier, root))
                self.assertIs(details['State']['Running'], True)
                self.assertEqual(exec_command(self, session, path, ['/probe', 'check']), (0, b'', b''))
                status, raw = session.request('POST', path + '/wait?condition=not-running')
                self.assertEqual(status, 200, raw)
                self.assertEqual(json.loads(raw)['StatusCode'], 0)

            status, raw = session.request('DELETE', image + '?force=true')
            self.assertEqual(status, 200, raw)
            self.assertCountEqual(json.loads(raw), [{'Untagged': tag}, {'Deleted': root}])
            for target in (tag, root):
                status, raw = session.request('GET', image_archives.image_path(target) + '/json')
                self.assertEqual(status, 404, raw)
        finally:
            for target in (tag, root, leaf):
                status, raw = session.request('DELETE', image_archives.image_path(target))
                self.assertIn(status, (200, 404), raw)

        session.record({'engine_api_version': '1.44', 'forced_delete_running_conflict': True,
                        'tag_and_index_still_available': True, 'running_container_still_accepts_exec': True,
                        'image_removed_after_container_removal': True})
