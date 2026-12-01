"""Regression checks for cold reference artifact and process provenance."""

import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from compatibility.identity import SCRATCH
from compatibility.offline_alpine import MANIFEST_TYPE, archive_for
from compatibility.reference_cold import (
    ENGINE_SHA256, KERNEL_RELEASE, KERNEL_SHA256, boot_disk_digest, mux_processes, verify_reference,
)


class ReferenceColdTests(unittest.TestCase):
    def test_sparse_boot_identity_binds_logical_data_and_size(self):
        block = 1024 * 1024
        with TemporaryDirectory(dir=SCRATCH, prefix='cr-id-') as temporary:
            root = Path(temporary)
            sparse, dense = root / 'sparse', root / 'dense'
            with sparse.open('wb') as disk:
                disk.seek(block + 3)
                disk.write(b'pinned')
                disk.truncate(3 * block + 5)
            dense.write_bytes(sparse.read_bytes())
            expected = boot_disk_digest(sparse)
            self.assertEqual(boot_disk_digest(dense), expected)
            with dense.open('r+b') as disk:
                disk.truncate(3 * block)
            self.assertNotEqual(boot_disk_digest(dense), expected)
            with dense.open('r+b') as disk:
                disk.seek(3 * block)
                disk.write(b'bytes')
            self.assertNotEqual(boot_disk_digest(dense), expected)

    def test_ssh_mux_selection_requires_an_owned_socket_and_executable(self):
        master = SCRATCH / 'private-ref' / 'l' / 'r' / 'ssh.sock'
        listing = '\n'.join((
            'p10', f'n{master}',
            'p20', f'n{master}.abcdefghijklmnop',
            'p30', f'n{master}.unrelated',
            'p40', f'n{master}',
            'p50', 'n/production/ssh.sock',
        ))
        result = subprocess.CompletedProcess([], 0, listing, '')
        with (patch('compatibility.reference_cold.subprocess.run', return_value=result),
              patch('compatibility.reference_cold.ssh_identity',
                    side_effect=lambda pid: None if pid == 40 else (pid, 'birth')) as identity):
            self.assertEqual(mux_processes(master), {10: (10, 'birth'), 20: (20, 'birth')})
        self.assertEqual([call.args[0] for call in identity.call_args_list], [10, 20, 40])


    def test_restart_requires_new_dockerd_in_verified_guest_and_seed(self):
        client = Mock()
        client.capture.return_value = {'version': {
            'Version': '29.10.1', 'ApiVersion': '1.57', 'Os': 'linux', 'Arch': 'arm64',
            'KernelVersion': KERNEL_RELEASE, 'platform': 'Docker Engine - Community',
        }}
        startup = f'seed-binaries-verified true\nengine-sha256 {ENGINE_SHA256}\nkernel-sha256 {KERNEL_SHA256}'
        boot_id = '00000000-aaaa-1111-bbbb-000000000000'
        proof = f'guest-boot-id {boot_id}\nseed-device 1:2\nkernel-release {KERNEL_RELEASE}\nsocket-owner 0'
        initial = {}
        with self.assertRaisesRegex(RuntimeError, 'verify the read-only seed'):
            verify_reference(initial, client, f'{proof}\nengine-pid 123')
        verify_reference(initial, client, f'{startup}\n{proof}\nengine-pid 123')

        replacement = {}
        verify_reference(replacement, client, f'{proof}\nengine-pid 456', previous=initial)
        for key in ('engine_sha256', 'kernel_sha256', 'guest_boot_id', 'seed_device'):
            self.assertEqual(replacement[key], initial[key])
        self.assertEqual(replacement['engine_pid'], 456)
        with self.assertRaisesRegex(RuntimeError, 'reused the guest dockerd PID'):
            verify_reference({}, client, f'{proof}\nengine-pid 123', previous=initial)
        for changed in (proof.replace('1:2', '1:3'), proof.replace('aaaa', 'bbbb')):
            with self.assertRaisesRegex(RuntimeError, 'changed the pinned VM or seed'):
                verify_reference({}, client, f'{changed}\nengine-pid 456', previous=initial)
        with self.assertRaisesRegex(RuntimeError, 'verified containerd process'):
            verify_reference({}, client, f'{proof}\nengine-pid 456\ncontainerd-pid 101',
                             previous=initial, backend_pid=100)
        verify_reference({}, client, f'{proof}\nengine-pid 456\ncontainerd-pid 100',
                         previous=initial, backend_pid=100)

    def test_alpine_archive_preserves_digest_and_rejects_corrupt_blob(self):
        with TemporaryDirectory(dir=SCRATCH, prefix='cr-image-') as temporary:
            layout = Path(temporary)
            blobs = layout / 'blobs' / 'sha256'
            blobs.mkdir(parents=True)

            def stage(data):
                digest = hashlib.sha256(data).hexdigest()
                (blobs / digest).write_bytes(data)
                return {'digest': 'sha256:' + digest, 'size': len(data)}

            config = stage(b'{"os":"linux","architecture":"arm64"}')
            layer = stage(b'fixture layer')
            manifest = json.dumps({'schemaVersion': 2, 'mediaType': MANIFEST_TYPE,
                                   'config': config, 'layers': [layer]}).encode()
            pinned = stage(manifest)
            with (patch('compatibility.offline_alpine.ALPINE_CONFIG', config['digest']),
                  patch('compatibility.offline_alpine.ALPINE_DIGEST', pinned['digest'])):
                encoded = archive_for(layout)
                with tarfile.open(fileobj=io.BytesIO(encoded)) as image:
                    index = json.load(image.extractfile('index.json'))
                    descriptor, = index['manifests']
                    self.assertEqual(descriptor['digest'], pinned['digest'])
                    self.assertEqual(descriptor['annotations']['io.containerd.image.name'],
                                     'docker.io/library/alpine:conjet-compat')
                    stored = image.extractfile('blobs/sha256/' + pinned['digest'][7:]).read()
                    self.assertEqual(stored, manifest)
                (blobs / layer['digest'][7:]).write_bytes(b'altered layer')
                with self.assertRaisesRegex(ValueError, 'contents do not match'):
                    archive_for(layout)
