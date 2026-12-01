# Matched layer-transfer/preparation comparison

Candidate runtime: `2b1e459`. Three fresh-disk detailed samples per workload, same four image config/layer identities as the retained Native profiling baseline, two CPUs, 4096 MiB and unchanged client tool hashes. All candidate samples use identical staged binary hashes. Runs were serial, with a 180-second total deadline per fixture including cleanup. CP-004’s diagnostic is reused as shared sample 1; no extra repeat was performed for it.

The shared outer archive was reconstructed from verified retained blobs; its packaging hash differs, while every config/layer identity matches. The unique archive hash is identical. Baseline unique sample 2 uses the previously accepted `unique-2-retry-detail` receipt; its excluded original pair remains preserved. See [archive provenance](../cp001/archive-provenance.json) and [image identity map](../../startup-profile/container-create/identities.json).

## Startup wall time

| Workload | Metric | Baseline median | Candidate median | Candidate range | Change |
|---|---|---:|---:|---:|---:|
| shared | import | 7.957 s | 7.724 s | 7.118–7.812 s | -2.9% |
| shared | cold | 24.800 s | 18.900 s | 18.669–21.140 s | -23.8% |
| shared | combined | 32.148 s | 26.712 s | 26.393–28.258 s | -16.9% |
| unique | import | 8.039 s | 7.482 s | 7.469–8.523 s | -6.9% |
| unique | cold | 27.004 s | 20.389 s | 20.285–20.697 s | -24.5% |
| unique | combined | 35.044 s | 28.179 s | 27.858–28.808 s | -19.6% |

Independent medians are not additive. These are observed results from three samples, not confidence intervals or a new comparison against Kiri. The original cross-engine performance gate remains unqualified.

Latency improved against this retained Native baseline, but the no-memory-regression criterion is not satisfied by the evidence. Keep PR #55 draft.

## Per-image owner time and CPU

Each cell is baseline → candidate median seconds. Guest request CPU is counted once per correlated non-overlapping request; nested phase CPU is not added to it.

| Workload / image | Owner wall | Host thread CPU | Guest request CPU | Guest wall − CPU |
|---|---:|---:|---:|---:|
| shared / pgvector/pgvector:pg18 | 10.448 → 7.224 | 0.173 → 0.163 | 9.150 → 6.364 | 0.626 → 0.417 |
| shared / chum-mem-api:latest | 3.019 → 2.115 | 0.058 → 0.055 | 2.607 → 1.777 | 0.163 → 0.116 |
| shared / chum-mem-worker:latest | 0.593 → 0.463 | 0.011 → 0.010 | 0.423 → 0.334 | 0.103 → 0.064 |
| shared / chum-mem-web:latest | 7.337 → 5.661 | 0.130 → 0.109 | 6.142 → 5.055 | 0.496 → 0.235 |
| unique / pgvector/pgvector:pg18 | 9.801 → 7.547 | 0.473 → 0.453 | 7.660 → 5.666 | 0.505 → 0.422 |
| unique / chum-mem-api:latest | 3.976 → 2.816 | 0.197 → 0.179 | 2.847 → 2.115 | 0.499 → 0.137 |
| unique / chum-mem-worker:latest | 5.301 → 3.219 | 0.191 → 0.175 | 2.823 → 1.931 | 1.451 → 0.579 |
| unique / chum-mem-web:latest | 9.318 → 6.171 | 0.357 → 0.348 | 5.545 → 3.847 | 1.315 → 1.001 |

Wall minus thread CPU is unclassified non-running time, not proof of I/O, scheduler, HVF or kernel cause. Host and guest clocks remain independent.

## Disjoint host coverage

Baseline → candidate median seconds. Transfer includes the new read/staging-ack/payload/completion spans plus remaining enclosing-transfer coverage.

| Workload / image | Transfer | Guest preparation RPC | Trace drain | Other / uninstrumented owner work |
|---|---:|---:|---:|---:|
| shared / pgvector/pgvector:pg18 | 1.109 → 0.989 | 9.290 → 6.195 | 0.050 → 0.032 | 0.009 → 0.009 |
| shared / chum-mem-api:latest | 0.381 → 0.335 | 2.553 → 1.696 | 0.010 → 0.010 | 0.032 → 0.027 |
| shared / chum-mem-worker:latest | 0.079 → 0.061 | 0.475 → 0.361 | 0.008 → 0.009 | 0.034 → 0.030 |
| shared / chum-mem-web:latest | 0.920 → 0.659 | 6.480 → 4.941 | 0.028 → 0.025 | 0.038 → 0.034 |
| unique / pgvector/pgvector:pg18 | 3.914 → 3.005 | 5.649 → 4.530 | 0.134 → 0.041 | 0.004 → 0.005 |
| unique / chum-mem-api:latest | 1.304 → 1.200 | 2.615 → 1.556 | 0.015 → 0.027 | 0.035 → 0.028 |
| unique / chum-mem-worker:latest | 2.073 → 1.321 | 3.032 → 1.829 | 0.051 → 0.022 | 0.043 → 0.044 |
| unique / chum-mem-web:latest | 4.128 → 2.408 | 5.030 → 3.531 | 0.083 → 0.036 | 0.036 → 0.045 |

## Guest components

Baseline → candidate median seconds. These are nested work totals, not additive owner coverage or a critical path. Per-container phase CPU, validation, synchronization and publication details are in [containers.csv](containers.csv) and each correlated JSON report.

| Workload / image | Blob commit | Parent tree | Stored hash | Decode / DiffID | Filesystem | Snapshot sync |
|---|---:|---:|---:|---:|---:|---:|
| shared / pgvector/pgvector:pg18 | 0.586 → 0.017 | 0.455 → 0.846 | 0.567 → 0.533 | 2.970 → 2.802 | 4.631 → 1.408 | 0.221 → 0.128 |
| shared / chum-mem-api:latest | 0.211 → 0.030 | 0.054 → 0.095 | 0.164 → 0.158 | 0.984 → 1.006 | 1.093 → 0.205 | 0.131 → 0.097 |
| shared / chum-mem-worker:latest | 0.036 → 0.009 | 0.024 → 0.054 | 0.018 → 0.016 | 0.084 → 0.083 | 0.182 → 0.010 | 0.064 → 0.006 |
| shared / chum-mem-web:latest | 0.411 → 0.040 | 0.311 → 1.475 | 0.319 → 0.299 | 1.744 → 1.723 | 2.610 → 0.514 | 0.365 → 0.200 |
| unique / pgvector/pgvector:pg18 | 2.174 → 0.007 | 0.000 → 0.000 | 1.621 → 1.614 | 1.575 → 2.035 | 2.033 → 0.582 | 0.182 → 0.145 |
| unique / chum-mem-api:latest | 0.700 → 0.108 | 0.000 → 0.000 | 0.618 → 0.561 | 0.612 → 0.610 | 0.789 → 0.198 | 0.493 → 0.112 |
| unique / chum-mem-worker:latest | 1.234 → 0.086 | 0.000 → 0.000 | 0.530 → 0.532 | 0.919 → 0.562 | 0.826 → 0.214 | 0.582 → 0.366 |
| unique / chum-mem-web:latest | 1.876 → 0.122 | 0.000 → 0.000 | 1.182 → 1.008 | 0.994 → 0.991 | 1.724 → 0.759 | 0.635 → 0.632 |

CP-001 removes commit-time reread/copy while moving required SHA work into accepted uploads. CP-002 retains the acknowledged protocol: staging acknowledgement cost was only 0.103 s over 283 unique-image chunks, without evidence of a dominant pure acknowledgement bottleneck. CP-003 stores supported changes locally with version-one checkpoints for unsupported OverlayFS translations/long lower chains. CP-004 removes only the discarded extraction hash. Stored-blob/DiffID checks and bounded random-access spooling remain.

| Workload | Counter | Baseline median | Candidate median |
|---|---|---:|---:|
| shared | Accepted upload bytes | 321,349,097 | 321,349,097 |
| shared | All guest SHA bytes | 2,643,940,318 | 1,653,376,828 |
| shared | Inherited hardlinks | 131,602 | 23,971 |
| shared | Filesystem entries created | 202,306 | 58,971 |
| unique | Accepted upload bytes | 1,143,627,849 | 1,143,627,849 |
| unique | All guest SHA bytes | 4,549,846,320 | 3,430,875,209 |
| unique | Inherited hardlinks | 0 | 0 |
| unique | Filesystem entries created | 32,475 | 32,475 |

Hash counters count every processed byte pass, not unique image bytes. Physical entry counts include checkpoint fallback work. These work counters do not directly equal startup latency.

## Scheduling and observation controls

| Workload | Owner envelope median | No-active-owner gaps median | Maximum active owners | CLI create minus owner envelope median |
|---|---:|---:|---:|---:|
| shared | 15.001 s | 1.500 ms | 2 | 142.093 ms |
| unique | 16.490 s | 1.937 ms | 2 | 103.516 ms |

Owner entries proxy server arrivals after parsing. Compose send timestamps are absent; the gap/envelope measurements do not establish client scheduling causation. HTTP parsing/API entry, host metadata persistence, HTTP response serialization/write and client receipt remain uninstrumented. Writable-root mounting belongs to container start, not create. Guest-device counters are VM-wide and cannot be uniquely assigned across concurrent containers.

| Same-binary control | Trace off combined | Detail combined | On − off | Warm Compose check |
|---|---:|---:|---:|---:|
| shared | 27.083 s | 28.258 s | +1.174 s (+4.34%) | 3.890 s |
| unique | 28.664 s | 28.808 s | +0.144 s (+0.50%) | 3.902 s |

One control pair per workload estimates observer variation, not a precise overhead distribution. Warm checks occur after cold measurement; shared-control races occur after warm measurement. Resource comparisons below use only detailed cold fixtures. Two warm checks do not qualify the historical warm-maximum gate.

## Resources and correctness

| Workload | Baseline sampled peak RSS median | Candidate sampled peak RSS median | Baseline process-tree CPU median | Candidate process-tree CPU median |
|---|---:|---:|---:|---:|
| shared | 2.831 GiB | 3.339 GiB | 32.140 s | 25.370 s |
| unique | 3.954 GiB | 5.024 GiB | 39.790 s | 31.570 s |

**Memory acceptance remains unqualified:** sampled aggregate peak RSS increased in both workloads. No OOM/reclaim failures is not evidence of no memory regression.

| Workload | Final VMM footprint baseline → candidate | Final VMM compressed bytes baseline → candidate | System compressor baseline → candidate |
|---|---:|---:|---:|
| shared | 2.853 → 2.665 GiB | 0.354 → 0.000 GiB | 4.084 → 1.935 GiB |
| unique | 4.714 → 4.415 GiB | 1.096 → 0.274 GiB | 4.693 → 2.320 GiB |

The retained baseline and candidate had different host compression states. These are final VMM/system counters, not synchronized aggregate peak samples; lower final footprints do not explain or cancel the higher observed peak RSS. Cause remains unknown. Qualifying memory requires comparable per-process peak footprint/compression evidence or a controlled interleaved baseline comparison; no memory-policy change or speculative fix was made.

RSS is sampled aggregate host residency including VM/runtime overhead, not guest allocation. Every accepted candidate fixture passed readiness/identity checks, preserved production and completed cleanup; no OOM flags or reclaim failures were observed. Core dynamic memory remained enabled. All six detailed traces passed loss, stack, sampling, correlation and exclusive-coverage audits.

Twenty focused layer/format/reservation tests passed; seven container-profile tests and Ruff passed. Release Linux guest compilation and Swift staging passed. Strict guest Clippy remains blocked by the pre-existing `exec_fixture::execute` argument-count error. The CP-003 live fixture verified private-upper isolation, hardlink copy-up, unchanged lower bytes across restart, binding recovery and prune. The final shared trace-off control verified cancelled-create absence, duplicate creates, prune pins and ready-image startup ahead of cold preparation.

The earlier unique trace-off EOF remains unresolved; successful current runs do not prove it fixed. The initial CP-003 performance regression is retained. Live ENOSPC injection and forced interruption during synchronization remain unqualified. Old version-one snapshots remain readable; old wire fallback is unchanged, but downgrading a disk containing version-two receipts to an old guest is not promised. No install, release or production interruption occurred.

## Before / after host timelines

Each run starts at its own first measured owner entry; all baseline/candidate plots for a workload share one duration scale. Guest clocks are not aligned to it. Hover a segment for exact duration. All six baseline and six candidate images are linked below; comparisons cannot infer critical-path causation from overlap.

### shared sample 1

![Baseline shared-1-detail](baseline-shared-1-detail.svg)
![Candidate shared-1-detail](shared-1-detail.svg)

### shared sample 2

![Baseline shared-2-detail](baseline-shared-2-detail.svg)
![Candidate shared-2-detail](shared-2-detail.svg)

### shared sample 3

![Baseline shared-3-detail](baseline-shared-3-detail.svg)
![Candidate shared-3-detail](shared-3-detail.svg)

### unique sample 1

![Baseline unique-1-detail](baseline-unique-1-detail.svg)
![Candidate unique-1-detail](unique-1-detail.svg)

### unique sample 2

![Baseline unique-2-detail](baseline-unique-2-detail.svg)
![Candidate unique-2-detail](unique-2-detail.svg)

### unique sample 3

![Baseline unique-3-detail](baseline-unique-3-detail.svg)
![Candidate unique-3-detail](unique-3-detail.svg)

Reproduce attribution with `benchmarks/analyze-startup-profile.py` and `benchmarks/profile-container-create.py` using the retained receipts and identity map. Raw command/runtime logs are omitted; original receipt hashes and all correlated trace rows remain. The CSV contains 48 baseline/candidate cold-container rows.
