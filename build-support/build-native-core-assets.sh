#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: build-native-core-assets.sh OUTPUT_DIRECTORY" >&2
  exit 2
fi

root="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
output="$1"
if [ -e "$output" ] || [ -L "$output" ]; then
  echo "native Core assets output already exists: $output" >&2
  exit 1
fi

stage="$(mktemp -d "$(dirname -- "$output")/.conjet-native-core.XXXXXX")"
trap 'rm -rf -- "$stage"' EXIT

compiler=("${CONJET_NATIVE_CC:-musl-gcc}")
if [ -n "${CONJET_NATIVE_UAPI_DIR:-}" ]; then
  compiler+=(-idirafter "$CONJET_NATIVE_UAPI_DIR")
fi
for helper in conjet-memd conjet-reclaimd; do
  "${compiler[@]}" -static -O2 -Wall -Wextra -pthread \
    "$root/guest/image/conjet-core/src/$helper.c" -o "$stage/$helper"
  case "$(file -b "$stage/$helper")" in
    "ELF 64-bit LSB "*"ARM aarch64"*"statically linked"*) ;;
    *) echo "expected a static AArch64 Linux executable: $helper" >&2; exit 1 ;;
  esac
done

curl --disable --fail --silent --show-error --location --max-redirs 4 \
  --proto '=https' --proto-redir '=https' --connect-timeout 10 --max-time 90 --retry 2 \
  --output "$stage/Image" \
  'https://github.com/omega13-engr/conjet/releases/download/conjet-native-kernel-v1.0.0/conjet-linux-6.12.86-aarch64-Image'
(cd "$stage" && shasum -a 512 -c "$root/build-support/native-core-kernel.sha512")

# Use the kernel binfmt build of QEMU. BuildKit's private helper uses a
# different exec convention and must stay inside its worker.
curl --disable --fail --silent --show-error --location --max-redirs 4 \
  --proto '=https' --proto-redir '=https' --connect-timeout 10 --max-time 120 --retry 2 \
  --output "$stage/qemu.tar.gz" \
  'https://github.com/tonistiigi/binfmt/releases/download/deploy%2Fv10.2.3-68/qemu_v10.2.3_linux-arm64.tar.gz'
(cd "$stage" && echo 'ca19f8d202b977904f70fa6464b5ef9439740951d40f89730d2f2981f853bfaa  qemu.tar.gz' | shasum -a 256 -c -)
tar -xOzf "$stage/qemu.tar.gz" qemu-x86_64 > "$stage/qemu-x86_64"
curl --disable --fail --silent --show-error --proto '=https' --connect-timeout 10 --max-time 30 --retry 2 \
  --output "$stage/qemu-COPYING" 'https://raw.githubusercontent.com/qemu/qemu/v10.2.3/COPYING'
(cd "$stage" && shasum -a 256 -c "$root/build-support/native-qemu.sha256")

python3 "$root/build-support/fetch-native-boot-layout.py" "$stage/BootOCI" > "$stage/boot-image"
python3 "$root/build-support/fetch-native-boot-layout.py" "$stage/BuildKitOCI" --image buildkit
mkdir "$stage/disk"
truncate -s 16G "$stage/disk/volume.raw"
chmod 0600 "$stage/disk/volume.raw"
mke2fs -q -F -t ext4 -L CJ_NATIVE_VOL "$stage/disk/volume.raw"
e2fsck -fn "$stage/disk/volume.raw"
"${CONJET_NATIVE_TAR:-bsdtar}" --format pax -czf "$stage/volume.tar.gz" -C "$stage/disk" volume.raw

mkdir -m 0755 "$output"
install -m 0644 "$stage/Image" "$stage/conjet-memd" "$stage/conjet-reclaimd" "$output/"
install -m 0644 "$stage/qemu-x86_64" "$stage/qemu-COPYING" "$output/"
install -m 0644 "$root/build-support/native-qemu-source.txt" "$output/qemu-source.txt"
install -m 0644 "$root/build-support/native-core-kernel.sha512" "$output/kernel.sha512"
install -m 0644 "$stage/boot-image" "$stage/volume.tar.gz" "$output/"
mv "$stage/BootOCI" "$stage/BuildKitOCI" "$output/"
