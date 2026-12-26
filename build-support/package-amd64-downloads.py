#!/usr/bin/env python3
"""Split a verified Core AMD64 distribution into reproducible, pinned downloads."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import zipfile

HERE = Path(__file__).resolve().parent
PINS = HERE / "amd64-downloads.json"
FILES = {
    "tools": ("bin/limactl", "share/lima/lima-guestagent.Linux-x86_64",
              "share/lima/LICENSE", "share/lima/NOTICE"),
    "guest": ("bzImage", "conjet-core-amd64.raw.gz", "conjet-core-amd64.json"),
}


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            sha.update(block)
    return sha.hexdigest()


def package(source, dest, kind):
    files = {}
    # Fixed headers and stored entries make the signed release pins independent
    # of filesystem timestamps, umask, locale and the host compression library.
    with zipfile.ZipFile(dest, "x", compression=zipfile.ZIP_STORED) as archive:
        for name in FILES[kind]:
            path = source / name
            if path.is_symlink() or not path.is_file() or not path.resolve().is_relative_to(source):
                raise ValueError(f"Expected a regular file inside the AMD64 distribution: {name}")
            info = zipfile.ZipInfo(name)
            info.create_system = 3
            info.external_attr = (0o100700 if name == "bin/limactl" else 0o100600) << 16
            with path.open("rb") as src, archive.open(info, "w") as out:
                shutil.copyfileobj(src, out, 1 << 20)
            files[name] = digest(path)
    return {"sha256": digest(dest), "bytes": dest.stat().st_size, "files": files}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--generate-for", metavar="VERSION",
                        help="write proposed pins to the output directory for review")
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    pinned = None if args.generate_for else json.loads(PINS.read_text())
    version = args.generate_for or pinned["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        parser.error("expected an application version")
    subprocess.run([sys.executable, HERE / "amd64-manifest.py", source], check=True)
    args.output.mkdir(mode=0o700, parents=True, exist_ok=True)
    record = {"version": version, "schema": 1}
    for kind in FILES:
        dest = args.output / f"conjet-{version}-amd64-{kind}.zip"
        record[kind] = package(source, dest, kind)
        print(record[kind]["sha256"], dest.name)
    if args.generate_for:
        with (args.output / PINS.name).open("x") as f:
            json.dump(record, f, sort_keys=True, indent=2)
            f.write("\n")
    elif record != pinned:
        sys.exit("Optional AMD64 downloads differ from the reviewed release pins")


if __name__ == "__main__":
    main()
