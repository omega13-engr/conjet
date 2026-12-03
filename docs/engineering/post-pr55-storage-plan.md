# Storage and scheduling exploration after PR55

This is the concrete plan for a separate draft PR, branched from the actual
merged `main` revision after PR55's reliability, review and CI gates pass.
It does not authorize merging PR55, releasing, installing, or enabling a
persistent service. The draft PR must not include PR55's branch history as
unmerged implementation work.

The research target is a measured path toward less than five seconds on declared
workloads. There is no universal latency promise. The previous 8.580-second
observation covers one create-only run, excluding container start and readiness.

## Measurement and first decision

Keep separate intervals for archive import/content verification, snapshot
preparation, Docker create, process start, and application readiness. Record
per-container critical dependencies, submission gaps, queue waits, overlapping
work, CPU, RSS, physical footprint/compression, guest anonymous/cache/dirty pages,
and idle reclamation. Do not sum overlapping guest stages into host wall time.
Use identical shared-layer and unique-layer image identities, cold disks,
CPU/memory settings and trace-off controls. Retain failed samples and raw data.

First establish where the remaining wall time lies on merged main. Attribute
storage work to verified reads, metadata replay, extraction, sync and publication;
attribute scheduling work to runnable tasks, active workers and submission gaps.
Predeclare a comparison cohort and acceptance margin before measuring a candidate.
Keep the test deadline skill and explicitly authorized case budgets; do not
quietly turn a short smoke test into a stability qualification.

## Storage prototype

Explore a bounded immutable representation that reduces repeated materialization
only where measurements demonstrate duplicated work. Preserve config/chain policy
identity, full content digests, receipt validation, whiteouts, hardlink ownership,
pruning leases, disk reservation accounting and durable acknowledgement ordering.
Measure temporary and persistent disk amplification as well as wall time.

EROFS is an evidence-gated, isolated prototype. First verify kernel/tool support
and measure image-construction cost, mount cost, metadata access, page-cache
behavior, decompression and application semantics. Include construction in cold
import costs. Keep the current storage path as an explicit supported fallback
for unavailable features or unsupported content; corruption must fail closed,
not silently fall back. Do not change the shipping kernel or default format as
part of this prototype. Promotion needs compatibility and restart/fault evidence,
including truthful treatment of untested power-loss boundaries.

## Scheduling decision

Change concurrency only after the trace shows independent work waiting while
resources are available. Compare the opportunity against storage saturation,
sync contention, guest pressure, reservation limits and cancellation behavior.
If worthwhile, prototype bounded admission with explicit backpressure and the
existing per-chain exclusion. Test duplicate imports, cancellation, queue
saturation and cleanup; retain limits and dynamic-memory safety guards. Reject
the prototype if tail latency, peak footprint or correctness regresses.

## Reviewable increments

1. Land the measurement contract and scoped cost/scheduling report in the new
   draft PR, with a specific first hypothesis and rejection criterion.
2. Implement one isolated storage prototype; publish matched measurements and
   focused semantic, recovery and memory results before proposing promotion.
3. Add a scheduling prototype only if the first report supports it. Keep its
   results separable from storage changes.
4. Review the selected changes and rollback/fallback behavior against merged
   main. Require green CI, independent review and the actual acceptance gates.
   A target or isolated fast run cannot substitute for that evidence.
