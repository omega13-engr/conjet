# CC-007: flush-path audit and focused host checks

The selected backend remains layer-local directories with the existing receipt
format. CC-002 changes hashing; CC-004 changes transient metadata reconstruction.
Neither changes storage writes, barriers, rename order, ACK order or the virtio
block implementation. No new persistent index or EROFS transaction is introduced.

## Actual selected flush path

Guest preparation synchronizes required payload/metadata, the retained blob and
blob directory, then `syncfs` before snapshot publication. It renames the private
transaction and synchronizes the snapshots directory before returning success.
Errors propagate. The virtio block FLUSH request dispatches to
`RawBlockDevice::flush`, which calls `File::sync_data()` and converts any error to
virtio I/O error. The installed Rust 1.100.1 standard-library source on this host
implements Apple data synchronization using `fcntl(F_FULLFSYNC)`, retrying EINTR
and propagating other failures. The installed macOS SDK defines that command as
51. Source/toolchain hashes are retained in [source-provenance.json](source-provenance.json).
The same implementation is visible in the
[pinned Rust source](https://github.com/rust-lang/rust/blob/20ddd01716a87c0fcf06ae4752d85a4abc15bcdf/library/std/src/sys/fs/unix.rs).
No weaker host flush was found and no barrier is removed or added.

This is source/toolchain auditing plus focused execution, not a hardware persistence
measurement or syscall trace of every VM write. It cannot prove that the storage
controller honors power-loss guarantees.

## Focused verification

The existing virtio test claimed write/flush/readback but only submitted a write.
It now submits an actual VIRTIO_BLK_T_FLUSH request, checks the returned status, and
reads back the bytes. It passed in 0.332 seconds including cleanup. A new unit case
uses a valid socket descriptor, whose kernel data-sync operation fails, and verifies
that the real flush method returns I/O error; it passed in 0.452 seconds. This is
an actual unsupported-descriptor sync failure, not an injected EIO or ENOSPC claim.
Both ran under the enforced 15-second total deadline. No product fault switch,
invalid descriptor, installed binary or running production process was used.

The prior [ST-004 storage fault receipts](../../streamed-layer-preparation/st004/README.md)
retain actual filesystem ENOSPC, pre-blob and post-sync/pre-rename SIGKILL rollback,
recovery and VM-restart byte verification. Those boundaries and storage publication
code are unchanged; the full fault suite was not repeated per metadata edit.
Cancellation, corrupted-parent and failed-stream cleanup were rerun in the focused
CC-002/004 checks. Rust formatting, test compilation and diff review passed.

## Open qualification

Interruption inside synchronization, post-rename/pre-directory-sync failure, specific
EIO injection, abrupt VM/power failure and hardware power loss remain unqualified.
No index-publication fault case is claimed because no index was shipped. These are
explicit remaining gates, not passed checks or evidence that historical EOF is fixed.
No extra performance run is required for test-only changes to an unchanged product
flush path; final creation comparisons use the same staged host binaries.
