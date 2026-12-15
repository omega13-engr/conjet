"""Check what the compatibility runner can inject into a fresh engine."""

import hashlib
import io
import json
import sys
import tarfile
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import MagicMock, patch

with patch.object(sys, 'path', [str(Path(__file__).resolve().parents[1]), *sys.path]):
    from compatibility import fixture_assets as assets


class FixtureTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory(dir=assets.SCRATCH)
        self.addCleanup(temp.cleanup)
        self.layout = Path(temp.name)
        self.blobs = self.layout / 'blobs/sha256'
        self.blobs.mkdir(parents=True)
        self.config = self.put(b'{}')
        self.manifest = self.put(json.dumps({
            'mediaType': 'application/vnd.oci.image.manifest.v1+json',
            'config': self.config, 'layers': [],
        }).encode())

    def put(self, data):
        key = hashlib.sha256(data).hexdigest()
        (self.blobs / key).write_bytes(data)
        return {'digest': 'sha256:' + key, 'size': len(data)}

    def archive(self):
        output = io.BytesIO()
        assets.write_archive(output, self.layout, self.manifest['digest'])
        output.seek(0)
        return output

    def test_archive_only_contains_referenced_blobs(self):
        self.put(b'unused')
        with tarfile.open(fileobj=self.archive()) as archive:
            self.assertEqual(set(archive.getnames()), {'index.json', 'oci-layout',
                             *('blobs/sha256/' + entry['digest'][7:] for entry in (self.config, self.manifest))})
            index = json.load(archive.extractfile('index.json'))
            self.assertEqual(index['manifests'][0]['digest'], self.manifest['digest'])

    def test_manifest_must_match_pin(self):
        (self.blobs / self.manifest['digest'][7:]).write_bytes(b'{}')
        with self.assertRaisesRegex(ValueError, 'manifest'):
            self.archive()

    def test_symlinked_blob_rejected(self):
        path = self.blobs / self.config['digest'][7:]
        other = path.rename(self.layout / 'other')
        path.symlink_to(other)
        with self.assertRaisesRegex(ValueError, 'blob path'):
            self.archive()

    def test_cold_pull_has_no_preload(self):
        for case in ('DC-090', 'DC-101', 'ubuntu-metadata'):
            self.assertNotIn(case, assets.SERVICES)

    def test_pending_installs_are_checked_and_closed_on_failure(self):
        connection = MagicMock(root=self.layout)
        peers = [MagicMock() for _ in range(4)]
        connection.peer.side_effect = peers
        for peer in peers:
            response = peer.getresponse.return_value.__enter__.return_value
            response.status = 200
            response.read.return_value = b'{"status":"ok"}'
        first = peers[1].getresponse.return_value.__enter__.return_value
        first.read.return_value = b'{"status":"started"}\n{"errorDetail":{"message":"failed"}}'
        with patch.object(assets, 'write_archive'), self.assertRaisesRegex(RuntimeError, 'node resolve'):
            assets.seed(connection, self.layout, 'DC-052', {})
        for peer in peers:
            peer.request.assert_called_once()
            peer.close.assert_called_once()
        peers[3].getresponse.assert_not_called()

    def test_empty_or_oversize_stream_is_not_success(self):
        peer = MagicMock()
        response = peer.getresponse.return_value.__enter__.return_value
        response.status = 200
        for body in (b'', b' \n', b'{}' * 32769):
            response.read.return_value = body
            with self.assertRaisesRegex(RuntimeError, 'invalid response'):
                assets.check_response(peer, 'node', 'load')
