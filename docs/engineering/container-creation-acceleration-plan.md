# Container creation acceleration: implement, then profile

Status: selected CC-001/002/004 implementation and CC-008 matched creation report complete.
CC-003 decoder not adopted. CC-005 no-replay index unmet/deferred; CC-006 gated defer.
CC-007 audit/flush checks passed, with interruption/EIO/power-loss gaps open. PR remains draft.
Branch: `feat/persistent-host-shares-compose`, PR #55; baseline `71a5d85`.

## Scope and success boundary

Implement one narrowly scoped change, run its focused correctness checks, then
profile container creation. Do not launch full Compose startup, application
health/readiness, builds, or a new Kiri comparison in this iteration. No production
interruptions, installation, merge, release, persistent services, or memory-policy
changes. Keep previous unresolved memory, idle, historical EOF and durability gates.

Product goals remain cold startup below 5 seconds and warm startup below 1 second.
Creation-only measurements cannot qualify those goals. A prepared-image attachment
below 100 ms is a separate proposed target, not full container startup or cold
extraction. Do not move work into import and claim an end-to-end reduction.

Primary measures: per-container owner-create wall time and complete client create
latency; also report the four-container creation envelope. Compare both shared and
flattened-unique image identities from the existing reports. Distinguish:

- Cold preparation: host archive loaded, guest prepared content absent.
- Reuse: exact prepared content exists; new container, no previous container reuse.
- Restart reuse: persisted content exists after an isolated VM restart; no resident
  metadata-cache assumption.

Baseline shared/unique cold Compose medians were 18.550/15.554 seconds. These are
context only, not the creation baseline. Use retained per-container creation rows
from the streamed report and fresh same-boundary controls for decisions.

## Evidence and architecture

Measured shared guest CPU includes 7.438 seconds streaming decode/extraction and
2.376 seconds parent receipt/tree processing across containers. Nested CPU totals
are not additive. `Store::tree()` rereads ancestry receipts and clones/replays trees.
Guest dependencies do not explicitly select SHA acceleration or the decompression
backend; inspect the actual Linux feature graph before declaring either absent.
The writable OverlayFS root belongs to start, outside this profile.

```text
OCI layer stream
     |
     v
accelerated compressed SHA -> selected decoder -> DiffID SHA
     |
     v
bounded semantic validation + indexed parent metadata
     |
     +-- existing layer-local filesystem (initial implementation)
     |
     +-- gated EROFS experiment (private, opt-in)
     |
     v
sync required data + metadata -> atomic publish -> directory sync
     |
     v
immutable prepared image + integrity-bound metadata index
     |
     v
create: lookup -> lease/pin -> validate identity -> bind image -> persist container
     |
     v
start: writable overlay + process launch [OUTSIDE THIS ITERATION]
```

## Execution and measurement rules

1. Use an isolated worktree/runtime and scratch under
   `/Volumes/ExternalSSD/dev_workspace/tmp`; verify the SSD is mounted. Preserve
   production identities, sockets, selected context, and unrelated changes.
2. Follow the Conjet test-deadline skill: 15 seconds per focused case including
   setup/teardown. The previously authorized 180-second startup-fixture exception
   is limited to the same isolated profiling fixture/workloads and cleanup; use
   its create-only mode, no start or health phase. Do not extend that exception to
   arbitrary tests. Record the enforced deadline before execution. No chained
   short windows or retries-until-pass.
3. Implement each task below, run changed-path regression checks, then one paired
   parent/candidate creation diagnostic with identical inputs and resources.
   Select one variable per increment. Reuse the already completed instrumentation
   and analyzers. Never rerun complete compatibility suites for each small edit.
4. Hold two vCPUs, 4096 MiB ceiling, tools, image identities, storage and tracing
   mode constant. Record effective kernel/features, guest/host hashes and cache
   state. Do not change concurrency, compression format, or validation policy
   while measuring a different change.
5. Keep failed receipts. Abort on corruption, unexpected production change, or
   incomplete cleanup. A failed candidate is not a reason to change the dataset.
6. One diagnostic is directional evidence only. Final acceptance uses three
   alternating parent/candidate pairs per workload and a same-binary trace-off
   control; no p99 claims from three samples. Profile creation only.
7. Require zero trace loss, exact host-parent/guest-request/image correlation,
   disjoint wall coverage, and separate guest clocks. Record residuals explicitly.
8. Each increment produces README, raw receipts, per-container CSV, guest-phase
   CSV, fixed-scale before/after SVG and PNG previews. Keep the previous report
   format. Add complete client latency without rewriting historical owner spans.
9. Review the diff, commit/push each verified coherent increment to PR #55 using
   conventional commits; keep PR draft. Remove owned scratch after retaining
   compact evidence; verify processes and sockets cleaned up.

## Decision rules

A diagnostic is promising only if the targeted phase improves and total creation
latency does not merely move into another phase. Confirm with matched pairs before
claiming a win. Do not accept degraded correctness/durability for lower latency.
Report CPU, guest/host memory and bytes as well as latency; do not infer a memory
win from unmatched RSS samples. If no improvement, retain the result and revise or
reject the approach. Research the next measured bottleneck instead of repeating
unchanged runs. No automatic kernel upgrade or custom filesystem development.

## BACKLOG

### CC-001 — Add a create-only mode to the existing profile fixture
Title: Separate container creation from service startup.
Description: Reuse isolated image import and tracing; issue create requests without starting services.
Is blocked by task: none.
Problem and Evidence: Current fixture includes Compose start/health phases; retained owner spans omit HTTP boundaries.
Approach: Inspect existing fixture orchestration and add the smallest create-only option. Preserve identical four service specs, image IDs and share/volume setup. Capture client request duration and owner spans separately; time cleanup outside create. Verify created state and explicitly never call start/up. Keep import timing and bytes visible.
Acceptance Criteria: Same four images/specs are created and inspected as stopped; no start events; cold/reuse state documented; cleanup enforced; analyzer retains historical owner boundaries and marks missing server HTTP phases. Timeout and missing-trace cases cannot yield PASS.
Evidence: [CC-001 receipts, CSV and timeline previews](../qa/container-creation-acceleration/cc001/README.md); shared/unique creation-only runs passed.
Source: benchmarks/profile-container-create.py; benchmarks/profile-startup-receipts.py; existing native fresh fixture.
Review: Pending.
Next Action: Inspect fixture entry points; implement create-only selection, not a second profiling framework.

### CC-002 — Select and verify guest ARM64 SHA-256 acceleration
Title: Remove accidental software-only guest hashing if present.
Description: Make the selected Linux guest SHA backend explicit and test supported acceleration.
Is blocked by task: CC-001.
Problem and Evidence: Guest sha2 0.10 lacks explicit asm selection; decoded hashing measured 3.071 CPU seconds. Actual binary selection is unverified.
Approach: Inspect resolved target features and guest CPU capabilities; retain safe fallback. If accelerated already, record no-change evidence and skip modification. Otherwise enable supported acceleration in the guest build and verify actual backend selection.
Acceptance Criteria: Known digest, bad digest, DiffID mismatch and cancellation checks pass; identical-byte create profile reports hash CPU/bytes and complete creation latency. Never force unsupported CPU instructions or replace OCI hashes.
Evidence: [CC-002 feature graphs, tests and paired profiles](../qa/container-creation-acceleration/cc002/README.md); candidate retained for final repetition.
Source: guest/launch-service/Cargo.toml; layer_stream.rs; pinned sha2 0.10.9 backend.
Review: Pending.
Next Action: Resolve Linux feature graph before editing dependencies.

### CC-003 — Compare one faster streaming gzip backend
Title: Measure zlib-rs against the actual selected guest decoder.
Description: Change only the decoder backend if the current one differs.
Is blocked by task: CC-002 decision recorded.
Problem and Evidence: Decode/extraction remains CPU-heavy; lockfile presence does not prove backend selection.
Approach: Explicitly select one flate2 backend for the guest. Compare zlib-rs to the resolved baseline using the same compressed blobs. Preserve stream and expansion bounds and accepted gzip/trailer semantics.
Acceptance Criteria: Existing valid/malformed archive, trailer, truncation and expansion checks pass; decoded bytes and resulting identities match; targeted decode and total-create measurements improve before adoption. Already-selected backend means no redundant change.
Evidence: [CC-003 paired diagnostics and decoder checks](../qa/container-creation-acceleration/cc003/README.md). zlib-rs reduced nested decode CPU but did not improve total create; miniz_oxide retained.
Source: guest/launch-service/Cargo.toml; layer_stream.rs; flate2 backend documentation.
Review: Pending.
Next Action: Audit current selected backend, then implement one candidate.

### CC-004 — Reuse parsed ancestry within one preparation transaction
Title: Remove repeat receipt reads and avoid unnecessary full-tree copies.
Description: Refactor only parent reconstruction and delta application.
Is blocked by task: CC-003 decision recorded.
Problem and Evidence: Store::tree walks ancestry, rereads deltas, clones tree and reconstructs metadata; shared parent work is 2.376 CPU seconds.
Approach: Use a byte-bounded request-local ancestry/index representation. Preserve validation of each dependency and alias group. If a bounded representation is unavailable, retain the existing fallback rather than accumulating all ancestors in RAM. Optimize changed-path handling without mutating shared parents.
Acceptance Criteria: Fewer receipt parse/replay operations on identical inputs; hardlink, whiteout, opacity, replacement and corrupt-parent checks remain equivalent; parent immutable; memory bounded; CC-004 profile demonstrates the actual phase and total delta.
Evidence: [CC-004 bounded-cache tests, counters and paired profiles](../qa/container-creation-acceleration/cc004/README.md). Parsing reduced; shared total create unchanged in one pair; final acceptance pending.
Source: guest/launch-service/src/layer_store.rs::tree; layer_delta.rs; layer_format.rs.
Review: Pending.
Next Action: Implement request-local reuse before introducing persistent format changes.

### CC-005 — Persist an integrity-bound final metadata index
Title: Avoid ancestry replay for already committed images.
Description: Add a versioned index with explicit invalidation and crash recovery.
Is blocked by task: CC-004; written index integrity/publication contract reviewed.
Problem and Evidence: Restart/reuse paths still validate history through replay; RAM-only caching cannot solve restart reuse.
Approach: Bind the index to chain identity, policy/schema version and all required dependencies. Preserve corruption detection: a marker or self-reported checksum alone is not sufficient. Select verified immutable backing or retain necessary checks; keep old receipts readable. Publish index only after dependencies are durable. Lease dependencies against prune; partial index falls back safely.
Acceptance Criteria: Cold/reuse/restart creation profiles separated; no ancestry replay only where equivalent validation is established; altered metadata, missing dependencies, cancellation, duplicate preparation and prune race rejected safely. No full resident-tree requirement or silent migration.
Evidence: [CC-005 integrity contract and defer decision](../qa/container-creation-acceleration/cc005/README.md); no independent trusted index commitment, necessary replay retained.
Source: layer_store.rs; layer_jobs.rs; layer_views.rs.
Review: Pending; performance acceptance does not imply power-loss qualification.
Next Action: Specify exact integrity and invalidation model, then implement.

### CC-006 — Add an isolated EROFS preparation experiment
Title: Replace per-file materialization with one mountable immutable artifact.
Description: Prototype one PostgreSQL image only, behind an opt-in storage selection.
Is blocked by task: CC-005 decision; remaining profile shows materialization is worth replacing.
Problem and Evidence: EROFS supports tar-to-image and tar-index storage, but Conjet compatibility/performance is unproven.
Approach: First inspect effective guest kernel and pin erofs-utils. Enable upstream EROFS features only if absent; use supported features of the shipped kernel. Compare one full-image or tar-index representation selected from measured bytes/cost, not both simultaneously. Generate under private staging, preserve digest binding and durable publication, retain existing backend. Include conversion time in create if performed there. Validate native ownership mapping and all required metadata before use.
Acceptance Criteria: One PostgreSQL create profile and independently bounded read/semantic checks pass; image content/ownership/links match; no startup timing claim. Report artifact size, write amplification, conversion CPU, sync and mount metadata costs. Unsupported semantics or no total win means reject/defer, not force adoption.
Evidence: [CC-006 gated defer decision](../qa/container-creation-acceleration/cc006/README.md); EROFS not registered and CC-005 prerequisite unmet.
Source: EROFS upstream build docs; guest kernel configs; layer_store.rs; layer_views.rs.
Review: Pending. No custom filesystem or unreviewed upstream patch.
Next Action: Gate on remaining materialization cost after CC-005; document a defer decision if not justified.

### CC-007 — Verify selected backend publication and flush behavior
Title: Preserve acknowledged data across interruption.
Description: Qualify the changed storage transaction, not the entire compatibility matrix.
Is blocked by task: Selected implementation from CC-005/006.
Problem and Evidence: Existing tests cover ENOSPC and selected SIGKILL boundaries; in-sync interruption/power loss remain open. Host block FLUSH uses File::sync_data().
Approach: Audit guest sync through virtio to actual macOS flush behavior before changing policy. Inject failures before/after data sync, index publication and directory sync on owned storage. Test EIO/ENOSPC and restart. If flush semantics are deficient, implement a separate correctness increment and reprofile its cost; never remove barriers to win timing.
Acceptance Criteria: No acknowledged partial image; uncommitted state is invisible/recoverable; errors propagated. Distinguish process crash, VM crash and actual power loss. Keep hardware power-loss qualification explicitly open if not tested; do not interrupt the host or production.
Evidence: [CC-007 source audit and focused flush checks](../qa/container-creation-acceleration/cc007/README.md); host already uses F_FULLFSYNC, no product change. Remaining interruption/EIO/power-loss cases stay open.
Source: layer_store.rs; jetstream/src/devices/block.rs; Linux fsync and Apple synchronization docs.
Review: Pending.
Next Action: Audit actual platform synchronization implementation; define permitted isolated failure points.

### CC-008 — Publish matched creation-only results and next decision
Title: Accept or reject the selected improvements from measured creation costs.
Description: Produce final per-container comparisons and the same timeline images as PR #55.
Is blocked by task: CC-002–007 decisions recorded; selected changes pass focused checks.
Problem and Evidence: One-sample improvements and historical Kiri data cannot establish superiority.
Approach: Run the bounded final paired creation profiles described above, shared/unique and clearly separated reuse states. Use the same image identities, scale and phase categories; show missing boundaries, loss, failures and resource differences. Do not run Compose up or readiness tests.
Acceptance Criteria: Raw receipts, per-image medians/ranges, creation envelope, CPU/bytes/memory, CSV, SVG and PNG are reproducible; complete correlation and cleanup verified. Report targets as met/unmet/unmeasured. Cold <5s, warm <1s end-to-end and Kiri superiority remain unqualified by this scope.
Evidence: [CC-008 final matched report](../qa/container-creation-acceleration/final/README.md): all 42 fixtures passed, 144 per-container rows, 36 fixed-scale timelines; memory/reliability gates remain open.
Source: retained streamed-layer-preparation report; existing profile analyzers.
Review: Pending.
Next Action: Inspect the remaining largest measured phase and propose the next single change only if warranted.

## INPROGRESS

None in this bounded iteration. See UNDERREVIEW for unresolved acceptance.

## UNDERREVIEW

CC-002/004: matched cold-create improvement observed; independent cache benefit and no-memory-regression acceptance are not established. CC-005 persistent index is unmet; CC-006 deferred. CC-007 specific EIO, in-sync/post-rename interruption and hardware power-loss qualification remain open. Prior idle and historical EOF gates remain open.

## DONE

CC-001 create-only fixture; CC-002 Linux SHA implementation; CC-003 measured decoder rejection; CC-004 bounded metadata reuse; CC-005 integrity contract/defer decision; CC-006 gated defer decision; CC-007 source audit and actual flush/error checks; CC-008 matched create-only report. These decisions do not mark deferred implementations or reliability gates satisfied.

## References

- [Baseline and images](../qa/streamed-layer-preparation/final/README.md)
- [Boundary audit](../qa/startup-profile/container-create/README.md)
- [sha2 ARM64 selection](https://github.com/RustCrypto/hashes/blob/sha2-v0.10.9/sha2/src/sha256.rs)
- [flate2 backends](https://docs.rs/flate2/1.1.11/flate2/)
- [EROFS build and tar-index modes](https://erofs.docs.kernel.org/en/latest/mkfs.html)
- [Composefs alternative](https://github.com/composefs/composefs)
- [Linux fsync](https://man7.org/linux/man-pages/man2/fsync.2.html)
- [Apple storage synchronization](https://developer.apple.com/videos/play/wwdc2019/419/)

## Stream-send follow-up — authorized from 002501b

- SS-001 DONE ([evidence](../qa/container-creation-acceleration/stream-send/README.md)): bounded source-read/socket-write wall, thread CPU, call and byte aggregates; correlate to guest request IDs. Preserve existing span boundaries and durable verified ACK. Establish instrumented create-only baseline plus same-binary trace-off control.
- SS-002 DONE (256 KiB rejected; 64 KiB retained): compare host send batching 64 KiB versus 256 KiB, one variable, same images/CPU/concurrency/policy. Accept only total-create improvement, not movement from send to ACK.
- SS-003 DONE (64 KiB gzip input rejected; existing buffering retained): independently compare current gzip input buffering with 64 KiB after the host-buffer decision. Preserve decoder/trailer/expansion/cancellation checks.
- SS-004 DEFERRED (gate not met; no pipeline implementation): a bounded receive/extraction pipeline requires the new correlated evidence to identify a material benefit. Do not implement speculative concurrency.

Use focused 15-second checks and the existing scoped 180-second isolated create-only fixture exception including cleanup. No broad matrix, Compose up/readiness, install/release, production interruption or memory-policy change. Retain failed runs and numbered CSV/SVG/PNG evidence; commit/push each verified increment to the same draft PR. Prior CC/ST/CP gates remain open.
