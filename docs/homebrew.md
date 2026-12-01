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

The formula and cask can be installed together: the formula owns Homebrew's CLI
symlinks, and the cask owns `/Applications/Conjet.app`.

## Release Flow

Conjet uses semantic version tags for the production CLI/runtime:

```text
conjet-vX.Y.Z
```

The release manager signs the reviewed candidate through Xcode and staples the
notarized DMG. A signed tag binds that file's checksum to its source revision.
CI verifies the DMG, publishes the immutable release and opens a tap update PR.
See the [release commands](release.md#publishing-a-cloud-signed-dmg).

The DMG `bin/` directory must include `ConjetCoreVMM/Conjet Core` beside
`conjetd`; Homebrew cask launches the daemon through `bin/conjetd`, and the
daemon resolves the Jetstream VMM from that sibling directory. Binary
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
