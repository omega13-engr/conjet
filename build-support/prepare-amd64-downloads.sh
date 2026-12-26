#!/usr/bin/env bash
# Bootstrap the split assets from the last release containing the complete
# signed controller, matching guest agent, kernel and compressed root.
set -euo pipefail
root=$(cd "$(dirname "$0")" && pwd)
out=${1:?output directory required}
version=${2:?release version required}
[[ "$version" == "$(jq -er .version "$root/amd64-downloads.json")" ]] || exit 0

work=$(mktemp -d)
mount="$work/mount"
mounted=0
cleanup() {
  if [[ $mounted == 1 ]]; then
    hdiutil detach "$mount" >/dev/null || return 1
  fi
  rm -rf "$work"
}
trap cleanup EXIT
name=conjet-3.2.14-macos-arm64.dmg
image=${3:-"$work/$name"}
if [[ $# -lt 3 ]]; then
  gh release download conjet-v3.2.14 -R omega13-engr/conjet --pattern "$name" --dir "$work"
fi
[[ $(shasum -a 256 < "$image" | awk '{print $1}') == a10f871560868fd0e66c1ce96d12bf88437da301b000dce12eb8702b379cb8e0 ]]
mkdir "$mount"
hdiutil attach -nobrowse -readonly -mountpoint "$mount" "$image" >/dev/null
mounted=1
source_dir="$mount/Conjet.app/Contents/Resources/ConjetTools/ConjetCoreAMD64"
/usr/bin/codesign --verify --strict "$source_dir/bin/limactl"
python3 "$root/package-amd64-downloads.py" "$source_dir" "$out"
