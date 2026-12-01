"""Build and load the pinned Alpine fixture without contacting a registry."""

import hashlib
import io
import json
import re
import tarfile

from .workloads import ALPINE_CONFIG, ALPINE_DIGEST, ALPINE_REPOSITORY, API


MAX_ARCHIVE_BYTES = 16 * 1024 * 1024
MANIFEST_TYPE = 'application/vnd.oci.image.manifest.v1+json'


def archive_for(layout):
    """Preserve the pinned manifest and all content bytes when naming the image."""
    remaining = MAX_ARCHIVE_BYTES
    files = {}

    def read_blob(digest, size=None):
        nonlocal remaining
        if not isinstance(digest, str) or not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
            raise ValueError('invalid pinned Alpine blob digest')
        if size is not None and (type(size) is not int or not 0 < size <= remaining):
            raise ValueError('invalid pinned Alpine blob size')
        name = 'blobs/sha256/' + digest.split(':', 1)[1]
        path = layout / name
        if path.resolve(strict=True) != path or not path.is_file():
            raise ValueError('expected a regular blob in the owned Alpine layout')
        with path.open('rb') as source:
            data = source.read((remaining if size is None else size) + 1)
        if (not 0 < len(data) <= remaining or (size is not None and size != len(data))
                or hashlib.sha256(data).hexdigest() != digest.split(':', 1)[1]):
            raise ValueError('pinned Alpine blob contents do not match the descriptor')
        remaining -= len(data)
        files[name] = data
        return data

    raw_manifest = read_blob(ALPINE_DIGEST)
    manifest = json.loads(raw_manifest)
    config = manifest['config']
    if (manifest.get('schemaVersion') != 2 or manifest.get('mediaType') != MANIFEST_TYPE
            or config['digest'] != ALPINE_CONFIG):
        raise ValueError('unexpected pinned Alpine manifest')
    for descriptor in (config, *manifest['layers']):
        read_blob(descriptor['digest'], descriptor['size'])
    files['oci-layout'] = b'{"imageLayoutVersion":"1.0.0"}\n'
    files['index.json'] = json.dumps({'schemaVersion': 2, 'manifests': [{
        'mediaType': MANIFEST_TYPE, 'digest': ALPINE_DIGEST, 'size': len(raw_manifest),
        'platform': {'os': 'linux', 'architecture': 'arm64'},
        'annotations': {'io.containerd.image.name': ALPINE_REPOSITORY + ':conjet-compat',
                        'org.opencontainers.image.ref.name': 'conjet-compat'},
    }]}).encode()

    result = io.BytesIO()
    with tarfile.open(fileobj=result, mode='w') as output:
        for name, data in sorted(files.items()):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            output.addfile(info, io.BytesIO(data))
    if result.tell() > MAX_ARCHIVE_BYTES:
        raise ValueError('pinned Alpine archive exceeds its size limit')
    return result.getvalue()


def load_archive(connection, archive, timeout):
    peer = connection.peer(timeout=timeout)
    try:
        peer.request('POST', API + '/images/load?quiet=true', body=archive,
                     headers={'Content-Type': 'application/x-tar'})
        with peer.getresponse() as response:
            data = response.read(65537)
            if response.status != 200 or len(data) > 65536:
                raise RuntimeError(f'offline Alpine load failed with HTTP {response.status}')
            for line in data.splitlines():
                event = json.loads(line)
                if event.get('error') or event.get('errorDetail') or 'Error unpacking image' in event.get('stream', ''):
                    raise RuntimeError(f'offline Alpine load failed: {event}')
    finally:
        peer.close()
