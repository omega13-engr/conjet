# Release Process

Conjet has two separate release lanes.

## Conjet App, CLI, and Daemon

Production runtime releases use semantic version tags:

```text
conjet-vX.Y.Z
```

Build candidates on reviewed main using the manually dispatched candidate workflow.
The release manager signs locally with Xcode, tests the packaged app, and signs a
Git record covering the final stapled DMG. Dispatch publication after staging those
exact bytes. See [Publishing a cloud-signed DMG](#publishing-a-cloud-signed-dmg).

Conjet 3.0.0 was authorized for ad-hoc signing. In that mode, persistent
privileged-port authorization is unavailable. The existing
sudo-authorized one-shot helper remains the fallback. After reviewing the known
limitations, the user explicitly requested publishing the current implementation.
Conjet 3.0.0 therefore documents the unresolved host-bind failure and unvalidated
authorized low-port path rather than claiming full production readiness.

The DMG contains:

- `Conjet.app`
- `bin/conjet`
- `bin/conjetd`
- `bin/ConjetCoreVMM/Conjet Core`
- `bin/ConjetCoreVMM/conjet-network`
- `bin/ConjetCoreVMM/conjet-launchd-linux-arm64`
- `bin/amd64-downloads.json` with the optional full-system AMD64 release pins
- an `/Applications` alias for drag-install users

The app keeps native ARM64 assets, including the Linux user-mode interpreter.
Both entry points use the same `amd64-downloads.json` in
`Contents/Resources/ConjetTools`. Keep the full-system files out of both
the app and DMG. Hybrid still requires the separate opt-in emulator.
Never replace an existing disk as part of the app upgrade.

The 3.2.15 publication job runs `build-support/prepare-amd64-downloads.sh
verified 3.2.15`. It verifies the immutable 3.2.14 DMG digest, extracts the
signed Lima controller and matched [guest](../guest/image/conjet-core/README.md#conjet-core-amd64),
and reproduces the two ZIP files pinned by the signed app. Supply a local
3.2.14 DMG as a third argument for an offline rehearsal. Publication checks
the hashes again before uploading both archives with the DMG. Confirm both
ZIP assets are present on the immutable release before updating Homebrew.

Later app releases reuse the catalog's version until the guest or controller
changes. For a new pair, build and sign the components, run
`python3 build-support/package-amd64-downloads.py SOURCE OUTPUT --generate-for VERSION`
and review the generated catalog. Update the pinned source in the preparation
script and verify both downloads before signing the new app and tag.

The formula installs the CLI tools and a keg-local app copy. The cask installs
`Conjet.app` into `/Applications`, which is the Homebrew-standard route for GUI
applications.

Source builds require Rust and Go 1.25 or newer alongside Swift/Xcode. The stage
script builds the pinned host networking helper with CGO enabled for native
macOS DNS, bundles it beside the VMM in both app copies, and signs it without
hypervisor privileges. The helper is an app-lane artifact; this networking change
does not require a new Core/kernel image.

The experimental native executable path bundles its own static Linux
supervisor as an app resource. The release workflow builds it from the
same revision with `rustup target add aarch64-unknown-linux-musl` and
`CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build
--locked --release --target aarch64-unknown-linux-musl -p
conjet-launch-service --bin conjet-launchd`. Pass the artifact to
the stage script with `--native-guest`. The native path uses the separately versioned, checksum-pinned native kernel
asset described below; legacy Core appliance releases remain separate.
See [experimental native execution](engineering/speed-release-scope.md).

### Native Docker default

CI and release staging build the static ARM64 Core memory helpers from
the same revision and verify the patched native Linux 6.12.86 Image from
`conjet-native-kernel-v1.0.0` against the checked-in SHA-512. The staged app, menu bar helper, and
DMG command-line payload carry the guest supervisor and the verified
native Core assets. The standalone executable command retains its
`--experimental` flag.

The native Docker candidate passed 71 compatibility cases on
`c8cc705`. The separate Kiri comparison passed 81 of 91 pairs. Its
incomplete pairs include public registry setup timeouts and Kiri OOM
verification failures. Benchmark scope and engine limits apply to any
release notes. [Qualification and results](engineering/docker-benchmark-results.md#speed-065-docker-29101-comparison)
The [installed 3.1.0 ad-hoc candidate](engineering/installed-native-compatibility.md)
passed all 71 frozen cases through the packaged Native Docker path.
Independent review and the production signing and notarization gates remain open.

Fresh packaged Apple Silicon profiles select `native-docker` through the
ordinary start path. Native profiles default to two vCPUs, a 2 GiB memory
ceiling, and a 16 GiB sparse disk. The CLI and app detect CPU and RAM
limits on the current Mac. Core owns dynamic admission and reclaim. The
package provides the verified Alpine OCI layout and a clean disk template
for first boot. The daemon owns the native VM and its Docker socket and
drains the guest on stop.

Existing profile settings and Docker appliance disks stay in place. To
change an engine, first stop that profile. `conjet start --runtime docker`
selects the appliance. To select Native Docker for an existing profile,
use `conjet start --runtime native-docker --cpus 2 --memory 2G --disk 16G`
with packaged boot assets on a fresh native disk. Omit `--disk` when
switching to Native Docker to preserve its existing size or use the
16 GiB template on first boot. The VMM grows
the sparse image under an exclusive lock and the bundled Linux guest
expands ext4 at boot. The maximum is the backing volume's total capacity
in whole GiB. A profile with a larger disk or higher CPU or RAM settings
may exceed the limits of older versions. Native Docker keeps its volume and image data
under the profile's `run/native-data` directory. Engine selection does
not convert or copy data between the two disks.

Before installing an older Conjet app, stop the profile and select the
appliance runtime. The older app can then open the original Docker disk.
The rollback rehearsal retained a named volume on the appliance and
verified each inactive engine's disk checksum during the switch.

The native scope covers Linux ARM64 and AMD64 public images from supported
registries, local image archives, named volumes and the Docker Buildx worker.
The x86_64 guest interpreter and license are pinned in
`build-support/native-qemu.sha256`. Verify the source notice and matching
upstream sources alongside the release artifacts. Check all three copies
of the interpreter, license and source notice in the app, helper and DMG
CLI payload. The full x86_64 system emulator is a separate, optional
Homebrew package. See [x86_64 setup](x86_64.md). Writable
container layers and local image aliases are scoped to a boot. Host binds
use owned directories inside `run/native-data/binds` when host mounts are
enabled. SSH, privileged containers and arbitrary registries continue to
require an appliance or a full x86_64 Docker VM. The native Docker
build API uses private copies of Docker 29.10.1 and Buildx 0.39.1 when
their installed checksums match the packaged pins.
Create named volumes before mounting them. Conjet 3.2.9 supports up to eight
native volumes per container, including at most one anonymous volume. Mount
targets must be distinct and cannot overlap.

If you may need to roll back, keep a backup of the stopped profile before
upgrading or test the upgrade in a separate profile. Conjet 3.2.8 cannot
restore containers with multiple volumes. It can also fail to open a native
layer store larger than 4 GiB, even after those containers are removed.
Conjet 3.2.9 sets the layer store limit to half the VM disk capacity, with a
minimum of 4 GiB and a maximum of 32 GiB.

Image pulls require an idle native guest.
Use Buildx with the pinned BuildKit worker for Native Docker CLI builds.
The desktop Dockerfile editor is available in Docker appliance profiles.

Release gates include fresh packaged compatibility, legacy rollback,
independent review, required CI, Developer ID signing, notarization,
stapling, and the final DMG checksum.

### Publishing a cloud-signed DMG

Configure these repository settings before the first release:

- Protect main and release workflows with review. Restrict creation, update and deletion
  of `conjet-v*` tags to authorized release managers.
- Set the Actions variable `CONJET_RELEASE_SSH_KEY` to the trusted release manager's
  Ed25519 **public** key (two fields, no comment). Keep the private key on the signing Mac.
- Configure the `production-release` environment with required independent approval,
  prevent self-review, and restrict deployments to main. Enable immutable releases
  and allow Actions to create tap pull requests.
- Create or link the private GHCR package `ghcr.io/omega13-engr/conjet/release-staging`
  on first push. Give this repository Actions **read** access to the package.
  Authenticate the signing Mac to GHCR for push and configure a local notarytool
  Keychain profile. CI needs no Apple credentials. Install ORAS on the signing Mac.

From reviewed main with the intended VERSION, run:

```sh
gh workflow run release-candidate.yml --ref main
```

Select its successful run ID and confirm its workflow, branch and commit. Set
`RELEASE_SIGNING_KEY` to the SSH signing key path and
`NOTARYTOOL_KEYCHAIN_PROFILE` to your configured local profile. In a clean checkout
of that run's exact revision, using a fresh output directory:

```sh
set -eu
commit=$(git rev-parse HEAD)
version=$(cat VERSION)
tag="conjet-v$version"
test "$(gh run view "$RUN_ID" --json headSha --jq .headSha)" = "$commit"
gh run download "$RUN_ID" -n "candidate-$commit" -D dist/candidate
ditto -x -k dist/candidate/candidate.zip dist/candidate
build-support/cloud-sign-macos-app.py dist/candidate/Conjet.app
build-support/create-macos-dmg.sh --dist-dir dist/cloud-signed --arch arm64 --version "$version"
base="conjet-$version-macos-arm64.dmg"
image="dist/cloud-signed/$base"
build-support/notarize-macos-dmg.sh "$image"
build-support/verify-release-dmg.sh "$image" "$version"
```

Complete installed qualification on that DMG. Then stage it and authorize
publication. Read the **manifest digest** from ORAS output. The SHA-256 in the
signed tag is separately computed from the final DMG itself.

```sh
registry=ghcr.io/omega13-engr/conjet/release-staging
(cd dist/cloud-signed && oras push "$registry:$commit" "$base:application/x-apple-diskimage")
digest=$(shasum -a 256 < "$image" | awk '{print $1}')
printf 'commit %s\nsha256 %s\n' "$commit" "$digest" |
  git -c gpg.format=ssh -c user.signingKey="$RELEASE_SIGNING_KEY" tag -s "$tag" "$commit" -F -
git push origin "refs/tags/$tag"
# Default is a hosted verification rehearsal.
gh workflow run release-conjet.yml --ref main -f version="$version" -f manifest="$MANIFEST_DIGEST"
# After the rehearsal passes, repeat with -f publish=true and approve the environment.
```

The verifier reads a single GHCR blob, checks its signed record, CodeChum identity,
bundled tools, app version, stapling and Gatekeeper. The protected job rechecks the
digest and tag, publishes the verified artifact, checks GitHub's immutable asset
digest and proposes the tap update. Review and merge that PR. For recovery after
publication, rerun the workflow with the same inputs. A different existing asset
fails verification. Never reuse an issued tag for different bytes.

## Conjet Core Jetstream Assets

Conjet Core Jetstream asset releases use their own semantic version tags:

```text
conjet-core-vX.Y.Z
```

The tag must match `guest/image/conjet-core/VERSION`.

Publishing a tag like `conjet-core-v0.1.0` runs
`.github/workflows/conjet-core-image.yml`. The workflow builds the ARM64
Jetstream Linux kernel `Image` plus the Conjet-owned Docker rootfs appliance
disk and publishes both asset triplets to a separate GitHub release. It does
not fetch an Ubuntu cloud image; the rootfs appliance is built by the Conjet
rootfs builder and is required for Docker-compatible Jetstream direct-kernel
boot.

Manual release:

```sh
gh workflow run conjet-core-image.yml \
  -f version=0.1.0 \
  -f kernel_version=6.12.86 \
  -f root_disk_gb=16
```

Before publishing Jetstream assets, rehearse the workflow commands in a local
Linux container and keep outputs under `/tmp`:

```sh
build-support/run-conjet-core-release-local.sh \
  --version "$(cat guest/image/conjet-core/VERSION)"
```

## Versioning

Use semantic versioning for both lanes:

- patch: bug fixes and small compatibility fixes,
- minor: new commands or backwards-compatible feature work,
- major: breaking CLI, config, or image compatibility changes.

Keep the two versions independent. A Conjet CLI release does not require a
Conjet Core image release, and a Conjet Core image release does not require a
Conjet CLI release.

## Local Release Simulation

Use ad-hoc signing for local packaging validation:

```sh
swift test
build-support/stage-macos-app.sh \
  --configuration release \
  --version "$(cat VERSION)" \
  --dist-dir dist \
  --signing-identity - \
  --entitlements build-support/conjet-release.entitlements
build-support/create-macos-dmg.sh \
  --version "$(cat VERSION)" \
  --dist-dir dist \
  --arch "$(uname -m)"
```

Ad-hoc DMGs are useful for early distribution and structure/signing-order
validation, but they are not Gatekeeper-notarized production distributables.
Production releases should use Developer ID signing, notarization, and stapling on the release manager’s Mac.

## AI-Assisted Release Work

Project-local Claude Code and Codex CLI agents and skills are available for
release, runtime, and macOS packaging work. See `docs/ai-agents-and-skills.md`
for the registry, expected trigger scopes, and validation rules.

## Runtime Updates

`conjet update` updates the active profile's Conjet Core boot assets from the
latest stable `conjet-core-vX.Y.Z` release, preserving the profile data disk.
HVF profiles fetch the matching custom Linux kernel and Docker rootfs appliance
from the same release and import them as Jetstream direct-kernel boot assets. A
fresh `conjet start` uses the same resolution path automatically when the active
profile has no VM manifest yet, so a Homebrew cask install does not require a
manual `conjet update` first.
If Conjet is running, the command stops it before replacing the boot image and
starts it again after the update. Use `--no-restart` to leave the runtime
stopped, or `--restart` to start it even when it was previously stopped.

`conjet restart` performs the matching stop/start lifecycle operation for the
active profile, prunes runtime cache before shutdown when Conjet Core is running,
and accepts the same configuration flags as `conjet start`.


## Native kernel assets

`conjet-native-kernel-v1.0.0` contains the FIX-006-patched Linux 6.12.86 ARM64
Image, independently of the legacy Core appliance release. Packaging downloads
`conjet-linux-6.12.86-aarch64-Image` from that release and checks
`build-support/native-core-kernel.sha512`. Staging repeats the checksum check;
old kernels are rejected. `build-support/native-core-kernel.json` records its
source/config/image and patch hashes. Preserve the release bytes: new builds
require a new asset version and reviewed pin, even if Linux's version is unchanged.

The v1.0.0 asset is the exact isolated Conjet Native build used for FIX-006's
passing raw file-watch proof. Its release includes the build manifest and resolved
configuration. It is not a new Core Docker rootfs release and must not change the
legacy appliance's Core v1.3.1 selection. Conjet 3.1.3 must bundle the patched
kernel with the matching guest and host from reviewed main. A kernel-asset release
alone does not qualify or publish the macOS app.
