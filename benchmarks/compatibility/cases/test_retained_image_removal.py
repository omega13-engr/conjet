"""Verify a force-removed image remains available to its existing container."""

from base64 import b64decode
import gzip
import hashlib
import io
import json
import tarfile
import unittest
from uuid import uuid4

from guest_probe import compile_probe
import image_archives
from support import API, container
from test_index_archive_load import blob_path
from test_registry_index_summary import CONFIG, INDEX, LAYER, MANIFEST, descriptor, encoded


def runnable_index(tag, binary):
    def tar(entries):
        result = io.BytesIO()
        with tarfile.open(fileobj=result, mode='w', format=tarfile.USTAR_FORMAT) as archive:
            for path, contents, mode in entries:
                item = tarfile.TarInfo(path)
                item.size, item.mode = len(contents), mode
                archive.addfile(item, io.BytesIO(contents))
        return result.getvalue()

    rootfs = tar([('probe', binary, 0o755)])
    layer = gzip.compress(rootfs, mtime=0)
    config = encoded({
        'architecture': 'arm64', 'os': 'linux', 'config': {'Cmd': ['/probe']},
        'rootfs': {'type': 'layers', 'diff_ids': ['sha256:' + hashlib.sha256(rootfs).hexdigest()]},
    })
    config_descriptor, layer_descriptor = descriptor(config, CONFIG), descriptor(layer, LAYER)
    manifest = encoded({'schemaVersion': 2, 'mediaType': MANIFEST,
                        'config': config_descriptor, 'layers': [layer_descriptor]})
    leaf = dict(descriptor(manifest, MANIFEST), platform={'os': 'linux', 'architecture': 'arm64'})
    index = encoded({'schemaVersion': 2, 'mediaType': INDEX, 'manifests': [leaf]})
    root = descriptor(index, INDEX)
    listing = encoded({'schemaVersion': 2, 'manifests': [
        dict(root, annotations={'io.containerd.image.name': 'docker.io/library/' + tag}),
    ]})
    entries = [('oci-layout', encoded({'imageLayoutVersion': '1.0.0'}), 0o644),
               ('index.json', listing, 0o644)]
    for item, data in ((config_descriptor, config), (layer_descriptor, layer), (leaf, manifest), (root, index)):
        entries.append((blob_path(item['digest']), data, 0o644))
    return tar(entries), root['digest'], leaf['digest']


class CompatibilityTests(unittest.TestCase):
    def test_forced_removal_keeps_stopped_container_runnable(self):
        session = self.compatibility
        name = 'conjet-retained-image-' + uuid4().hex[:12]
        tag = name + ':local'
        probe = compile_probe(self, session.connection, 'dc023-uname.S',
                              '7036343e64dc599d09c0a0b9152e2773d9f4992ed193a3c1d5fdc9f355def097')
        payload, root, leaf = runnable_index(tag, b64decode(probe))
        image = image_archives.image_path(root)

        def run(path):
            status, raw = session.request('POST', path + '/start')
            self.assertEqual(status, 204, raw)
            status, raw = session.request('POST', path + '/wait?condition=not-running')
            self.assertEqual(status, 200, raw)
            self.assertEqual(json.loads(raw)['StatusCode'], 0)

        def verify_hidden():
            for target in (tag, root, leaf):
                status, raw = session.request('GET', image_archives.image_path(target) + '/json')
                self.assertEqual(status, 404, raw)
            status, raw = session.request('GET', API + '/images/json?all=1')
            self.assertEqual(status, 200, raw)
            self.assertFalse({root, leaf} & {row['Id'] for row in json.loads(raw)})

        try:
            image_archives.load(self, session, payload)
            with container(self, session, name, {
                    'Image': tag, 'HostConfig': {'NetworkMode': 'none'},
            }) as (path, identifier):
                run(path)
                status, raw = session.request('DELETE', image)
                self.assertEqual(status, 409, raw)
                status, raw = session.request('DELETE', image + '?force=true&noprune=true')
                self.assertEqual(status, 200, raw)
                self.assertCountEqual(json.loads(raw), [{'Untagged': tag}, {'Deleted': root}])
                verify_hidden()
                session.restart_engine()
                verify_hidden()
                status, raw = session.request('GET', path + '/json')
                self.assertEqual(status, 200, raw)
                detail = json.loads(raw)
                self.assertEqual((detail['Id'], detail['Image'], detail['State']['Status']),
                                 (identifier, root, 'exited'))
                run(path)
            verify_hidden()
        finally:
            for target in (tag, root, leaf):
                status, raw = session.request('DELETE', image_archives.image_path(target))
                self.assertIn(status, (200, 404), raw)

        session.record({'engine_api_version': '1.44', 'stopped_container_default_conflict': True,
                        'forced_index_hidden': True, 'private_image_retained_across_restart': True,
                        'stopped_container_runs_after_restart': True})
