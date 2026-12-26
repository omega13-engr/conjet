# Homebrew Tap

Conjet is installed through the Homebrew tap:

```sh
brew tap omega13-engr/conjet https://github.com/omega13-engr/conjet.git
brew install conjet
```

The explicit URL keeps the tap pointed at the Conjet repository. The formula
installs the `conjet` and `conjetd` command-line tools and keeps a
keg-local copy of `Conjet.app` under:

```sh
open "$(brew --prefix conjet)/Applications/Conjet.app"
```

Install the visible macOS app into `/Applications` with the cask:

```sh
brew install --cask omega13-engr/conjet/conjet
```

The formula and cask both provide the CLI symlinks. Choose the cask to run
the CLI and daemon from the installed app bundle.

## Optional full x86_64 guest

The Apple Silicon package includes the guest interpreter for AMD64 containers.
Starting with 3.2.15, Homebrew installs the native ARM64 assets and a small
catalog. The first `conjet start --arch x86_64` downloads verified full-system
components. A saved direct-boot disk reuses its existing kernel and filesystem.
Legacy firmware profiles retain their original boot path across upgrades.
To boot a full x86_64 Linux kernel, install the additional tools described
in [x86_64 setup](x86_64.md). Full-system TCG defaults to the
`conjet-qemu` formula, which builds an
x86_64-only system emulator from the pinned QEMU source. It installs as
`conjet-qemu-system-x86_64` alongside Homebrew QEMU. The regular Conjet
formula and cask have no additional host dependencies for AMD64 containers.

## Release Flow

Conjet uses semantic version tags for the production CLI/runtime:

```text
conjet-vX.Y.Z
```

The release manager signs the reviewed candidate through Xcode and staples the
notarized DMG. A signed tag binds that file's checksum to its source revision.
CI verifies the DMG, publishes the immutable release and opens a tap update PR.
See the [release commands](release.md#publishing-a-cloud-signed-dmg).

The cask links `conjet` and `conjetd` from
`Conjet.app/Contents/Resources/ConjetTools` in the configured app directory.
This keeps the VMM and BuildKit helper inside the notarized app when the
daemon resolves its sibling tools. The DMG also carries a standalone
`bin/` directory with `ConjetCoreVMM/Conjet Core` beside `conjetd`. Binary
packages also carry the static Linux supervisor beside the VMM. Native
Core assets include the checksum-pinned patched native Linux kernel and static
memory helpers. The native kernel has a separate asset release; the legacy Core
appliance remains on its existing version.
[Runtime scope](engineering/speed-release-scope.md)

## Developer Builds

Install the latest source build from the tap with:

```sh
brew install --HEAD conjet
```

The benchmark package is intentionally not installed by Homebrew. Run benchmarks
from a source checkout:

```sh
swift run --package-path benchmarks conjet-bench --help
```
