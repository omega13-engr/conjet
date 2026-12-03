# Opt-in EROFS snapshot experiment

Implementation and evaluation in draft PR55; raw remains the default. Release,
production installation and promotion are held. Matched performance evaluation
is in progress: no speed improvement is claimed by this implementation increment.

## Implementation contract

`CONJET_NATIVE_SNAPSHOT_BACKEND=erofs` and an absolute
`CONJET_NATIVE_EROFS_TOOLS` directory opt a disposable Native engine into pinned
boot helpers. The directory contains `mkfs.erofs`, `fsck.erofs` and the versioned
`erofs-snapshot.json` manifest. Helpers are validated static ARM64 executables,
verified by SHA-256 and copied into the private boot archive. They are never
installed on the host. Missing/corrupt requested tools fail boot. A kernel without
registered EROFS/loop support explicitly selects raw fallback. Existing raw
snapshots are not automatically converted.

After the existing verified extraction, each new snapshot builds an uncompressed
4 KiB EROFS image, scans it with fsck, hashes and fsyncs it, and binds its descriptor
to the exact snapshot receipt. Both files live in the existing private transaction
and become visible through its sync/rename/directory-sync publication. A receipt
marker makes loss of either or both artifact files an error. Raw fallback also
validates existing EROFS artifacts; corruption never becomes a cache miss.

Read-only autoclearing loop mounts live outside the durable quota inventory.
Read-only layer views and private writable OverlayFS roots retain existing
whiteout/opacity/type and ownership semantics. Existing image/container leases
protect pruning; unleased union views are unmounted before their EROFS lowers.
Conversion reserves space before writing and enforces a helper output limit;
cancellation kills and reaps helpers. Memory policy is unchanged.

This first backend deliberately retains raw extraction for fallback and ancestry
processing. It consumes additional disk, still pays extraction cost, and performs
full artifact digest checks on reuse. It is not a direct OCI-to-EROFS converter.
The new binary supports switching back to raw; pre-feature binaries reject the
new receipt field, so an experimental disk is not a downgrade-compatible artifact.
Use isolated disks, not production data, during evaluation.

## Pinned assets and reproduction

[Identities](identities.json) binds Linux 6.12.86, the shipped config, test config,
parent/candidate guest, PostgreSQL archive and erofs-utils 1.8.10 at
`51b5939b5f783221310d25146e6a2019ba8129b6`. The test kernel preserves the existing
Conjet memory/bind patches and shipped config, adding EROFS filesystem, xattrs,
ACLs and security labels. LLVM 20.1.8 also emits the two compiler capability
flags `CC_CAN_LINK` and `CC_CAN_LINK_STATIC`. No shipping kernel manifest changed.

`build-support/build-erofs-prototype-assets.sh SCRATCH NEW_OUTPUT` is a one-shot
Linux build recipe. It needs ARM64 Linux, LLVM/Clang/lld 20.1.8, build tools,
autoconf/automake/libtool, curl, tar/xz, OpenSSL headers, flex/bison, file and Python.
[Package inventory](checks/builder-packages.txt) records the disposable Alpine
builder. Static helper linking needs libtool's `-all-static`; configure-time
`-static` alone produced dynamic helpers and was rejected. The isolated builder
and its temporary download proxy were stopped after the build.

Primary specifications: [kernel EROFS documentation](https://docs.kernel.org/filesystems/erofs.html),
[mkfs documentation](https://erofs.docs.kernel.org/en/latest/mkfs.html). Newer
features documented there are not assumed available in the pinned 6.12 kernel.

## Actual verification so far

Run individual real-kernel cases with `benchmarks/erofs-kernel-case.py`, passing
`--kernel`, `--init`, `--tests`, `--tools`, `--case`, and a new ExternalSSD
`--output`. Build the PID1 harness from `benchmarks/erofs-fixture-init.c` as a
static ARM64 Linux executable; compile the guest library test executable with
`cargo test --target aarch64-unknown-linux-musl -p conjet-launch-service --lib --no-run`.
Each case owns a new ext4 disk and networkless VM, and has a 15-second deadline
covering setup, execution, unmount, poweroff, descendant reaping and scratch removal.

Retained real results cover UID/GID/modes/hardlinks/symlinks, read-only mounts,
remount after store reopen, corruption and missing-artifact rejection; whiteout,
opacity and file-to-directory behavior beneath a private writable overlay;
conversion cancellation and unpublished cleanup; actual SIGKILL after sealing,
after snapshot sync, and after publication, followed by recovery and retry.
The no-sysfs boot capability regression is covered. See [checks](checks/).

The first mount attempt failed with EBUSY because a writable loop FD was held
across mount. The fixed implementation hands off to a read-only reference before
mounting. The failure remains in `kernel-mount-01.*`. An application pilot also
caught incorrect sysfs-based capability detection; Native does not globally mount
sysfs. Detection now uses registered kernel facilities in procfs.

These are process-fault and filesystem recovery checks, not physical power-loss
qualification. In-sync power interruption and storage-controller failure remain
unverified. The headless filesystem/backend change has no meaningful GUI screenshot
target; structured kernel/application receipts and measurement charts are its QA.

Retained serial logs normalize CRLF to LF and trailing whitespace; raw logs remain
in the QA scratch root during evaluation. No result text is removed.

## Retained-mount shutdown correction

The first full VM-restart check caught retained EROFS loop mounts pinning the
durable volume. Generation teardown now unmounts all boot-local read-only views
then EROFS lowers after workload owners exit, before closing the volume. It does
not prune retained snapshots. The reset/remount kernel regression passed; the
real PostgreSQL restart pilot then passed clean shutdown, binding recovery,
application persistence, pruning, 30s idle reclamation and final cleanup in
33.8 seconds. The interrupted [first cohort](first-cohort/README.md) is retained
and excluded from the corrected-binary cohort.

## Single-layer view correction

The unique-image pilot exposed Linux's requirement for at least two lower
directories in a read-only OverlayFS without an upper. A single EROFS snapshot
now uses a read-only bind in the view layout; the container still receives its
private writable overlay. The small regression passed in 0.515s total. The
exact flattened PostgreSQL layer passed its isolated creation fixture in 41.63s
including setup/cleanup (35.45s inside the guest), within the authorized 180s.
All four unique-image creates subsequently passed with four real EROFS mounts;
the pilot still failed the 30s idle gate, with clean shutdown/cleanup verified.

Raw fallback over existing EROFS snapshots preserves whiteout/opacity semantics
without mounting EROFS, verified in the 0.574s kernel case. The corrected guest's
default raw PostgreSQL path passed VM restart, application persistence, pruning,
idle reclamation and cleanup in 28.45s. These are pilot/regression receipts, not
part of the final timing cohort.

The source/config/toolchain recipe and measured artifact hashes are pinned. An
independent bit-for-bit rebuild was not performed; build timestamps are not
claimed reproducible.
