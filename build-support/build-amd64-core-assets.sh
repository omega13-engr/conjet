#!/usr/bin/env bash
# Linux x86_64 builder. The image and kernel are published as one artifact.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "${1:?AMD64 asset directory}"
assets=$(cd "$1" && pwd)
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]]
work=$(mktemp -d "${TMPDIR:-/tmp}/conjet-amd64.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$root"
pin=build-support/native-core-kernel.json
KERNEL_VERSION=$(jq -er .linuxVersion "$pin") KERNEL_SHA256=$(jq -er .sourceSha256 "$pin") \
  KERNEL_ARCH=x86_64 WORK_DIR="$work/kernel" OUT_DIR="$work/out" MAKE_FLAGS="-j$(nproc)" \
  bash guest/kernel/scripts/build-linux.sh
install -m 0644 "$work/out/bzImage" "$assets/"
# Keep image.docker.sh's replaceable dist tree inside this build.
mkdir "$work/core"
tar -C guest/image/conjet-core --exclude=dist -cf - . | tar -C "$work/core" -xf -
make -C "$work/core" OS_ARCH=x86_64 RUNTIME=docker image
install -m 0644 "$work/core/dist/out/conjet-ubuntu-24.04-rootfs-x86_64-docker.raw.gz" \
  "$assets/conjet-core-amd64.raw.gz"
python3 build-support/amd64-manifest.py --create "$assets"
