# CC-001: creation-only baseline

This increment adds measurement isolation, not an optimization. PR #55 stays draft.
Both fresh-disk fixtures passed within the approved 180-second total deadline,
including verified cleanup and unchanged production. Only Compose `create` runs;
all four inspected containers remain `created`, with no start events. Import is
separate. The existing two-vCPU / 4096 MiB configuration and four service specs are
preserved. No application readiness or full-startup target is qualified.

## Results

| Workload | Import | Compose create | Fixture including cleanup |
|---|---:|---:|---:|
| shared | 8.112 s | 14.720 s | 30.409 s |
| unique | 8.061 s | 11.628 s | 29.382 s |

One sample per workload establishes the new boundary only. The unique diagnostic
overlapped a graphify metadata refresh; it is not an uncontended acceptance sample.
Final paired runs must exclude that activity. No performance improvement is claimed.

[Per-container CSV](containers.csv), [guest phases](guest-phases.csv), and
[scheduling](schedules.csv) preserve independent client/host/guest evidence.
Owner spans still exclude server HTTP parsing and response serialization/write.
The bounded Unix observer measures its upstream HTTP connect/request through full
response read; Compose buffering and proxy overhead remain in CLI duration.
Client-minus-owner is a duration difference, never clock alignment or exclusive
HTTP attribution. Streaming overlaps are partitioned once on the host; guest
nested totals are not added to host wall coverage. Complete correlation and zero
trace loss are required for PASS. Cold state is inspected before importing into
fresh guest storage. Reuse/restart reuse remain later CC-005/008 work.

![Shared owner timeline, 20-second scale](shared.png)
![Unique owner timeline, 20-second scale](unique.png)

## Actual guest features and input provenance

Both actual guests report `aarch64`, kernel `6.12.86-conjet`, SHA2 HWCAP true,
and EROFS not registered. The resolved Linux dependency graph is retained in
[cc001-guest-features.txt](cc001-guest-features.txt): sha2 0.10.9 has no `asm`
feature and therefore selects software hashing on ARM64; flate2 1.1.11 selects
miniz_oxide. Backend selection was checked against the exact local pinned source.
CC-002 will enable runtime-dispatched SHA only for Linux, preserving software fallback
and the macOS host backend. An absent registered EROFS filesystem is not permission
to upgrade the kernel; CC-006 remains gated.

The shared archive was reconstructed from verified retained blobs; its packaging
SHA differs from older reports, but all four config/layer identities match.
[Provenance](archive-provenance.json) records the exact identities. The unique
archive SHA is unchanged: `49af78eda23e60ed03037385fcde91aa8e4b88c2bb43dfb056b2019f97c4cb9d`.
All subsequent paired runs must hold these archives constant. Raw receipts retain
host/guest/tool hashes, capacity, sampled memory and cleanup evidence.

## Validation and limitations

Six focused observer/harness tests passed in 0.237 seconds including cleanup;
ten attribution tests passed in 0.458 seconds. The enforced runner allows 13 seconds
execution and reserves two seconds for process-group kill/reap, within the
15-second total. Tests cover request correlation, secret omission, incomplete-body
cancellation, no start/up/exec/run path, running-state rejection, cleanup, missing
client attribution and invalid durations. Ruff and diff whitespace checks passed.
The staged host and Linux guest release builds passed. Existing compiler warnings
remain; none were suppressed. Graphify metadata is preserved outside this commit.
There is no changed interactive UI; timeline previews document the measured surface.

Prior memory attribution, idle convergence, unexplained historical EOF and hardware
power-loss/in-sync interruption gates remain open. This increment does not qualify
the proposed cold <5 s, warm <1 s full-startup targets or Kiri superiority.
