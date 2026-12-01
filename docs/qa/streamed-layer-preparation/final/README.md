# Streamed layer preparation — matched final profile

PR #55 remains draft. Verified streamed preparation and reusable layer semantics are implemented. The matched Native measurements below show observed latency changes; memory acceptance, eventual idle reclamation after pressure, and the historical unexplained EOF remain open. These are not Kiri measurements or release qualification.

See the [implementation plan](../../../engineering/streamed-layer-preparation-plan.md), [ST-001 extraction](../st001/README.md), [ST-002 semantics](../st002/README.md), [ST-003 transport](../st003/README.md), and [ST-004 recovery/memory evidence](../st004/README.md).

## Conditions and boundaries

Three fresh-disk detailed samples per shared and flattened-unique workload, plus one trace-off control per workload, use the same final staged binaries, two CPUs, 4096 MiB and pinned client tools. Runs were serial, under the approved 180-second total fixture deadline including cleanup. A separate warm/concurrency fixture is excluded from cold statistics. Same image/config identities are checked against the [identity map](../identities.json). The unique archive hash exactly matches the original baseline; shared archive packaging was reconstructed from the same verified image blobs.

The original and CP-005 cohorts are retained Native receipts, not contemporaneously randomized trials. Fresh CP-005 reference runs with the new memory observer are reported separately in ST-004. Host background conditions and compression varied; three samples do not establish confidence bounds. All eight final performance/control fixtures passed, retained identical binary hashes, and reported cleanup complete and production unchanged.

Host owner spans start after HTTP parsing and end before response serialization/write. Guest spans are correlated by request IDs but never placed on the host clock. Streaming reception, decode and extraction overlap: combined stream coverage is partitioned once into send/backpressure, acknowledgement/preparation and residual control time. The final binding RPC is not the entire guest preparation cost. Nested work totals must not be added to exclusive coverage.

## Startup timing

| Workload | Metric | Original median | CP-005 median | Streamed median | Streamed range | Change vs CP-005 |
|---|---|---:|---:|---:|---:|---:|
| shared | import | 7.957 s | 7.724 s | 7.288 s | 7.047–7.340 s | -5.6% |
| shared | cold | 24.800 s | 18.900 s | 18.550 s | 18.459–19.053 s | -1.9% |
| shared | combined | 32.148 s | 26.712 s | 25.799 s | 25.596–26.342 s | -3.4% |
| unique | import | 8.039 s | 7.482 s | 7.197 s | 7.192–7.449 s | -3.8% |
| unique | cold | 27.004 s | 20.389 s | 15.554 s | 14.935–15.666 s | -23.7% |
| unique | combined | 35.044 s | 28.179 s | 22.751 s | 22.384–22.857 s | -19.3% |

Cold means Compose up; combined is the fixture load-to-ready duration. Independently computed medians are not additive.

## Same-binary trace-on/off observations

| Workload | Detailed cold median | Trace-off cold | Difference | Detailed combined median | Trace-off combined |
|---|---:|---:|---:|---:|---:|
| shared | 18.550 s | 17.660 s | +0.890 s | 25.799 s | 25.090 s |
| unique | 15.554 s | 14.986 s | +0.567 s | 22.751 s | 22.201 s |

These are observed differences against one off control per workload, not a precise causal overhead estimate. Both modes use the same host memory observer; guest detailed memory/device sampling is enabled only in detailed mode. The optional VM map runs after startup measurement and sampler closure.

## Per-image creation attribution

All values below are median seconds. Guest CPU sums correlated request CPU once; guest wall minus CPU is unclassified off-CPU time, not an I/O, scheduler or HVF diagnosis.

| Workload / image | Original owner | CP-005 owner | Streamed owner | Streamed host CPU | Streamed guest CPU | Guest wall − CPU |
|---|---:|---:|---:|---:|---:|---:|
| shared / pgvector/pgvector:pg18 | 10.448 | 7.224 | 6.856 | 0.181 | 6.368 | 0.397 |
| shared / chum-mem-api:latest | 3.019 | 2.115 | 2.035 | 0.053 | 1.805 | 0.199 |
| shared / chum-mem-worker:latest | 0.593 | 0.463 | 0.621 | 0.011 | 0.548 | 0.031 |
| shared / chum-mem-web:latest | 7.337 | 5.661 | 5.686 | 0.110 | 5.246 | 0.392 |
| unique / pgvector/pgvector:pg18 | 9.801 | 7.547 | 4.963 | 0.476 | 4.262 | 0.683 |
| unique / chum-mem-api:latest | 3.976 | 2.816 | 1.897 | 0.183 | 1.679 | 0.182 |
| unique / chum-mem-worker:latest | 5.301 | 3.219 | 2.697 | 0.165 | 1.784 | 0.860 |
| unique / chum-mem-web:latest | 9.318 | 6.171 | 4.701 | 0.318 | 3.694 | 0.956 |

| Workload / image | CP transfer | CP preparation RPC | Stream metadata transfer | Combined stream | Final binding RPC | Trace drain | Other owner coverage |
|---|---:|---:|---:|---:|---:|---:|---:|
| shared / pgvector/pgvector:pg18 | 0.989 | 6.195 | 0.005 | 6.372 | 0.456 | 0.019 | 0.008 |
| shared / chum-mem-api:latest | 0.335 | 1.696 | 0.003 | 1.725 | 0.284 | 0.007 | 0.026 |
| shared / chum-mem-worker:latest | 0.061 | 0.361 | 0.004 | 0.249 | 0.330 | 0.005 | 0.028 |
| shared / chum-mem-web:latest | 0.659 | 4.941 | 0.004 | 4.691 | 0.923 | 0.015 | 0.029 |
| unique / pgvector/pgvector:pg18 | 3.005 | 4.530 | 0.004 | 4.832 | 0.115 | 0.006 | 0.006 |
| unique / chum-mem-api:latest | 1.200 | 1.556 | 0.002 | 1.767 | 0.092 | 0.004 | 0.028 |
| unique / chum-mem-worker:latest | 1.321 | 1.829 | 0.003 | 2.526 | 0.116 | 0.005 | 0.037 |
| unique / chum-mem-web:latest | 2.408 | 3.531 | 0.004 | 4.406 | 0.245 | 0.006 | 0.040 |

The category medians need not sum to the median owner duration. Every individual sample partitions owner duration exactly. [containers.csv](containers.csv) retains all 72 per-container rows; [guest-phases.csv](guest-phases.csv) contains exclusive guest span coverage and separately labeled nested CPU/wall/count/byte totals. The per-sample container JSON files preserve every correlated request and missing boundary.

## Submission gaps and concurrency

[schedules.csv](schedules.csv) records owner-entry deltas, idle gaps/union/envelope and peak active creates separately from per-container work. These are server owner-entry proxies after parsing; Compose submission timestamps are unavailable. CLI duration minus the owner envelope is a duration difference, not aligned clocks or exclusive HTTP overhead. Overlap does not prove critical-path causation.

## CPU and memory

| Workload | Original sampled RSS | CP-005 sampled RSS | Streamed sampled RSS | Streamed footprint | CP-005 host process CPU | Streamed host process CPU |
|---|---:|---:|---:|---:|---:|---:|
| shared | 2.831 GiB | 3.339 GiB | 2.793 GiB | 2.776 GiB | 25.370 s | 25.700 s |
| unique | 3.954 GiB | 5.024 GiB | 4.887 GiB | 5.044 GiB | 31.570 s | 27.900 s |

RSS and footprint peaks may occur at different samples. Per-process peaks must not be added. All final detailed host observations report zero process/footprint/native-memory sampling errors and no dropped memory samples. Guest memory samples are global/process counters, not per-request allocations; host and guest origins are never aligned.

The fresh unique CP-005 reference had substantial process compression at peak RSS, whereas some streamed peak-RSS observations had none. Its end VM map and the candidate end map show a 4 GiB shared mapping and much smaller malloc zones, but do not reconcile the full accounted footprint or identify peak-time allocations. End observations cannot explain peak residency retrospectively. Original receipts have no equivalent footprint/compression-at-peak measurements. The no-memory-regression acceptance gate therefore remains open; the RSS table alone is insufficient to accept or reject a causal explanation.

## Bytes, guest memory and warm/concurrency checks

| Workload | Compressed bytes hashed/retained | Decoded bytes hashed/read | Regular payload bytes written | Metadata-upload hash bytes |
|---|---:|---:|---:|---:|
| Shared | 321,317,203 | 1,010,710,528 | 990,563,490 | 31,894 |
| Unique | 1,143,623,680 | 1,143,623,680 | 1,118,971,111 | 4,169 |

The final traces retain one compressed verification/retention pass and one decoded verification/extraction pass. Hash, decoder, payload and stream counters are nested work; their elapsed totals overlap. Three shared base checkpoints and four unique base checkpoints were recorded, with no inherited-file materialization or later checkpoint fallback in these workloads. The fixed scratch reservation is 512 KiB per admitted request with two workers; cumulative reservation counters are not a measured memory peak, and separately bounded metadata is additional.

Representative sample 2 guest peaks were 17,829,888 / 13,422,592 launch-service RSS bytes and 920,838,144 / 2,130,747,392 global cached bytes (shared / unique). These independently sampled process/cache peaks cannot account for all host VM residency or be added to host footprint. Per-sample values and sampling-loss checks are retained in the analysis JSON files.

The separate warm/concurrency fixture passed in 60.838 s including cleanup. Warm Compose was 3.874 s. Cancelled-create absence, duplicate creates, prune rejection while pinned and ready-image startup ahead of cold preparations all passed; the observed ready lead was 2.059 s. This fixture is excluded from the cold timing/memory cohort.

Focused verification: 29 default-path layer tests passed in 5.667 s, and 25 Python instrumentation/analyzer/fault-harness tests passed in 0.386 s, including cleanup under the 15-second limit. Linux/host optimized staging and Ruff passed. Detailed analyzers require complete pages/correlations with no loss, failed request, stack or sampling error; all six final detailed receipts passed those checks.

## Functionality, recovery and limits

- One-pass compressed SHA / decoded DiffID validation, bounded extraction and durable publication passed focused tests and live shared/unique runs. Layer-local whiteout/opaque/type/hardlink semantics, private upper isolation, restart and prune evidence are retained in ST-002.
- Both cross-version host/guest directions passed with the legacy upload/install path. This is fresh-disk protocol compatibility, not a live downgrade or migration of an old snapshot volume.
- Authenticated EOF/cancellation/digest/DiffID/trailer failures exposed no partial content; duplicate preparation shared a single payload. Actual filesystem ENOSPC, two SIGKILL transaction boundaries, snapshot recovery and reboot content checks passed.
- The active pressure canary observed actual cgroup reclaim (49,536 scanned pages), preserved every checked byte and survived VM restart with no OOM. The 12-second idle-convergence checks failed twice: recorded full PSI exceeded the unchanged safety guard. Failed receipts remain failures, with cleanup and production checks passing.
- Interruption inside sync, power-loss durability and the historical unexplained EOF remain unqualified. Successful normal runs and controlled EOF recovery do not fix the historical incident.
- HTTP/API body parsing/admission, initial image lookup split, host metadata persistence and response serialization/write/client receipt remain missing boundaries. Writable-root mount work belongs to start, not create, and upper/work directory setup is not separately timed.
- Strict Clippy retains the pre-existing findings recorded in ST-003. No checks, validation, compression or Core memory policy were disabled; no install, release or production interruption occurred.

## Timeline previews

Each workload uses one scale across original, CP-005 and streamed samples. Every plot starts at its own first measured owner entry; this does not align different clocks or runs. Eighteen SVGs retain all samples. Sample 2 PNG previews follow.

Original shared:

![Original shared host-only timeline](original-shared-2-detail.png)

CP-005 shared:

![CP-005 shared host-only timeline](cp005-shared-2-detail.png)

Streamed shared:

![Streamed shared host-only timeline](streamed-shared-2-detail.png)

Original unique:

![Original unique host-only timeline](original-unique-2-detail.png)

CP-005 unique:

![CP-005 unique host-only timeline](cp005-unique-2-detail.png)

Streamed unique:

![Streamed unique host-only timeline](streamed-unique-2-detail.png)

No app UI changed; these exported profile images are the meaningful visual evidence. [summary.json](summary.json) records source hashes, sample values and control identities.
