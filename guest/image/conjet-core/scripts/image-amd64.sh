#!/usr/bin/env bash
set -euo pipefail

work=${1:?work directory}
out=${2:?compressed root image}
root="$work/amd64"
source_dir="$(cd "$(dirname "$0")/.." && pwd)"
mirror=${ROOTFS_MIRROR:-https://archive.ubuntu.com/ubuntu}
suite=${UBUNTU_CODENAME:-noble}
[[ $suite == noble && ${ROOT_DISK_GB} =~ ^[0-9]+$ && ${ROOT_DISK_GB} -ge 2 ]]
[[ ! -e $root && ! -e $out ]]
debootstrap --variant=minbase --arch=amd64 --include=ca-certificates --components=main,universe \
    "$suite" "$root" "$mirror"
printf 'deb %s %s main universe\n' "$mirror" "$suite" "$mirror" "$suite-updates" \
    "$mirror" "$suite-security" >"$root/etc/apt/sources.list"
printf '#!/bin/sh\nexit 101\n' >"$root/usr/sbin/policy-rc.d"
chmod 755 "$root/usr/sbin/policy-rc.d"
mount -t proc proc "$root/proc"
trap 'umount "$root/proc"' EXIT
mount --bind /dev "$root/dev"
trap 'umount "$root/dev"; umount "$root/proc"' EXIT
chroot "$root" apt-get update
chroot "$root" apt-get install -y --no-install-recommends \
    openssh-server sudo iproute2 iptables nftables ca-certificates e2fsprogs \
    docker.io docker-cli containerd runc tini kmod git
chroot "$root" apt-get clean
umount "$root/dev"
trap 'umount "$root/proc"' EXIT
umount "$root/proc"
trap - EXIT
rm "$root/usr/sbin/policy-rc.d"
cc -static -Os -Wall -Wextra -Werror -o "$work/conjet-amd64-init" \
    "$source_dir/src/conjet-amd64-init.c"
exec bash "$source_dir/scripts/pack-amd64.sh" "$root" "$work/conjet-amd64-init" "$out"
