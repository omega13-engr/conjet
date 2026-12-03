# Measured startup profile — 2026-12-01

**Profiling only; no optimization or runtime memory-policy change.** Source instrumentation: `6d07dca`. Selected host/guest CPU, filesystem-operation and guest disk attribution is measured. HVF exits, wakeups and kernel scheduling causation remain unmeasured. PR #55 stays draft.

## Trace overhead controls

Twelve accepted fresh-disk fixtures form three alternating off/on pairs per workload. Each pair uses the same staged binary, archive, external Docker/Compose tools, two CPUs and 4096 MiB guest memory. Fixtures ran serially without concurrent builds or benchmarks. The 180-second deadline includes setup and teardown. Every accepted fixture passed readiness and cleanup, preserved production, recorded false OOM flags for all four containers, and had zero host-resource sampler errors. These are descriptive observations, not confidence bounds.

Seconds below are per-mode medians. Paired deltas are calculated within each pair first, then medianed; they need not equal the difference between the mode medians. Cold means Compose create plus up/wait, with readiness verification retained separately.

| Workload | Mode | Import | Cold Compose | Combined |
|---|---|---:|---:|---:|
| shared | off | 7.275 | 24.315 | 31.529 |
| shared | detail | 7.957 | 24.800 | 32.148 |
| unique | off | 8.568 | 25.940 | 34.675 |
| unique | detail | 8.039 | 27.004 | 35.044 |

| Workload | Pair/order | Off combined | On combined | On − off | Change |
|---|---|---:|---:|---:|---:|
| shared | 1: off → detail | 30.773 | 32.148 | +1.375 | +4.47% |
| shared | 2: detail → off | 31.529 | 31.917 | +0.388 | +1.23% |
| shared | 3: off → detail | 33.720 | 33.762 | +0.042 | +0.13% |
| unique | 1: off → detail | 34.675 | 35.044 | +0.369 | +1.06% |
| unique | 2 repeat: detail → off | 34.993 | 34.513 | -0.480 | -1.37% |
| unique | 3: off → detail | 32.479 | 35.105 | +2.626 | +8.09% |

Median paired combined overhead is **+0.388 s (+1.23%) shared** and **+0.369 s (+1.06%) unique**. Individual pairs range from −1.37% to +8.09%. This does not establish free tracing or a performance improvement. Whole-run overhead cannot be subtracted uniformly from individual phase measurements.

Median paired sampled engine-tree CPU changes are +0.74 s shared and +2.23 s unique. This sampled host CPU includes VM/runtime work; do not add it to guest thread CPU. Host load, 0.5-second resource samples, guest pressure observations and hashes are retained in `comparison.json` and each receipt. Host activity/cache state were observed, not experimentally controlled.

## Where time is measured

The host cold-create union remains covered almost entirely by transfer or guest preparation. These intervals overlap and are unioned; the result is coverage, not a reconstructed dependency critical path.

| Workload | CLI create | Native create union | Transfer OR preparation | Uncovered native create |
|---|---:|---:|---:|---:|
| shared | 20.983 | 20.840 | 20.673 | 0.074 |
| unique | 23.212 | 23.113 | 23.027 | 0.078 |

The following are median **work totals** across detailed fixtures, in seconds. Guest phases can overlap across threads; nested rows overlap with their parents. These totals must not be added to derive startup wall time. CPU is the executing thread’s OS-accounted CPU, not a hardware or hypervisor profile.

| Phase | Shared elapsed | Shared CPU | Unique elapsed | Unique CPU |
|---|---:|---:|---:|---:|
| Host import (inclusive) | 7.317 | 5.758 | 6.465 | 5.391 |
| Host decode/spool/DiffID | 4.414 | 4.319 | 1.859 | 1.789 |
| Guest blob commit (inclusive) | 1.282 | 1.195 | 6.188 | 4.899 |
| Guest layer preparation (inclusive) | 18.539 | 16.869 | 16.143 | 13.346 |
| Parent receipt/tree | 0.845 | 0.825 | 0.000 | 0.000 |
| Stored blob hash | 1.067 | 1.053 | 3.995 | 3.803 |
| Decode/spool/DiffID | 5.772 | 5.646 | 4.086 | 3.723 |
| Archive parsing | 0.052 | 0.049 | 0.081 | 0.062 |
| History application | 0.649 | 0.648 | 0.711 | 0.704 |
| Root metadata validation | 0.180 | 0.180 | 0.030 | 0.030 |
| Filesystem construction (inclusive) | 8.719 | 8.077 | 5.372 | 4.864 |
| Snapshot sync | 0.847 | 0.268 | 1.815 | 0.172 |
| Atomic publication | 0.007 | 0.001 | 0.002 | 0.000 |

For shared content, filesystem construction and decode/spool/DiffID have substantial measured thread CPU. Reservation waits total a median 1.7 ms shared and 0.4 ms unique; observed coordination waits are below 1 ms. Those measured waits do not explain the multi-second preparation cost. This does not rule out uninstrumented scheduling, transport or lock delays. Snapshot sync has a larger elapsed-minus-CPU difference, especially for unique content, but that difference alone is not proven disk wait.

Within filesystem construction, the median entry-operation counts and timings are:

| Operation | Shared count | Shared elapsed/CPU | Unique count | Unique elapsed/CPU |
|---|---:|---:|---:|---:|
| Inherited hardlinks | 131602 | 0.733/0.720 | 0 | 0.000/0.000 |
| Directories | 26512 | 0.215/0.214 | 4302 | 0.039/0.039 |
| Symlinks | 22023 | 0.126/0.125 | 3773 | 0.027/0.024 |
| New-file copies (inclusive) | 20830 | 4.053/3.843 | 24070 | 4.594/4.241 |
| SHA-256 updates | 34038 | 3.022/2.928 | 39109 | 3.460/3.349 |
| Receipt serialize/sync | 60 | 3.285/2.882 | 8 | 0.606/0.465 |

New-file copy includes its read/hash/write/permission work. Receipt serialization includes synchronization. These rows overlap; their totals are not additive. Full read/write/hash byte counts and parent-phase breakdowns are retained. Shared content creates many inherited hardlinks, rather than copying parent file bytes. The unique fixture uses flattened uncompressed layers, so workload differences cannot be attributed solely to sharing.

## Guest disk observations and unknowns

First-to-last observed guest-wide counters span the captured layer operations. The values below are medians; outstanding values are maxima observed across the three runs. vda counters did not advance during these windows. vdb values include concurrent guest activity and deferred writes, and cannot be assigned exclusively to one layer.

| Workload / vdb | Reads completed | Read MiB | Writes completed | Written MiB | Observed outstanding max |
|---|---:|---:|---:|---:|---:|
| shared | 25294 | 264.6 | 146133 | 2201.8 | 121 |
| unique | 18191 | 602.4 | 108532 | 3895.8 | 128 |

Per-phase before/after counters and 50 ms samples are retained in the analysis files. They are guest-device observations, not host-SSD latency measurements. Sampling can miss queue peaks. Weighted I/O milliseconds accumulate concurrent requests and are not elapsed wall time. No phase-correlated HVF exit/wakeup counters are exposed by the current status/shutdown interfaces. Kernel scheduler, hypervisor, host cache and physical storage causation therefore remain unknown.

Every accepted detailed fixture has complete page/host-span correlation, zero dropped records, zero write errors, zero stack mismatches and zero sampler errors. Separate clock-read boundaries can produce CPU-over-elapsed values, accumulated across calls in aggregate rows; the largest observed excess is 2.142 ms. Raw values and counts are retained rather than interpreted as negative waiting. Error-response trace drains remain unqualified. See `instrumentation.md` for bounds and clock semantics.

## Excluded attempts and qualification limit

The first attempt at unique pair 2 had a passing detailed run followed by a trace-off Compose create failure (`failed to fill whole buffer`). It exited after 33.081 seconds with verified cleanup, clean guest shutdown and unchanged production. Retained logs do not establish the cause; failed-run container OOM status is unavailable. That pair is excluded from paired timing statistics, and both receipts are retained. One complete repeat of the same pair passed without a binary, validation or policy change. This is not proof the failure is fixed, and the accepted results do not establish failure-free startup reliability.

Three earlier pilots are separately documented: missing detailed-flag forwarding; unavailable sysfs sampling; then a passing `/proc/diskstats` pilot. They are excluded from paired controls. No rejected attempt is counted as passing attribution.

## Reproduction and evidence

Use `benchmarks/native-fresh-buildx.py` with `--startup-warm-samples 0 --startup-tracing off|detail`, the same staged app/archive, `--cpus 2 --memory-mib 4096`, the real ChumMem project and the approved 180-second isolated fixture budget. Run off/detail, detail/off, off/detail serially for each archive. Every run creates a new private home/disk and cleans up. Do not run builds or benchmarks concurrently.

`benchmarks/analyze-startup-profile.py RECEIPT --output ANALYSIS` verifies a detailed receipt. `benchmarks/compare-startup-tracing.py RECEIPTS_IN_ORDER --output SUMMARY` verifies binary/archive/image/capacity identity, alternating order, readiness, cleanup, OOM flags and trace completeness before calculating paired changes. The retained receipt filenames and hashes in `comparison.json` define the exact accepted order. Raw command/runtime logs are omitted; raw receipt hashes are preserved.

The shared archive was reconstructed from read-only production image-store blobs while the production daemon/socket was absent. Its four image identities match the prior comparison; its outer archive hash differs. `archive-provenance.json` records this, and `unique-services.json` records deterministic flattening provenance. No production runtime was started, interrupted or installed.

Validation: 388 Rust release tests passed (two existing Core ignores), 17 Python analyzer/audit/control tests passed within individually enforced 15-second limits, release guest compilation and Swift app staging passed, Ruff passed, and the AST graph was refreshed. Strict Linux Clippy reports the pre-existing `exec_fixture::execute` argument-count warning; no lint was suppressed. Telemetry has no changed UI surface, so isolated runtime receipts are the relevant E2E evidence.

No optimization, correctness-check removal, memory-policy change, install or release is included. Further causal profiling or failure diagnosis is separate work; these measurements must not be presented as a runtime speedup.
