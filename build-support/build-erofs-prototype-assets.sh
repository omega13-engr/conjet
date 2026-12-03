#!/usr/bin/env bash
# One-shot Linux build only. Does not install, register or start any service.
set -euo pipefail

if [[ $# != 2 || $(uname -s) != Linux ]]; then
  echo 'usage (Linux): build-erofs-prototype-assets.sh SCRATCH_DIR NEW_OUTPUT_DIR' >&2
  exit 64
fi
repo_root="$(cd "$(dirname "$0")/.." && pwd)"
scratch="$1"
output="$2"
[[ "$scratch" = /* && "$output" = /* && ! -e "$output" ]] || {
  echo 'scratch/output must be absolute; output must not already exist' >&2; exit 64;
}
mkdir -p "$scratch" "$output"
download() {
  local url="$1" destination="$2" expected="$3"
  if [[ ! -f "$destination" ]]; then
    curl --disable -fL --proto '=https' --proto-redir '=https' \
      --connect-timeout 10 --max-time 120 -o "$destination.part" "$url"
    mv "$destination.part" "$destination"
  fi
  printf '%s  %s\n' "$expected" "$destination" | sha256sum -c -
}
download 'https://github.com/omega13-engr/conjet/releases/download/conjet-native-kernel-v1.0.0/kernel.config' \
  "$scratch/kernel.config" 7ae817067569d4724a46bf769d83057d6dc2f381633d1f52ea5e97a1b3ca5003
download 'https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.12.86.tar.xz' \
  "$scratch/linux-6.12.86.tar.xz" edef22b327c7cbf39cdbf8d717fffa344f1ca299e513990e21705b3bf26dbb5d
download 'https://github.com/erofs/erofs-utils/archive/51b5939b5f783221310d25146e6a2019ba8129b6.tar.gz' \
  "$scratch/erofs-utils-1.8.10.tar.gz" b420c42eb27dd4834efb6bffc33656e4249ea3772b9b416d1515a41ed9de2d77

# Preserve the exact shipped configuration; only enable the experimental
# filesystem. Never edit the shipping config or native-core-kernel manifest.
sed '/^# CONFIG_EROFS_FS is not set$/d' "$scratch/kernel.config" > "$scratch/erofs.config"
cat >> "$scratch/erofs.config" <<'CONFIG'
CONFIG_EROFS_FS=y
CONFIG_EROFS_FS_XATTR=y
CONFIG_EROFS_FS_POSIX_ACL=y
CONFIG_EROFS_FS_SECURITY=y
CONFIG
KERNEL_VERSION=6.12.86 \
KERNEL_SHA256=edef22b327c7cbf39cdbf8d717fffa344f1ca299e513990e21705b3bf26dbb5d \
WORK_DIR="$scratch" OUT_DIR="$output/kernel" CONFIG_FRAGMENT="$scratch/erofs.config" \
MAKE_FLAGS="${MAKE_FLAGS:--j2 LLVM=1}" \
  bash "$repo_root/guest/kernel/scripts/build-linux.sh"

tar -xf "$scratch/erofs-utils-1.8.10.tar.gz" -C "$scratch"
(
  cd "$scratch/erofs-utils-51b5939b5f783221310d25146e6a2019ba8129b6"
  ./autogen.sh
  CFLAGS=-O2 LDFLAGS=-static ./configure --disable-lz4 --disable-lzma \
    --without-libdeflate --without-zlib --without-libzstd --without-uuid --disable-fuse
  make -j2 LDFLAGS=-all-static
  install -m 0500 mkfs/mkfs.erofs fsck/fsck.erofs "$output/"
)
for tool in mkfs.erofs fsck.erofs; do
  file "$output/$tool" | tee -a "$output/tool-identities.txt"
  file "$output/$tool" | grep -Eq 'ELF 64-bit LSB.*ARM aarch64.*(statically|static-pie) linked' || exit 65
  "$output/$tool" --version >> "$output/tool-identities.txt"
done
mkfs_hash="$(sha256sum "$output/mkfs.erofs" | cut -d ' ' -f 1)"
fsck_hash="$(sha256sum "$output/fsck.erofs" | cut -d ' ' -f 1)"
printf '{"version":1,"tool_version":"1.8.10","source_commit":"51b5939b5f783221310d25146e6a2019ba8129b6","mkfs_sha256":"%s","fsck_sha256":"%s"}\n' \
  "$mkfs_hash" "$fsck_hash" > "$output/erofs-snapshot.json"
sha256sum "$output/kernel/Image" "$output/mkfs.erofs" "$output/fsck.erofs" > "$output/assets.sha256"
echo "Experimental assets built at $output; no production installation performed."
