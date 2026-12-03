# Opt-in startup instrumentation

This increment changes observation only. It preserves validation, filesystem operations,
admission, memory limits and production defaults. `CONJET_PROFILE_STARTUP=1` enables
detailed profiling; `CONJET_TRACE_STARTUP=1` enables the existing coarse host trace.
The private benchmark's `--startup-tracing off|coarse|detail` controls these flags;
the staged Swift launcher forwards them to its private runtime child.

Each import and guest request has process/thread identity, OS monotonic timestamps,
thread CPU, parent IDs and an outcome. Guest connection/request IDs and upload
transfer/offset IDs link to host request records; manifest, blob and snapshot-chain
subjects link image/layer work. Legacy host spans retain their process-relative
clock and explicitly unclassified scope-exit outcome. Do not align that clock
with the absolute OS monotonic timestamps or the guest's independent clock.

Host phases cover import-ledger waiting, manifest/config checks, stored blob hash,
decode/spool/DiffID, archive parsing, history application, metadata validation and
receipt publication. Guest phases additionally cover upload writes, blob commit,
reservation/coordination waits, parent receipt/tree reconstruction, inherited-file
indexing, filesystem construction, synchronization and atomic publication.
Repeated reads, hashes, writes, mkdir/symlink/hardlink operations, new-file copies,
ownership/permission calls and receipt serialization carry counts and byte totals.
Some metadata counters use items rather than bytes. A zero byte field on a
phase or filesystem-entry operation means no byte counter is attached there;
use its enclosed read/write/hash counters for byte work. Partial bytes from a
failed write are not reconstructed. Failed operations are counted;
a successful request is not assumed to make every nested scope successful.

The host `diffid_hash` operation label comes from a shared digest writer: beneath
`decode_spool_diffid` it hashes decoded bytes, while beneath `import_request` it
hashes archive blob spool writes. The parent-phase breakdown disambiguates them.

Repeated operations aggregate beneath their current phase. Their first/last time
is an envelope, not a contiguous interval. Nested operations overlap: for example,
a new-file copy includes reads, hashes, writes and ownership/permissions. Never add
these categories to claim an end-to-end contribution. Elapsed minus thread CPU is
observed off-CPU time with an unclassified cause.

Linux guest requests sample bounded `/proc/diskstats` every 50 ms on a request-scoped
thread; the thread is stopped and joined before returning the report. Phase boundaries
also capture disk counters. Upload chunks use boundary snapshots without spawning a
sampler thread per chunk. Only whole `vd*` disks are included (up to 16; 64 KiB input
bound). These counters include concurrent guest work. Samples can miss transient
queue peaks and are not per-request latency distributions. Disk sector counts use
512-byte sectors. Host filesystem device attribution is not supplied.

Each request caps records at 1,024 and serialized row payload at 512 KiB. Reports
are paged below the unchanged 16 KiB wire limit. The service retains at most 16
reports, bound to their authenticated connection; draining the last page or
connection cleanup releases them. Replacement, overflow, failed sampling and
stack mismatches are explicit. Host output retains its 4,096-record cap and emits
a shutdown footer with attempted/emitted/dropped/write-error counts.

`analyze-startup-profile.py` rejects failed/unclean fixtures, missing footers,
loss, incomplete/duplicate pages, mismatched metadata, missing parents, unavailable
CPU, unavailable disk samples, and undrained guest reports. The successful pilot
recorded 919 records, no loss/stack/sampling errors, both vda/vdb, 40.602 seconds
including cleanup, and unchanged production state. Earlier pilots found an omitted
launcher flag and unavailable sysfs interface; neither qualifies detailed attribution.

Limitations: error responses do not currently carry a profile-page handle, so this
qualification covers successful startup. The next request detects replacement of
an undrained report. Legacy spans have unclassified outcomes. Existing native status
and shutdown surfaces expose no phase-correlated HVF exit or wakeup counters; no
hypervisor/kernel cause can be established from these elapsed-time measurements.
No affected UI surface exists: this increment changes internal telemetry and an
offline benchmark, so runtime receipts replace new screenshot QA.

Focused release verification: 98 guest tests, 154 native tests, 136 Core tests
passed (two existing Core tests ignored); each case used a 15-second wall deadline
with descendant cleanup. Six detailed analyzer tests and six retained-audit tests
passed. Linux guest release compilation and native Swift app staging passed.
Strict Linux Clippy remains blocked solely by the existing eight-argument
`exec_fixture::execute` warning; no check was disabled. Ruff and diff whitespace
checks passed. Paired live overhead results are recorded separately.
