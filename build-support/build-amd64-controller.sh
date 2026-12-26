#!/usr/bin/env bash
# Private controller for Conjet Core AMD64. Never patch the user's Lima.
set -euo pipefail
root=$(cd "$(dirname "$0")" && pwd)
assets=$(cd "${1:?AMD64 asset directory}" && pwd)
version=2.3.1
module=github.com/lima-vm/lima/v2
sum='h1:Llo14I6GH7kr74UhoAhN1/yrxygTNGeDPYcOC/B/9Qs='
work=$(mktemp -d "${TMPDIR:-/tmp}/conjet-lima.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"
export GOWORK=off
source_dir=$(go mod download -json "$module@v$version" | python3 -c '
import json, sys
mod = json.load(sys.stdin)
if mod.get("Sum") != sys.argv[1]:
    sys.exit("Lima source checksum mismatch")
print(mod["Dir"])
' "$sum")
cp -R "$source_dir" src
chmod -R u+w src
cd src
patch -p1 -F 0 < "$root/lima-amd64-direct-boot.patch"
flags="-s -w -X $module/pkg/version.Version=$version"
mkdir -p "$assets/bin" "$assets/share/lima"
go build -mod=readonly -trimpath -tags no_vz -ldflags "$flags" -o "$assets/bin/limactl" ./cmd/limactl
CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -mod=readonly -trimpath -ldflags "$flags" \
    -o "$assets/share/lima/lima-guestagent.Linux-x86_64" ./cmd/lima-guestagent
install -m 0644 LICENSE NOTICE "$assets/share/lima/"
