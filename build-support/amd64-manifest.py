#!/usr/bin/env python3
"""Create or verify the boot pair before staging any executable code."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as stream:
        for buf in iter(lambda: stream.read(1024 * 1024), b""):
            sha.update(buf)
    return sha.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--create", action="store_true")
    args = parser.parse_args()
    root = args.directory
    kernel = root / "bzImage"
    image = root / "conjet-core-amd64.raw.gz"
    manifest = root / "conjet-core-amd64.json"
    with kernel.open("rb") as stream:
        stream.seek(0x202)
        if stream.read(4) != b"HdrS":
            parser.error("Expected a Linux x86 boot image")
    with gzip.open(image, "rb") as stream:
        stream.seek(1024 + 56)
        if stream.read(2) != b"\x53\xef":
            parser.error("Expected a whole-device ext4 root filesystem")
        while stream.read(1024 * 1024):
            pass  # Verify gzip CRC and length.
    pair = dict(schema=1, kernelSHA256=digest(kernel), imageSHA256=digest(image))
    if args.create:
        manifest.write_text(json.dumps(pair, sort_keys=True) + "\n")
    elif json.loads(manifest.read_text()) != pair:
        parser.error("Conjet Core AMD64 boot assets do not match the manifest")


if __name__ == "__main__":
    main()
