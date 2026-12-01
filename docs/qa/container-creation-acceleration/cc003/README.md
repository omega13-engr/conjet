# CC-003: gzip candidate measured, not adopted

Production source retains miniz_oxide. One Linux-only zlib-rs 0.6.8 candidate
passed focused correctness checks but did not demonstrate lower total creation
latency. The rejected candidate configuration, build/feature graphs, binary hashes,
raw receipts and fixed-scale previews remain reproducible here. Host binaries and
SHA acceleration were unchanged from CC-002 in both arms.

| Workload | Parent create | Candidate create | Parent decode/extract CPU | Candidate decode/extract CPU |
|---|---:|---:|---:|---:|
| shared gzip | 11.497 s | 13.366 s | 3.898 s | 3.232 s |
| unique uncompressed | 7.311 s | 7.850 s | 3.789 s | 3.948 s |

Shared nested decoded-read CPU fell from 2.833 to 2.180 seconds, with identical
1,010,710,528 decoded bytes. This read scope includes decoder and upstream reads/
compressed hashing; it is not pure decoder CPU. Parent-receipt/tree CPU rose from
2.370 to 3.489 seconds and reservation elapsed rose in the candidate. Those
observations do not establish a causal decoder regression or a critical path.
The uncompressed control was also slower. One pair is insufficient to separate
run variation from interactions; the plan requires a total-create improvement
before adoption, so the existing backend remains selected. No unchanged reruns
were used to search for a passing result.

All four fresh-disk fixtures passed exact correlation, zero trace loss, stopped
state/no start events, cleanup and unchanged-production checks within the approved
180-second limit. Runs were serial, two CPUs / 4096 MiB, same archive identities,
host tools and tracing, with no builds/graph refreshes concurrent. Import remains
separate. No full-startup or readiness measurement was performed.

[parent](parent/) and [candidate](candidate/) contain CSV, raw receipts, detailed
container JSON, schedules, guest phase totals and independent memory observations.
CPU scopes are nested; do not add them to wall partitions or align guest clocks.

![Parent shared](parent/shared.png)
![Candidate shared](candidate/shared.png)
![Parent unique](parent/unique.png)
![Candidate unique](candidate/unique.png)

## Correctness and decision

Five focused tests passed with the candidate backend, each under the enforced
15-second deadline with cleanup: corrupted gzip header/CRC/ISIZE/truncation/trailing
bytes, valid concatenated members, valid gzip and DiffID rejection, malformed tar,
length/digest/cancellation, and decoded expansion/read errors. The added gzip test
uses matching outer compressed hashes for corrupt bytes, ensuring decoder checks
cause rejection. Failed extraction leaves no snapshot or staging artifact.

Tests run in the ARM64 macOS test binary with explicit `sha2/asm,flate2/zlib-rs`;
actual Linux diagnostics independently verify known OCI digest identities. They
do not qualify Linux fault recovery. The added test is retained on miniz_oxide.
The candidate app is scratch-only and was never installed. Linux release build,
staged signature checks, Rust formatting and graph refresh passed. No lockfile
or validation policy changes were required. Prior memory, idle, historical EOF and
durability gates remain open. CC-004 next targets measured parent-metadata work.
