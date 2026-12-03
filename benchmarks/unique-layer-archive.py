#!/usr/bin/env python3
"""Create a streaming, one-layer-per-image comparison archive from verified roots."""
import argparse
import hashlib
import io
import json
import os
import shutil
import struct
import subprocess
import tarfile
import tempfile
import time
from pathlib import Path

SCRATCH = Path('/Volumes/ExternalSSD/dev_workspace/tmp')


def checksum(path):
    with path.open('rb') as source:
        return hashlib.file_digest(source, 'sha256').hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--input', type=Path, required=True)
    parser.add_argument('--core', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    output = args.output.resolve()
    if not output.is_relative_to(SCRATCH) or output.exists():
        parser.error('output must be a new file under ExternalSSD scratch')
    evidence = {'source_sha256': checksum(args.input), 'images': []}
    with tempfile.TemporaryDirectory(prefix='unique-layers-', dir=SCRATCH) as directory:
        root = Path(directory)
        blobs = root / 'layout/blobs/sha256'
        blobs.mkdir(parents=True)
        with tarfile.open(args.input) as source, tarfile.open(output, 'w') as result:
            manifests = json.load(source.extractfile('manifest.json'))
            exported = []
            for number, image in enumerate(manifests):
                start = time.monotonic()
                config_bytes = source.extractfile(image['Config']).read(65537)
                if len(config_bytes) > 65536:
                    raise ValueError('config exceeds metadata bound')
                original_config = json.loads(config_bytes)
                config_digest = hashlib.sha256(config_bytes).hexdigest()
                (blobs / config_digest).write_bytes(config_bytes)
                layers = []
                for name in image['Layers']:
                    member = source.getmember(name)
                    if not member.isfile() or member.size > 4 * 1024**3:
                        raise ValueError('invalid layer member')
                    staged = root / 'blob'
                    with source.extractfile(member) as data, staged.open('wb') as target:
                        shutil.copyfileobj(data, target, 1024 * 1024)
                    digest = checksum(staged)
                    with staged.open('rb') as data:
                        compressed = data.read(2) == b'\x1f\x8b'
                    os.replace(staged, blobs / digest)
                    layers.append({'digest': 'sha256:' + digest, 'size': member.size,
                                   'mediaType': 'application/vnd.oci.image.layer.v1.tar' + ('+gzip' if compressed else '')})
                manifest = json.dumps({'schemaVersion': 2, 'mediaType': 'application/vnd.oci.image.manifest.v1+json',
                                       'config': {'digest': 'sha256:' + config_digest, 'size': len(config_bytes),
                                                  'mediaType': 'application/vnd.oci.image.config.v1+json'},
                                       'layers': layers}, separators=(',', ':')).encode()
                manifest_digest = hashlib.sha256(manifest).hexdigest()
                (blobs / manifest_digest).write_bytes(manifest)
                package = root / f'package-{number}'
                command = [args.core, 'native', '--profile-root', root, 'docker-stage',
                           '--layout', root / 'layout', '--manifest-digest', 'sha256:' + manifest_digest,
                           '--output', package, '--disk-package']
                with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                      start_new_session=True, text=True) as proc:
                    try:
                        _stdout, stderr = proc.communicate(timeout=13)
                    except BaseException:
                        import signal
                        os.killpg(proc.pid, signal.SIGKILL)
                        proc.wait(timeout=2)
                        raise
                if proc.returncode:
                    raise RuntimeError(stderr)
                layer_path = root / f'flat-{number}.tar'
                with (package / 'package.cjoci').open('rb') as packed, tarfile.open(layer_path, 'w') as tar:
                    if packed.read(8) != b'CJOCI\x02\0\0' or packed.read(32).hex() != config_digest:
                        raise ValueError('unexpected verified package identity')
                    count, = struct.unpack('<I', packed.read(4))
                    for _ in range(count):
                        length, = struct.unpack('<I', packed.read(4))
                        record = json.loads(packed.read(length))
                        size, = struct.unpack('<Q', packed.read(8))
                        header = tarfile.TarInfo(record['path'])
                        header.uid, header.gid, header.mode = record['uid'], record['gid'], record['mode']
                        header.type = {'file': tarfile.REGTYPE, 'directory': tarfile.DIRTYPE,
                                       'symlink': tarfile.SYMTYPE, 'hardlink': tarfile.LNKTYPE}[record['kind']]
                        header.linkname = record['target']
                        header.size = size
                        tar.addfile(header, packed if size else None)
                    if packed.read(1):
                        raise ValueError('unexpected package trailer')
                digest = checksum(layer_path)
                config = original_config.copy()
                config['rootfs'] = {'type': 'layers', 'diff_ids': ['sha256:' + digest]}
                config['history'] = [{'created_by': 'isolated unique-layer comparison fixture'}]
                data = json.dumps(config, separators=(',', ':')).encode()
                config_name = hashlib.sha256(data).hexdigest() + '.json'
                entry = tarfile.TarInfo(config_name)
                entry.size = len(data)
                result.addfile(entry, io.BytesIO(data))
                layer_name = digest + '/layer.tar'
                entry = tarfile.TarInfo(layer_name)
                entry.size = layer_path.stat().st_size
                with layer_path.open('rb') as layer:
                    result.addfile(entry, layer)
                exported.append({'Config': config_name, 'RepoTags': image['RepoTags'], 'Layers': [layer_name]})
                evidence['images'].append({'tags': image['RepoTags'], 'layer_sha256': digest,
                                           'layer_bytes': layer_path.stat().st_size,
                                           'preparation_seconds': time.monotonic() - start})
                shutil.rmtree(package)
                layer_path.unlink()
            if len({item['layer_sha256'] for item in evidence['images']}) != len(exported):
                raise ValueError('fixture layers are not unique')
            data = json.dumps(exported).encode()
            entry = tarfile.TarInfo('manifest.json')
            entry.size = len(data)
            result.addfile(entry, io.BytesIO(data))
    evidence['archive_sha256'] = checksum(output)
    output.with_suffix('.json').write_text(json.dumps(evidence, indent=2) + '\n')


if __name__ == '__main__':
    main()
