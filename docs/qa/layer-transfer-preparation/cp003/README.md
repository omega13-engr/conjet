# CP-003 — immutable local layers and read-only composed views

Version-two receipts store validated layer changes and physical extents instead of repeating the complete namespace. Extraction creates changed entries and required ancestor directories. Final merged-tree validation remains; inherited data resolves to immutable physical origins. A read-only OverlayFS view is rebuilt at image publication/recovery outside persistent storage, so quota inventory never counts a mounted union tree. Containers retain their existing private upper/work directories and hardlink copy-up preparation.

Version-one full snapshots remain readable and are used as checkpoints for whiteouts/opaque directories, inherited or indirect hardlinks, type replacements and the 16-lower limit. Checkpoints resolve inherited files through raw physical ancestors without mutating them. Newest-first lower ordering is bounded below the kernel mount-option page limit for the fixed guest store path. Prune retains referenced ancestry, unmounts unused views without lazy detach, and then removes raw snapshots. Existing unsupported archive/xattr behavior is unchanged. Wire capabilities and old-guest transfer behavior are unchanged; this does not promise that an older guest can downgrade a disk containing new version-two receipts.

The kernel permits read-only multi-lower mounts and OverlayFS lower filesystems; the live fixture qualifies the selected kernel and nested private-upper path. [Linux OverlayFS documentation](https://docs.kernel.org/filesystems/overlayfs.html).

Nineteen focused layer/format/reservation cases passed in 3.316 s including cleanup. They cover slash-bounded subtree replacement, file/symlink/hardlink semantics, compact extraction, no inherited namespace, old checkpoint reads, delta ancestry, whiteout/opaque fallback, inherited hardlinks, 16-lower checkpoints, malformed metadata, corruption, ownership policy, cancellation, quota and restart/prune retention. Seven report tests passed; Ruff passed. Linux release compilation and Swift staging passed. Clippy still stops on the pre-existing eight-argument `exec_fixture::execute`; no new lint diagnostics were reported.

A live fixture passed in 48.663 s: an existing lower hardlink pair stayed linked after a private write, a second container retained original bytes, a fresh launch after VM restart retained those bytes, private paths stayed isolated, image bindings recovered and unused snapshots pruned. Production was unchanged and cleanup complete. Its restart rotated trace logs, so `isolation-restart-prune.json` is correctness evidence only; the attribution analyzer rejects the incomplete correlations. The final candidate concurrency check passed in [CP-005's isolated control fixture](../final/README.md).

The first single-boot diagnostic exposed a regression: filesystem work improved but replay repeatedly scanned the complete tree per inserted file. That receipt is retained as `initial-regression.json`. Replacing that scan with an ordered slash-bounded descendant range preserves all validation and replacement semantics. The subsequent diagnostic is `shared-diagnostic.json`.

| Metric | Baseline detailed median | Initial delta diagnostic | Revised diagnostic |
|---|---:|---:|---:|
| Import | 7.957 s | 7.440 s | 6.673 s |
| Cold Compose | 24.799 s | 25.914 s | 22.000 s |
| Import + cold | 32.148 s | 33.354 s | 28.674 s |
| Guest filesystem construction | 8.719 s | 5.763 s | 4.982 s |
| Parent receipt/tree work | 0.844 s | 4.885 s | 2.483 s |
| Receipt serialization/sync | 3.285 s | 1.003 s | 0.971 s |
| Inherited hardlinks | 131,602 | 23,971 | 23,971 |

The revised run passed in 39.187 s including cleanup, with 1,349 records, zero loss/stack/sampling errors, no OOM flags and unchanged production. Same four image config/layer identities, two CPUs and 4096 MiB; dynamic memory unchanged. Shared archive reconstruction provenance is retained in CP-001. The range operation also improves host history application; import changes are not attributed solely to guest extraction. Single samples are diagnostics; final repeated comparison remains CP-005. The historical EOF is not claimed fixed.

![Revised shared host-only timeline](timeline.svg)

The remaining extraction hash consumed 2.886 s elapsed / 2.859 s CPU over 990,563,490 bytes. Its digest is discarded; CP-004 will remove that redundant computation while preserving required stored-blob/DiffID verification, bounded random-access spool, exact extent lengths, cancellation and durable publication. No application UI changed; runtime receipts and timelines are the relevant evidence.
