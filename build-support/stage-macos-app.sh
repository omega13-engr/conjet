#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: stage-macos-app.sh [options]

Options:
  --configuration debug|release    Swift build configuration (default: release)
  --version VERSION                CFBundleShortVersionString value
  --dist-dir DIR                   Destination directory for Conjet.app (default: dist)
  --signing-identity ID            codesign identity; use "-" for ad-hoc (default: -)
  --entitlements PATH              Entitlements for conjet/conjetd/Conjet Core
  --disable-sandbox                Pass --disable-sandbox to swift build
  --scratch-path DIR               Swift build artifacts directory
  --rust-target-dir DIR            Rust and network helper build directory
  --native-guest PATH              Include the built static ARM64 guest supervisor
  --native-core-assets DIR         Include the verified native kernel and Core memory helpers
  --amd64-core-assets DIR          Include the direct-boot AMD64 image, kernel and Lima tools
  --swift-build-system NAME        Override the SwiftPM build system
USAGE
}

ROOT_DIR="$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)"
CONFIGURATION="release"
APP_VERSION="$(cat "$ROOT_DIR/VERSION" 2>/dev/null || printf '0.0.0')"
DIST_DIR="$ROOT_DIR/dist"
SIGNING_IDENTITY="${CONJET_CODE_SIGN_IDENTITY:--}"
ENTITLEMENTS="$ROOT_DIR/build-support/conjet-release.entitlements"
DISABLE_SANDBOX=0
SWIFT_SCRATCH_PATH=""
RUST_TARGET_DIR="$ROOT_DIR/target"
NATIVE_GUEST=""
NATIVE_CORE_ASSETS=""
AMD64_CORE_ASSETS=""
SWIFT_BUILD_SYSTEM=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --configuration)
      CONFIGURATION="${2:?missing value for --configuration}"
      shift 2
      ;;
    --version)
      APP_VERSION="${2:?missing value for --version}"
      shift 2
      ;;
    --dist-dir)
      DIST_DIR="${2:?missing value for --dist-dir}"
      shift 2
      ;;
    --signing-identity)
      SIGNING_IDENTITY="${2:?missing value for --signing-identity}"
      shift 2
      ;;
    --entitlements)
      ENTITLEMENTS="${2:?missing value for --entitlements}"
      shift 2
      ;;
    --disable-sandbox)
      DISABLE_SANDBOX=1
      shift
      ;;
    --scratch-path)
      SWIFT_SCRATCH_PATH="${2:?missing value for --scratch-path}"
      shift 2
      ;;
    --rust-target-dir)
      RUST_TARGET_DIR="${2:?missing value for --rust-target-dir}"
      shift 2
      ;;
    --native-guest)
      NATIVE_GUEST="${2:?missing value for --native-guest}"
      shift 2
      ;;
    --native-core-assets)
      NATIVE_CORE_ASSETS="${2:?missing value for --native-core-assets}"
      shift 2
      ;;
    --amd64-core-assets)
      AMD64_CORE_ASSETS="${2:?missing value for --amd64-core-assets}"
      shift 2
      ;;
    --swift-build-system)
      SWIFT_BUILD_SYSTEM="${2:?missing value for --swift-build-system}"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "unknown option: $1" >&2
      usage
      exit 2
      ;;
  esac
done

case "$CONFIGURATION" in
  debug|release) ;;
  *)
    echo "unsupported configuration: $CONFIGURATION" >&2
    exit 2
    ;;
esac

if [[ ! "$APP_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+([.-][0-9A-Za-z.-]+)?$ ]]; then
  echo "invalid app version: $APP_VERSION" >&2
  exit 2
fi

APP_NAME="Conjet"
PRODUCT_NAME="ConjetApp"
APP_BUNDLE_ID="dev.conjet.app"
HELPER_NAME="Conjet Menu Bar"
HELPER_BUNDLE_ID="dev.conjet.app.menubar"
MIN_SYSTEM_VERSION="14.0"

APP_BUNDLE="$DIST_DIR/$APP_NAME.app"
APP_CONTENTS="$APP_BUNDLE/Contents"
APP_MACOS="$APP_CONTENTS/MacOS"
APP_RESOURCES="$APP_CONTENTS/Resources"
APP_TOOLS="$APP_RESOURCES/ConjetTools"
APP_VMM_TOOLS="$APP_TOOLS/ConjetCoreVMM"
APP_BINARY="$APP_MACOS/$APP_NAME"
INFO_PLIST="$APP_CONTENTS/Info.plist"
LOGIN_ITEMS_DIR="$APP_CONTENTS/Library/LoginItems"
HELPER_BUNDLE="$LOGIN_ITEMS_DIR/$HELPER_NAME.app"
HELPER_CONTENTS="$HELPER_BUNDLE/Contents"
HELPER_MACOS="$HELPER_CONTENTS/MacOS"
HELPER_RESOURCES="$HELPER_CONTENTS/Resources"
HELPER_TOOLS="$HELPER_RESOURCES/ConjetTools"
HELPER_VMM_TOOLS="$HELPER_TOOLS/ConjetCoreVMM"
HELPER_BINARY="$HELPER_MACOS/$HELPER_NAME"
HELPER_INFO_PLIST="$HELPER_CONTENTS/Info.plist"
DAEMON_BINARY_NAME="conjetd"
PORT_HELPER_BINARY_NAME="conjet-port-helper"
VMM_BINARY_NAME="Conjet Core"
NETWORK_BINARY_NAME="conjet-network"
BUILDKIT_BINARY_NAME="conjet-buildkit-bridge"
SWARM_BINARY_NAME="conjet-swarm-companion"
SWARM_PEER_BINARY_NAME="conjet-swarm-peer-linux-arm64"

if [ ! -f "$ENTITLEMENTS" ]; then
  echo "entitlements file does not exist: $ENTITLEMENTS" >&2
  exit 1
fi

static_arm64_guest() {
  case "$(file -b "$1")" in
    "ELF 64-bit LSB "*"ARM aarch64"*"statically linked"*) ;;
    *) echo "expected a static AArch64 Linux guest executable at $1" >&2; exit 1 ;;
  esac
}

if [ -n "$NATIVE_GUEST" ]; then
  static_arm64_guest "$NATIVE_GUEST"
fi
if [ -n "$AMD64_CORE_ASSETS" ]; then
  AMD64_CORE_ASSETS="$(CDPATH='' cd -- "$AMD64_CORE_ASSETS" && pwd)"
  python3 "$ROOT_DIR/build-support/amd64-manifest.py" "$AMD64_CORE_ASSETS"
  test -x "$AMD64_CORE_ASSETS/bin/limactl"
  grep -q 'ELF 64-bit .*x86-64.*statically linked' <<<"$(file -b "$AMD64_CORE_ASSETS/share/lima/lima-guestagent.Linux-x86_64")"
fi
if [ -n "$NATIVE_CORE_ASSETS" ]; then
  if [ -z "$NATIVE_GUEST" ]; then
    echo "--native-core-assets requires --native-guest" >&2
    exit 2
  fi
  NATIVE_CORE_ASSETS="$(CDPATH='' cd -- "$NATIVE_CORE_ASSETS" && pwd)"
  (cd "$NATIVE_CORE_ASSETS" && shasum -a 512 -c "$ROOT_DIR/build-support/native-core-kernel.sha512")
  (cd "$NATIVE_CORE_ASSETS" && shasum -a 256 -c "$ROOT_DIR/build-support/native-qemu.sha256")
  # The digest-pinned interpreter is distributed as static PIE.
  case "$(file -b "$NATIVE_CORE_ASSETS/qemu-x86_64")" in
    "ELF 64-bit LSB "*"ARM aarch64"*"static-pie linked"*) ;;
    *) static_arm64_guest "$NATIVE_CORE_ASSETS/qemu-x86_64" ;;
  esac
  cmp "$ROOT_DIR/build-support/native-qemu-source.txt" "$NATIVE_CORE_ASSETS/qemu-source.txt"
  static_arm64_guest "$NATIVE_CORE_ASSETS/conjet-memd"
  static_arm64_guest "$NATIVE_CORE_ASSETS/conjet-reclaimd"
  test -s "$NATIVE_CORE_ASSETS/boot-image"
  test -s "$NATIVE_CORE_ASSETS/BootOCI/index.json"
  test "$(/usr/bin/tar -tzf "$NATIVE_CORE_ASSETS/volume.tar.gz")" = volume.raw
fi

cd "$ROOT_DIR"

swift_build_args=("-c" "$CONFIGURATION")
if [ -n "$SWIFT_BUILD_SYSTEM" ]; then
  swift_build_args+=(--build-system "$SWIFT_BUILD_SYSTEM")
fi
if [ -n "$SWIFT_SCRATCH_PATH" ]; then
  swift_build_args+=(--scratch-path "$SWIFT_SCRATCH_PATH")
fi
if [ "$DISABLE_SANDBOX" -eq 1 ]; then
  swift_build_args+=("--disable-sandbox")
fi

swift build "${swift_build_args[@]}" --product "$PRODUCT_NAME"
swift build "${swift_build_args[@]}" --product conjet
swift build "${swift_build_args[@]}" --product "$DAEMON_BINARY_NAME"
swift build "${swift_build_args[@]}" --product "$PORT_HELPER_BINARY_NAME"
BUILD_DIR="$(swift build "${swift_build_args[@]}" --show-bin-path)"
if [ -f "$ROOT_DIR/jetstream/Cargo.toml" ]; then
  command -v cargo >/dev/null 2>&1 || {
    echo "cargo is required to build bundled Jetstream Rust VMM" >&2
    exit 1
  }
  cargo build --manifest-path "$ROOT_DIR/jetstream/Cargo.toml" --release --target-dir "$RUST_TARGET_DIR"
  "$ROOT_DIR/build-support/build-network-helper.sh" "$RUST_TARGET_DIR/release/$NETWORK_BINARY_NAME"
  (
    cd "$ROOT_DIR/buildkit-gateway"
    CGO_ENABLED=0 go build -mod=readonly -trimpath -ldflags='-s -w' \
      -o "$RUST_TARGET_DIR/release/$BUILDKIT_BINARY_NAME" ./cmd/conjet-buildkit-bridge
  )
  (
    cd "$ROOT_DIR/swarm-compatibility"
    CGO_ENABLED=0 go build -mod=readonly -trimpath -ldflags='-s -w' \
      -o "$RUST_TARGET_DIR/release/$SWARM_BINARY_NAME" ./cmd/conjet-swarm-companion
    if [ -n "$NATIVE_GUEST" ]; then
      GOOS=linux GOARCH=arm64 CGO_ENABLED=0 go build -mod=readonly -trimpath -ldflags='-s -w' \
        -o "$RUST_TARGET_DIR/release/$SWARM_PEER_BINARY_NAME" ./cmd/conjet-swarm-peer
      static_arm64_guest "$RUST_TARGET_DIR/release/$SWARM_PEER_BINARY_NAME"
    fi
  )
fi

rm -rf "$APP_BUNDLE"
mkdir -p "$APP_MACOS" "$APP_TOOLS" "$HELPER_MACOS" "$HELPER_TOOLS"
if [ -n "$AMD64_CORE_ASSETS" ]; then
  amd64="$APP_TOOLS/ConjetCoreAMD64"
  mkdir -p "$amd64/bin" "$amd64/share/lima"
  install -m 0644 "$AMD64_CORE_ASSETS/"{bzImage,conjet-core-amd64.raw.gz,conjet-core-amd64.json} "$amd64/"
  install -m 0755 "$AMD64_CORE_ASSETS/bin/limactl" "$amd64/bin/"
  install -m 0644 "$AMD64_CORE_ASSETS/share/lima/"{LICENSE,NOTICE,lima-guestagent.Linux-x86_64} "$amd64/share/lima/"
fi
mkdir -p "$APP_CONTENTS/Library/LaunchDaemons"
/usr/bin/ditto "$ROOT_DIR/build-support/dev.conjet.port-helper.plist" "$APP_CONTENTS/Library/LaunchDaemons/dev.conjet.port-helper.plist"

/usr/bin/ditto "$BUILD_DIR/$PRODUCT_NAME" "$APP_BINARY"
/usr/bin/ditto "$BUILD_DIR/conjet" "$APP_TOOLS/conjet"
/usr/bin/ditto "$BUILD_DIR/$DAEMON_BINARY_NAME" "$APP_TOOLS/$DAEMON_BINARY_NAME"
/usr/bin/ditto "$BUILD_DIR/$PORT_HELPER_BINARY_NAME" "$APP_TOOLS/$PORT_HELPER_BINARY_NAME"
/usr/bin/ditto "$BUILD_DIR/$PRODUCT_NAME" "$HELPER_BINARY"
/usr/bin/ditto "$BUILD_DIR/conjet" "$HELPER_TOOLS/conjet"
/usr/bin/ditto "$BUILD_DIR/$DAEMON_BINARY_NAME" "$HELPER_TOOLS/$DAEMON_BINARY_NAME"
/usr/bin/ditto "$BUILD_DIR/$PORT_HELPER_BINARY_NAME" "$HELPER_TOOLS/$PORT_HELPER_BINARY_NAME"
if [ -x "$RUST_TARGET_DIR/release/jetstream" ]; then
  mkdir -p "$APP_VMM_TOOLS" "$HELPER_VMM_TOOLS"
  /usr/bin/ditto "$RUST_TARGET_DIR/release/jetstream" "$APP_VMM_TOOLS/$VMM_BINARY_NAME"
  /usr/bin/ditto "$RUST_TARGET_DIR/release/jetstream" "$HELPER_VMM_TOOLS/$VMM_BINARY_NAME"
  /usr/bin/ditto "$RUST_TARGET_DIR/release/$NETWORK_BINARY_NAME" "$APP_VMM_TOOLS/$NETWORK_BINARY_NAME"
  /usr/bin/ditto "$RUST_TARGET_DIR/release/$NETWORK_BINARY_NAME" "$HELPER_VMM_TOOLS/$NETWORK_BINARY_NAME"
  /usr/bin/ditto "$RUST_TARGET_DIR/release/$BUILDKIT_BINARY_NAME" "$APP_VMM_TOOLS/$BUILDKIT_BINARY_NAME"
  /usr/bin/ditto "$RUST_TARGET_DIR/release/$BUILDKIT_BINARY_NAME" "$HELPER_VMM_TOOLS/$BUILDKIT_BINARY_NAME"
  /usr/bin/ditto "$RUST_TARGET_DIR/release/$SWARM_BINARY_NAME" "$APP_VMM_TOOLS/$SWARM_BINARY_NAME"
  /usr/bin/ditto "$RUST_TARGET_DIR/release/$SWARM_BINARY_NAME" "$HELPER_VMM_TOOLS/$SWARM_BINARY_NAME"
  if [ -n "$NATIVE_GUEST" ]; then
    for tools in "$APP_VMM_TOOLS" "$HELPER_VMM_TOOLS"; do
      install -m 0644 "$NATIVE_GUEST" "$tools/conjet-launchd-linux-arm64"
      install -m 0644 "$RUST_TARGET_DIR/release/$SWARM_PEER_BINARY_NAME" "$tools/$SWARM_PEER_BINARY_NAME"
      if [ -n "$NATIVE_CORE_ASSETS" ]; then
        mkdir "$tools/NativeCore"
        install -m 0644 "$NATIVE_CORE_ASSETS/"{Image,conjet-memd,conjet-reclaimd} "$tools/NativeCore/"
        install -m 0644 "$NATIVE_CORE_ASSETS/"{qemu-x86_64,qemu-COPYING,qemu-source.txt} "$tools/NativeCore/"
        install -m 0644 "$NATIVE_CORE_ASSETS/"{boot-image,volume.tar.gz} "$tools/NativeCore/"
        /usr/bin/ditto "$NATIVE_CORE_ASSETS/BootOCI" "$tools/NativeCore/BootOCI"
        install -m 0644 "$ROOT_DIR/build-support/native-core-kernel.sha512" "$tools/NativeCore/kernel.sha512"
      fi
    done
    if [ -n "$NATIVE_CORE_ASSETS" ]; then
      if [ -d "$NATIVE_CORE_ASSETS/BuildKitOCI" ]; then
        /usr/bin/ditto "$NATIVE_CORE_ASSETS/BuildKitOCI" "$APP_VMM_TOOLS/NativeCore/BuildKitOCI"
      else
        python3 "$ROOT_DIR/build-support/fetch-native-boot-layout.py" \
          "$APP_VMM_TOOLS/NativeCore/BuildKitOCI" --image buildkit
      fi
      /usr/bin/ditto "$APP_VMM_TOOLS/NativeCore/BuildKitOCI" "$HELPER_VMM_TOOLS/NativeCore/BuildKitOCI"
      printf 'native-docker\n' > "$APP_TOOLS/native-docker-default"
      printf 'native-docker\n' > "$HELPER_TOOLS/native-docker-default"
    fi
  fi
fi

/usr/bin/ditto "$ROOT_DIR/Sources/ConjetApp/Resources/AppIcon.icns" "$APP_RESOURCES/AppIcon.icns"
/usr/bin/ditto "$ROOT_DIR/Sources/ConjetApp/Resources/MenuBarIcon.png" "$APP_RESOURCES/MenuBarIcon.png"
/usr/bin/ditto "$ROOT_DIR/Sources/ConjetApp/Resources/AppIcon.icns" "$HELPER_RESOURCES/AppIcon.icns"
/usr/bin/ditto "$ROOT_DIR/Sources/ConjetApp/Resources/MenuBarIcon.png" "$HELPER_RESOURCES/MenuBarIcon.png"
chmod +x "$APP_BINARY" "$APP_TOOLS/conjet" "$APP_TOOLS/$DAEMON_BINARY_NAME" "$APP_TOOLS/$PORT_HELPER_BINARY_NAME" "$HELPER_BINARY" "$HELPER_TOOLS/conjet" "$HELPER_TOOLS/$DAEMON_BINARY_NAME" "$HELPER_TOOLS/$PORT_HELPER_BINARY_NAME"
if [ -x "$APP_VMM_TOOLS/$VMM_BINARY_NAME" ]; then
  chmod +x "$APP_VMM_TOOLS/$VMM_BINARY_NAME" "$HELPER_VMM_TOOLS/$VMM_BINARY_NAME"
fi

shopt -s nullglob
for resource_bundle in "$BUILD_DIR"/*ConjetApp*.resources "$BUILD_DIR"/*conjet_ConjetApp.resources; do
  if [ -d "$resource_bundle" ]; then
    rm -rf "${APP_RESOURCES:?}/$(basename "$resource_bundle")" "${HELPER_RESOURCES:?}/$(basename "$resource_bundle")"
    /usr/bin/ditto "$resource_bundle" "$APP_RESOURCES/$(basename "$resource_bundle")"
    /usr/bin/ditto "$resource_bundle" "$HELPER_RESOURCES/$(basename "$resource_bundle")"
  fi
done
shopt -u nullglob

cat >"$INFO_PLIST" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "https://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>$APP_NAME</string>
  <key>CFBundleIdentifier</key>
  <string>$APP_BUNDLE_ID</string>
  <key>CFBundleName</key>
  <string>$APP_NAME</string>
  <key>CFBundleDisplayName</key>
  <string>$APP_NAME</string>
  <key>CFBundleShortVersionString</key>
  <string>$APP_VERSION</string>
  <key>CFBundleVersion</key>
  <string>$APP_VERSION</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleSupportedPlatforms</key>
  <array>
    <string>MacOSX</string>
  </array>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key>
  <string>$MIN_SYSTEM_VERSION</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
PLIST

cat >"$HELPER_INFO_PLIST" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "https://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>$HELPER_NAME</string>
  <key>CFBundleIdentifier</key>
  <string>$HELPER_BUNDLE_ID</string>
  <key>CFBundleName</key>
  <string>$HELPER_NAME</string>
  <key>CFBundleDisplayName</key>
  <string>$HELPER_NAME</string>
  <key>CFBundleShortVersionString</key>
  <string>$APP_VERSION</string>
  <key>CFBundleVersion</key>
  <string>$APP_VERSION</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleSupportedPlatforms</key>
  <array>
    <string>MacOSX</string>
  </array>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key>
  <string>$MIN_SYSTEM_VERSION</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
PLIST

codesign_base=(--force --sign "$SIGNING_IDENTITY" --options runtime)
if [ "$SIGNING_IDENTITY" != "-" ]; then
  codesign_base+=(--timestamp)
fi

codesign_tool() {
  case "$(basename "$1")" in
    conjetd) /usr/bin/codesign "${codesign_base[@]}" --identifier dev.conjet.daemon --entitlements "$ENTITLEMENTS" "$1" ;;
    conjet-port-helper) /usr/bin/codesign "${codesign_base[@]}" --identifier dev.conjet.port-helper "$1" ;;
    *) /usr/bin/codesign "${codesign_base[@]}" --entitlements "$ENTITLEMENTS" "$1" ;;
  esac
}

codesign_plain() {
  /usr/bin/codesign "${codesign_base[@]}" "$1"
}

codesign_tool "$HELPER_TOOLS/conjet"
codesign_tool "$HELPER_TOOLS/$DAEMON_BINARY_NAME"
codesign_tool "$HELPER_TOOLS/$PORT_HELPER_BINARY_NAME"
if [ -x "$HELPER_VMM_TOOLS/$VMM_BINARY_NAME" ]; then
  codesign_tool "$HELPER_VMM_TOOLS/$VMM_BINARY_NAME"
  codesign_plain "$HELPER_VMM_TOOLS/$NETWORK_BINARY_NAME"
  codesign_plain "$HELPER_VMM_TOOLS/$BUILDKIT_BINARY_NAME"
  codesign_plain "$HELPER_VMM_TOOLS/$SWARM_BINARY_NAME"
fi
codesign_plain "$HELPER_BINARY"
codesign_plain "$HELPER_BUNDLE"
codesign_tool "$APP_TOOLS/conjet"
codesign_tool "$APP_TOOLS/$DAEMON_BINARY_NAME"
codesign_tool "$APP_TOOLS/$PORT_HELPER_BINARY_NAME"
if [ -n "$AMD64_CORE_ASSETS" ]; then
  codesign_plain "$APP_TOOLS/ConjetCoreAMD64/bin/limactl"
fi
if [ -x "$APP_VMM_TOOLS/$VMM_BINARY_NAME" ]; then
  codesign_tool "$APP_VMM_TOOLS/$VMM_BINARY_NAME"
  codesign_plain "$APP_VMM_TOOLS/$NETWORK_BINARY_NAME"
  codesign_plain "$APP_VMM_TOOLS/$BUILDKIT_BINARY_NAME"
  codesign_plain "$APP_VMM_TOOLS/$SWARM_BINARY_NAME"
fi
codesign_plain "$APP_BINARY"
codesign_plain "$APP_BUNDLE"

/usr/bin/xattr -cr "$APP_BUNDLE"
/usr/bin/codesign --verify --deep --strict "$APP_BUNDLE"
/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$INFO_PLIST" >/dev/null
/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$HELPER_INFO_PLIST" >/dev/null

printf '%s\n' "$APP_BUNDLE"
