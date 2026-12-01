#!/usr/bin/env python3
"""Package an explicitly supplied static Linux test executable for owned QA."""
import argparse
import hashlib
import io
import json
import tarfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    scratch = Path('/Volumes/ExternalSSD/dev_workspace/tmp')
    if (not args.output.resolve().is_relative_to(scratch) or args.output.exists()
            or not args.binary.resolve().is_relative_to(scratch)):
        parser.error('requires owned ExternalSSD input and a new scratch output')
    payload = args.binary.read_bytes()
    if payload[:4] != b'\x7fELF' or payload[18:20] != b'\xb7\x00':
        parser.error('expected AArch64 ELF test executable')
    layer = io.BytesIO()
    with tarfile.open(fileobj=layer, mode='w', format=tarfile.USTAR_FORMAT) as tar:
        header = tarfile.TarInfo('layer-recovery-tests')
        header.mode, header.size = 0o755, len(payload)
        tar.addfile(header, io.BytesIO(payload))
    data = layer.getvalue()
    diff = hashlib.sha256(data).hexdigest()
    config = json.dumps({'architecture': 'arm64', 'os': 'linux',
                         'config': {'Entrypoint': ['/layer-recovery-tests'], 'User': '0'},
                         'rootfs': {'type': 'layers', 'diff_ids': ['sha256:' + diff]}},
                        separators=(',', ':')).encode()
    identifier = hashlib.sha256(config).hexdigest()
    manifest = json.dumps([{'Config': identifier + '.json', 'Layers': [diff + '.tar'],
                            'RepoTags': ['layer-recovery-qa:latest']}]).encode()
    with tarfile.open(args.output, 'w') as archive:
        for name, content in [(diff + '.tar', data), (identifier + '.json', config),
                              ('manifest.json', manifest)]:
            header = tarfile.TarInfo(name)
            header.size = len(content)
            archive.addfile(header, io.BytesIO(content))


if __name__ == '__main__':
    main()
