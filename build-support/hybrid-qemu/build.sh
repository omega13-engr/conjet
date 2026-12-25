#!/bin/bash
# Stage a development-only, ad-hoc signed emulator. Never install tools or
# replace the regular qemu-system-x86_64 in the daemon's executable path.
set -euo pipefail

lima=671dc50b19009ebc8d6907a27eb1278090526907
engine=c372a18d21fe7d61022147ecf554316804364f13
stack_ops=c4b1f627ce4c6c5ec800cac009c42d52be60bc83
lock_wait=5ac274ab07a72feb8c3eca282a736132c60bc2d1
qemu=6883fb508cb7a93e2e7b44c0582bfd9fc2196d4d
package=Conjet-Hybrid-4
here=$(cd "$(dirname "$0")" && pwd)
jobs=${JOBS:-$(sysctl -n hw.ncpu)}

fail() { printf '%s\n' "$*" >&2; exit 1; }
[[ $# == 1 && $1 == /* && $1 != */ && ! -e $1 && ! -L $1 ]] ||
    fail "Usage: $0 /absolute/path/to/new-output-directory"
[[ $jobs =~ ^[1-9][0-9]*$ ]] || fail "JOBS must be a positive integer"
[[ $(id -u) != 0 && $(uname -sm) == "Darwin arm64" ]] ||
    fail "Use a regular account on Apple silicon"
[[ $(sw_vers -productVersion | cut -d. -f1) -ge 15 ]] || fail "macOS 15 or later required"
for tool in git xcrun ninja pkg-config python3 codesign shasum; do
    command -v "$tool" >/dev/null || fail "Missing $tool"
done
pkg-config --exists glib-2.0 pixman-1 slirp || fail "Install glib, pixman and libslirp"
output=$1
work=$(mktemp -d "${TMPDIR:-/tmp}/conjet-hybrid.XXXXXX")
trap 'rm -rf -- "${work:?}"' EXIT

fetch() {
    local dir=$1 project=$2 rev=$3
    shift 3
    git init -q "$dir"
    git -C "$dir" remote add origin "https://github.com/$project.git"
    if (( $# )); then
        git -C "$dir" sparse-checkout set --no-cone "$@"
    fi
    git -C "$dir" fetch -q --depth=1 --filter=blob:none origin "$rev"
    git -C "$dir" checkout -q --detach FETCH_HEAD
    [[ $(git -C "$dir" rev-parse HEAD) == "$rev" ]] || fail "Wrong revision for $project"
}

fetch "$work/lima" lima-vm/lima-hybrid-hypervisor "$lima"
fetch "$work/engine" nfzerox/VirtualIntelMacOnAppleSilicon "$engine" /Source/HybridHypervisor/ /LICENSE
fetch "$work/qemu" qemu/qemu "$qemu"
engine_src=$work/engine/Source/HybridHypervisor
# Backport the upstream stack optimization without changing the engine ABI.
# Only a context line differs here. Verify the complete resulting source.
translator=Source/HybridHypervisor/Sources/CEngine/translate.c
git -C "$work/engine" fetch -q --depth=2 --filter=blob:none origin "$stack_ops"
git -C "$work/engine" diff --no-color --no-ext-diff -U1 "$stack_ops^" "$stack_ops" -- "$translator" |
    sed 's/^     tr_alignment_forget();$/     u32 map0 = pc_map_used[cur_part];/' > "$work/stack.patch"
git -C "$work/engine" apply "$work/stack.patch"
git -C "$work/engine" apply "$here/0010-conjet-shadow-roots.patch"
[[ $(git hash-object "$work/engine/$translator") == 3dad804db7230e8b236a06b4f0b187e6a75a5519 ]] ||
    fail "Unexpected Hybrid translator source"

# Short translations often finish before a sleeping vCPU can wake up.
# Keep the engine ABI and the blocking mutex for waits beyond 10 us.
lock=Source/HybridHypervisor/Sources/Engine/TranslationLock.swift
git -C "$work/engine" fetch -q --depth=2 --filter=blob:none origin "$lock_wait"
git -C "$work/engine" diff --no-color --no-ext-diff "$lock_wait^" "$lock_wait" -- "$lock" > "$work/lock.patch"
git -C "$work/engine" apply "$work/lock.patch"
[[ $(git hash-object "$work/engine/$lock") == 5dd89a2ad6e1d3bbf720ca9773afad04f12919f1 ]] ||
    fail "Unexpected Hybrid translation lock source"

# The monitor, assembler lookup stub and translator share one memory layout.
# Verify the complete source set after the engine patches have been applied.
translation_patches=("$here/0011-conjet-translation.patch" "$here/0012-conjet-decode.patch")
for patch in "${translation_patches[@]}"; do
    git -C "$work/engine" apply "$patch"
done
translation_sha=$(
    cd "$engine_src"
    shasum -a 256 Monitor/monitor.c Monitor/vectors.s Sources/CEngine/emit_int.c \
        Sources/CEngine/include/engine_abi.h Sources/CEngine/include/translator.h \
        Sources/CEngine/tr_internal.h Sources/CEngine/translate.c Sources/CEngine/x86_decode.c \
        Sources/Engine/Engine.swift Sources/Engine/EngineAPI.swift | shasum -a 256 | cut -d ' ' -f 1
)
[[ $translation_sha == b0344cfe4eb0dc520fc1de66f22932c9ab3abf9e7ba3233a7c13984d23b881db ]] ||
    fail "Unexpected Hybrid monitor or translator source"

patches=("$work/lima/qemu-patches/"*.patch
    "$here/0007-conjet-hybrid.patch"
    "$here/0008-conjet-powerdown.patch"
    "$here/0009-conjet-tsc.patch")
for patch in "${patches[@]}"; do
    git -C "$work/qemu" apply "$patch"
done

(cd "$engine_src" && ./build.sh release --library-only)
mkdir "$work/qemu/build"
(
    cd "$work/qemu/build"
    # GNU ar on PATH can produce Mach-O members with insufficient alignment.
    # Let explicit toolchain overrides win, otherwise use the active Apple SDK.
    AR=${AR:-$(xcrun --find ar)}
    RANLIB=${RANLIB:-$(xcrun --find ranlib)}
    export AR RANLIB
    ../configure --prefix=/conjet --target-list=x86_64-softmmu --disable-docs \
        --disable-werror --enable-slirp -Dhvdbt_engine="$engine_src" -Dpkgversion="$package"
    DESTDIR="$work/stage" ninja -j "$jobs" install
)

stage=$work/stage/conjet
binary=$stage/bin/qemu-system-x86_64
xattr -c "$binary"
codesign --force --sign - --entitlements "$engine_src/Engine.entitlements" "$binary"
codesign --verify --strict "$binary"
[[ -s $stage/share/qemu/edk2-x86_64-code.fd ]] || fail "Missing EDK2 firmware"
doc=$stage/share/doc/conjet-hybrid
mkdir -p "$doc"
cp "${patches[@]}" "$work/stack.patch" "$work/lock.patch" \
    "$here/0010-conjet-shadow-roots.patch" "${translation_patches[@]}" "$doc/"
cp "$work/engine/LICENSE" "$doc/LICENSE.HybridHypervisor"
cp "$work/lima/LICENSE" "$doc/LICENSE.Lima"
cp "$work/qemu/COPYING" "$doc/COPYING.QEMU"
printf 'Package %s\nLima %s\nEngine %s\nStack operations %s\nTranslation lock %s\nQEMU %s\n' \
    "$package" "$lima" "$engine" "$stack_ops" "$lock_wait" "$qemu" > "$doc/SOURCES"
printf 'Translation sources SHA256 %s\n' "$translation_sha" >> "$doc/SOURCES"

mkdir "$output"
mkdir "$output/bin" "$output/share"
mv "$stage/share/qemu" "$doc" "$output/share/"
mv "$binary" "$output/bin/qemu-system-x86_64.hybrid"
printf 'Staged %s in %s\n' "$package" "$output"
