# Storage and scheduling exploration after PR55

User direction updated 2026-12-03: implement and evaluate the opt-in EROFS
backend inside draft PR55 on `feat/persistent-host-shares-compose`, starting at
`e931a26337285a5972c073936e3fb16a5b6c1c19`. The earlier separate post-merge PR
requirement is superseded. Release remains held. Do not install, restart or
modify production services or switch the default backend. The previous worker
has handed off the worktree with only unrelated untracked `graphify-out/`.

## EROFS acceptance and measurement contract

- ER-001 (implemented): pin isolated kernel/tools and capability evidence;
  reconstruct PostgreSQL and retained shared/unique identities; record parent.
- ER-002 (implemented, opt-in): real immutable artifact construction and verification,
  durable publication and read-only mount below each private writable overlay.
  Preserve receipt/config/chain identities and all existing semantic checks.
- ER-003 (partial evidence): focused semantics, cancellation, corruption, leases/pruning
  and restart/fault recovery; fail corruption closed. Explicit fallback only
  for unavailable capability or predeclared unsupported input.
- ER-004 (in progress): serial matched parent/candidate creation measurements and
  charts, PostgreSQL first. Expand to shared/unique only after semantic gates.

[Current evidence](../qa/erofs-snapshots/README.md): five real-kernel cases and
33 focused host tests passed. PostgreSQL pilot semantics and pruning passed;
the EROFS pilot missed three consecutive idle-convergence samples within 30s.
Retain this failure; the 30s gate and unchanged memory policy remain in force.
Pilots are harness/debug evidence, excluded from the predeclared timing cohort.

Predeclare three alternating parent/candidate pairs for PostgreSQL cold,
prepared and restart states with trace-off primary timing; one traced pair
attributes work. Use identical image digests, two vCPUs, 4096 MiB configured
memory, existing dynamic-memory policy, isolated disks and identical test kernel
and tools for both variants. Keep all failed/timeout samples. Cold totals include
conversion, verification and durable publication; report attachment separately.
Do not sum overlapping stages. Report milliseconds, disk amplification,
CPU/peak memory and actual reclamation alongside elapsed time.

The first hypothesis is that immutable images can reduce preparation/attachment
cost without semantic or resource regressions. A 5% median cold-create reduction
is the predeclared screening margin, not a statistical or universal performance
claim. Any correctness failure rejects promotion; mixed timing/resource results
remain inconclusive. A construction path that retains raw snapshots must report
the additional space and cannot claim avoided extraction. No scheduling changes,
Kiri comparisons, full Docker matrix or full-startup claims in this iteration.

Every focused test has a 15-second total deadline. The user explicitly permits
180 seconds for each isolated EROFS creation/recovery benchmark, including setup
and verified cleanup. Enforce cancellation and descendant reaping. Temporary
build/test files belong under ExternalSSD `dev_workspace/tmp`; retain reviewed
small evidence in the repository and remove owned scratch at completion.
Screenshot-backed QA applies to meaningful visible surfaces; headless filesystem
semantics require structured guest evidence, not a staged app screenshot.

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
