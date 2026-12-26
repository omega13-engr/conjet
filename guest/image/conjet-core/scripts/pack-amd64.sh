#!/usr/bin/env bash
set -euo pipefail

root=${1:?prepared Ubuntu guest root}
init=${2:?AMD64 init executable}
out=${3:?output .raw.gz}
source_dir="$(cd "$(dirname "$0")/.." && pwd)"
[[ $root = /* && $root != / && -f $root/etc/debian_version && -x $root/usr/bin/dockerd ]]
[[ ${ROOT_DISK_GB} =~ ^[0-9]+$ && ${ROOT_DISK_GB} -ge 2 ]]
for executable in "$init" "$root/usr/bin/tini-static"; do
    grep -q 'ELF 64-bit .*x86-64.*statically linked' <<<"$(file -b "$executable")"
done
if ! chroot "$root" id conjet >/dev/null 2>&1; then
    chroot "$root" useradd --uid 1000 -m -s /bin/bash -G docker conjet
fi
chroot "$root" usermod -p '*' conjet
# Use the kernel's built-in xtables implementation for Docker's bridge rules.
for tool in iptables ip6tables; do
    chroot "$root" update-alternatives --set "$tool" "/usr/sbin/$tool-legacy"
done
printf 'conjet ALL=(ALL) NOPASSWD: ALL\n' > "$root/etc/sudoers.d/conjet"
chmod 0440 "$root/etc/sudoers.d/conjet"
install -m 0755 "$init" "$root/usr/local/sbin/conjet-amd64-init"
install -m 0755 "$source_dir/scripts/boot-amd64.sh" "$root/usr/local/sbin/conjet-boot"
printf 'conjet\n' > "$root/etc/hostname"
printf '127.0.0.1 localhost conjet\n::1 localhost\n' > "$root/etc/hosts"
printf '%s\n' "${CONJET_CORE_VERSION:?}" > "$root/etc/conjet-core-version"
ln -sfn /proc/self/mounts "$root/etc/mtab"
rm -f "$root"/etc/ssh/ssh_host_* "$root/etc/resolv.conf" "$root/var/lib/systemd/random-seed"
ln -s /run/resolv.conf "$root/etc/resolv.conf"
: > "$root/etc/machine-id"
find "$root/var/lib/apt/lists" "$root/var/cache/apt/archives" -type f -delete
find "$root/var/log" -type f -exec truncate -s 0 {} +
raw="${out%.gz}"
[[ $raw != "$out" && ! -e $raw && ! -e $out ]]
# Keep initial expansion small. The guest grows ext4 online to the
# configured profile capacity, including subsequent disk increases.
truncate -s 768M "$raw"
mkfs.ext4 -q -F -b 4096 -m 0 -L conjet-amd64 -d "$root" "$raw"
gzip -1 -n -c "$raw" > "$out.tmp"
mv "$out.tmp" "$out"
(cd "$(dirname "$out")" && sha256sum "$(basename "$out")" >"$(basename "$out").sha256")
