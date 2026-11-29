#!/usr/bin/env python3
"""Fetch the immutable ARM64 boot image through the verified OCI layout reader."""

import argparse
import json
from pathlib import Path
import runpy
from urllib.request import ProxyHandler, build_opener


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('target', type=Path)
    parser.add_argument('--image', choices=('alpine', 'buildkit'), default='alpine')
    args = parser.parse_args()
    repo = Path(__file__).resolve().parents[1]
    staging = runpy.run_path(str(repo / 'benchmarks/fetch-comparison-build-bases.py'))
    manifest = json.loads(staging['MANIFEST'].read_bytes())
    image = manifest['images'][args.image]
    reader = build_opener(ProxyHandler({}), staging['RegistryRedirect']())
    staging['stage_base'](reader, args.target, image)
    print(image['ref'])


if __name__ == '__main__':
    main()
