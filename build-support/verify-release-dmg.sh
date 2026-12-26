#!/usr/bin/env bash
set -euo pipefail
image=${1:?DMG required}
version=${2:?version required}
root=$(cd "$(dirname "$0")" && pwd)
xcrun stapler validate "$image"
mount=$(mktemp -d)
trap 'rmdir "$mount"' EXIT
hdiutil attach -readonly -nobrowse -mountpoint "$mount" "$image" >/dev/null
trap 'hdiutil detach "$mount" >/dev/null && rmdir "$mount"' EXIT
app="$mount/Conjet.app"
[[ $(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist") == dev.conjet.app ]]
[[ $(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist") == "$version" ]]
python3 - "$root/cloud-sign-macos-app.py" "$app" <<'PY'
import runpy, sys
from pathlib import Path
signer = runpy.run_path(sys.argv[1])
signer["verify"](Path(sys.argv[2]), signer["TEAM"])
PY
spctl --assess --type execute --verbose "$app"
tools="$app/Contents/Resources/ConjetTools"
for tool in conjet conjetd native-docker-default; do cmp "$tools/$tool" "$mount/bin/$tool"; done
test -x "$mount/bin/ConjetCoreVMM/Conjet Core"
diff -rq "$tools/ConjetCoreVMM" "$mount/bin/ConjetCoreVMM"
for dir in "$tools" "$mount/bin"; do
  test ! -e "$dir/ConjetCoreAMD64"
  cmp "$root/amd64-downloads.json" "$dir/amd64-downloads.json"
done
