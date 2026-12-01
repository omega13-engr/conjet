#!/usr/bin/env python3
"""Append small reference histories to the retained API image for owned live QA."""
import argparse
import hashlib
import io
import json
import tarfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--input', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    if not args.output.resolve().is_relative_to('/Volumes/ExternalSSD/dev_workspace/tmp') or args.output.exists():
        parser.error('output must be new ExternalSSD scratch')
    with tarfile.open(args.input) as source, tarfile.open(args.output, 'w') as output:
        original = next(row for row in json.load(source.extractfile('manifest.json'))
                        if 'chum-mem-api:latest' in row['RepoTags'])
        config = json.load(source.extractfile(original['Config']))
        for path in original['Layers']:
            member = source.getmember(path)
            output.addfile(member, source.extractfile(member))
        manifests = []
        layers = list(original['Layers'])
        cases = [
            ('parent', [('proof/removed', 'file', 'gone'), ('proof/opaque/old', 'file', 'old'),
                        ('proof/replace/old', 'file', 'old'), ('proof/recreated/old', 'file', 'old'),
                        ('proof/file-to-dir', 'file', 'old'), ('proof/base', 'file', 'original'),
                        ('proof/alias', 'link', 'proof/base')]),
            ('child', [('proof/.wh.removed', 'file', ''), ('proof/opaque/.wh..wh..opq', 'file', ''),
                       ('proof/opaque/new', 'file', 'new'), ('proof/replace', 'file', 'replacement'),
                       ('proof/.wh.recreated', 'file', ''), ('proof/recreated/new', 'file', 'new'),
                       ('proof/file-to-dir', 'dir', ''), ('proof/file-to-dir/new', 'file', 'new'),
                       ('proof/new-alias', 'link', 'proof/alias')]),
        ]
        for name, rows in cases:
            payload = io.BytesIO()
            with tarfile.open(fileobj=payload, mode='w', format=tarfile.USTAR_FORMAT) as layer:
                for path, kind, value in rows:
                    header = tarfile.TarInfo(path)
                    header.mode = 0o755 if kind == 'dir' else 0o644
                    header.type = {'file': tarfile.REGTYPE, 'dir': tarfile.DIRTYPE, 'link': tarfile.LNKTYPE}[kind]
                    data = value.encode() if kind == 'file' else b''
                    header.size = len(data)
                    if kind == 'link':
                        header.linkname = value
                    layer.addfile(header, io.BytesIO(data))
            data = payload.getvalue()
            digest = hashlib.sha256(data).hexdigest()
            path = 'blobs/sha256/' + digest
            header = tarfile.TarInfo(path)
            header.size = len(data)
            output.addfile(header, io.BytesIO(data))
            layers.append(path)
            config['rootfs']['diff_ids'].append('sha256:' + digest)
            data = json.dumps(config, separators=(',', ':')).encode()
            path = 'blobs/sha256/' + hashlib.sha256(data).hexdigest()
            header = tarfile.TarInfo(path)
            header.size = len(data)
            output.addfile(header, io.BytesIO(data))
            manifests.append({'Config': path, 'Layers': list(layers), 'RepoTags': ['layer-semantic-' + name + ':latest']})
        data = json.dumps(manifests, separators=(',', ':')).encode()
        header = tarfile.TarInfo('manifest.json')
        header.size = len(data)
        output.addfile(header, io.BytesIO(data))


if __name__ == '__main__':
    main()
