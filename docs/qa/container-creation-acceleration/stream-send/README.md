# Stream-send follow-up

SS-001 instruments the unchanged 64 KiB host payload loop. Each transferred layer
emits two bounded aggregates under `stream_payload_send`: `stream_source_read`
and `stream_socket_write`. They retain wall time, current-thread CPU, logical
`read_exact`/`write_all` call counts, successful bytes and failures. Counts are not
kernel syscall counts; bytes from a partially completed failing call are unknown.
Output is bounded by layer requests, not payload chunks. Trace loss and missing or
ambiguous request correlation invalidate qualified analysis.

Host `stream-request:<wire-id>` records join the unique guest
`<connection-id>:<wire-id>` within that container's host parent lineage. Request
IDs establish identity only: independent clocks are never aligned. Guest spans
and aggregates are nested work totals; they must not be summed as exclusive wall
coverage or added to host elapsed time. Non-CPU socket-write duration does not
identify whether guest computation, scheduling or transport caused the wait.
The existing durable verified ACK and timeline boundaries are unchanged.

The report command is `benchmarks/report-stream-send.py`. Its index describes a
small serial cold-create experiment, not the previous 42-case matrix. It checks
image/archive identities, same-binary trace controls, capacity, runtime cleanup,
production preservation and the 180-second fixture limit. `host-io.csv` and
`guest-requests.csv` join by request ID; `containers.csv` retains exclusive owner
coverage and independent client duration. Numbered SVG/PNG timelines retain the
previous fixed 20-second axis. No container start/readiness measurement is made.

## Qualification status

SS-001 passed four serial fresh-disk fixtures, 26.35–28.51 seconds including
cleanup. All reported zero loss, complete host/guest correlation, stopped
containers, no start events and unchanged production. The actual guest SHA256
`357b10f8ea262315bff97e20aa84a01af97ca79e3e63a795c5aa047f9b6d74e3`
is byte-identical to the retained CC final candidate. Guest inspection reports
Linux 6.12.86-conjet, ARM64 SHA2 available, and no EROFS registered.

| Workload | Detail create | Same-binary off | Observed difference |
|---|---:|---:|---:|
| shared | 11.255 s | 10.912 s | +0.343 s (+3.1%) |
| unique | 8.359 s | 8.108 s | +0.251 s (+3.1%) |

These are one-pair observations, not isolated stable instrumentation overhead.
Host resource samples cover import/create/inspection/cleanup, not create alone;
dynamic targets range from 448 to 4096 MiB. No RSS improvement is claimed.
The unique archive is byte-identical to the retained fixture. Shared tar packaging
changed (`569cf040ff26764d095a484cb1f1e913097ebfcdc9a8eb38d7703a333fcdce35`),
but all 34 source blobs were rehashed and the four config/layer identities are
unchanged; this archive stays fixed for the new comparisons.

Shared workload, seconds, sums within each container (requests can overlap):

| Image | Source read wall | Socket write wall | Socket write CPU | Correlated guest request CPU |
|---|---:|---:|---:|---:|
| pgvector/pgvector:pg18 | 0.021 | 2.624 | 0.139 | 4.444 |
| chum-mem-api:latest | 0.006 | 0.765 | 0.040 | 1.208 |
| chum-mem-web:latest | 0.012 | 1.882 | 0.079 | 4.192 |
| chum-mem-worker:latest | 0.001 | 0.079 | 0.005 | 0.468 |

Source-read time is small in this observation. Most socket-write wall time is
non-CPU, while correlated guest processing is substantial. This motivates the
bounded host-buffer comparison; it does not justify a receive/extraction pipeline
or identify a kernel/HVF cause. The following sections record the completed SS-002 and SS-003 decisions.

Focused checks: two native binary tests (bounded I/O success/failures, staging and
verified ACK correlation), 14 analyzer tests and four cohort validation tests
passed within 15 seconds each with cleanup. Rust formatting, Ruff and diff checks
pass. Build logs retain existing deprecation/Swift capture warnings. The initial
lib-test invocation matched zero tests and was excluded; the binary-test
invocations in `checks/` each executed one test.

![Shared baseline](baseline/timelines/ss001-shared-detail.png)
![Unique baseline](baseline/timelines/ss001-unique-detail.png)

Prior RSS/idle, historical EOF, EIO/in-sync/post-rename interruption and hardware
power-loss gates remain open. No production memory, concurrency or CPU policy has
changed. There is no app UI change; exported timeline previews are the meaningful
visual QA surface for this work.

## SS-002: keep the 64 KiB host buffer

A host-only 256 KiB candidate passed the two focused I/O/ACK tests and four
isolated fixtures. Only `Conjet Core` changed; the guest and all other measured
tool hashes are identical. Both arms use the same archive/image identities,
limits and checks. The candidate patch and signed binary hashes are retained in
`checks/`; it is not selected in product source.

| Workload / tracing | 64 KiB create | 256 KiB create | Change |
|---|---:|---:|---:|
| shared / detail | 11.255 s | 10.878 s | -3.3% |
| shared / off | 10.912 s | 10.879 s | -0.3% |
| unique / detail | 8.359 s | 8.445 s | +1.0% |
| unique / off | 8.108 s | 8.425 s | +3.9% |

Shared detailed creation fell 3.3%, but the same-binary trace-off comparison was
only 0.3% lower. Unique creation was higher with and without tracing. This single
pair does not establish a batching benefit or prove a regression; it provides no
consistent total-create gain to justify the extra 192 KiB per active send buffer.
Smaller logical call counts and changes to send/ACK partitions are insufficient.
No repeated runs were used to search for a favorable result. All four candidate
fixtures passed cleanup and production-preservation checks within 180 seconds.

![Shared 256 KiB](host256/timelines/ss002-shared-detail.png)
![Unique 256 KiB](host256/timelines/ss002-unique-detail.png)

SS-003 therefore compares gzip input buffering on the unchanged 64 KiB host.

## SS-003: keep current gzip buffering

The candidate replaced `flate2::read::MultiGzDecoder` plus its default outer
`std::io::BufReader` with `flate2::bufread::MultiGzDecoder` and one explicit 64 KiB
input buffer. The locked flate2 1.1.11 read adapter otherwise owns an internal
32 KiB buffer. This experiment changes input buffering, not miniz_oxide, SHA
acceleration, archive limits or publication/durability checks. It is retained as
`checks/ss003-candidate.patch`, not selected product code. Only the guest binary
changed relative to SS-001; the host remained 64 KiB.

| Workload / tracing | Current buffering | Single 64 KiB | Change |
|---|---:|---:|---:|
| shared / detail | 11.255 s | 11.473 s | +1.9% |
| shared / off | 10.912 s | 10.953 s | +0.4% |
| unique / detail | 8.359 s | 8.580 s | +2.6% |
| unique / off | 8.108 s | 7.765 s | -4.2% |

The shared workload has no total-create gain. The uncompressed control does not
execute the changed gzip path; its differing trace-on/off direction illustrates
run variation, not a gzip benefit. These single pairs cannot establish small
causal regressions or stable overhead. The existing buffering remains selected.

Shared guest counters, matched 321,317,203 compressed bytes and 1,010,710,528
decoded bytes in both arms:

| Nested operation | Current calls | 64 KiB calls | Current CPU | 64 KiB CPU |
|---|---:|---:|---:|---:|
| stream_compressed_read | 9,869 | 5,004 | 0.303 s | 0.275 s |
| compressed_sha256 | 9,869 | 5,004 | 0.195 s | 0.161 s |
| stream_decoded_read | 106,335 | 103,073 | 2.838 s | 2.851 s |
| stream_payload_write | 34,038 | 34,038 | 0.281 s | 0.261 s |

These CPU totals nest: decoded reads include compressed reads/hashing. They are
not additive. All 34 transferred requests per detailed shared+unique pair now
also require equal host payload bytes and correlated guest compressed-read bytes.
Seven focused candidate checks passed under individual 15-second deadlines:
large gzip refills with valid/malformed trailers and members, DiffID/atomicity,
malformed tar, length/digest/cancellation, next-frame preservation, staging/quota
cleanup, and decoded expansion/read-error propagation. They run in the ARM64
macOS test binary; actual Linux profiles verify valid image preparation, not all
Linux fault recovery. The enlarged gzip regression is retained on the selected
original buffer implementation. All four candidate fixtures passed cleanup and
production preservation within 180 seconds.

![Shared gzip 64 KiB](gzip64/timelines/ss003-shared-detail.png)
![Unique gzip 64 KiB](gzip64/timelines/ss003-unique-detail.png)

## SS-004 decision and limits

Do not add a receive/extraction pipeline on this evidence. In the baseline shared
sample, guest compressed reads total 0.552 s wall / 0.303 s CPU, including source
and staging work; nested decoded reads total 3.201 s wall / 2.838 s CPU. Host
socket-write waiting is much larger, but the clocks are independent and these
aggregates do not identify its critical-path cause. Neither bounded buffer
experiment demonstrated a consistent total-create gain. Additional overlapping
workers and buffers would add concurrency/memory/recovery obligations without an
established payoff. This is an evidence-gated defer decision, not a completed
pipeline implementation or proof that a pipeline could never help.

All 12 fixtures are cold **container creation only**, serial, with identical image
identities, two CPUs, a 4096 MiB ceiling and unchanged dynamic memory/concurrency
policies. No Compose up, readiness, install/release or production interruption
occurred. No runtime failure was retried or discarded. Import timings, resource
scope, client durations, Compose submission gaps, nested totals and unknown owner
coverage remain explicit in the receipts/CSVs/profiles. Previous EIO, power-loss,
RSS/idle and historical EOF gates remain open. No new performance improvement or
full-startup target is claimed.

## Final verification

The retained original gzip implementation passes the enlarged regression
(0.56 s test body, 1.07 s including runner/cleanup). All 18 Python analyzer/cohort
tests pass, including rejected ambiguous request IDs, partial counters, mismatched
host/guest bytes, overlapping fixtures, changed image identities and invalid
same-binary trace-off controls. All 48 report files reproduce byte-for-byte from
the retained receipts, with each report check under its 15-second deadline.
Numbered previews were visually inspected. Rust formatting, Ruff and diff checks
pass; graphify AST refresh preserves its untracked output. Twelve owned sockets
are absent and no QA executable remains running; per-fixture cleanup and unchanged
production assertions all passed. Scratch artifact removal is recorded separately
in `checks/scratch-cleanup.json` after cleanup.
