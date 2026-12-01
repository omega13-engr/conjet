# Layer transfer and guest preparation: measured improvement plan

Scope: PR #55, `feat/persistent-host-shares-compose`. Implement narrow increments,
then rerun the existing container-create profile and publish matching timeline
images. Preserve Core dynamic memory, production runtime, validation, durability,
API semantics, cancellation and bounded resource use. No installation or release.

## Evidence and target

Baseline: `70d9204`, with runtime instrumentation `6d07dca` and retained evidence
under `docs/qa/startup-profile/{live,container-create}`. Shared owner-create medians
for PostgreSQL/API/worker/web are 10.448/3.019/0.593/7.337 seconds. Exclusive transfer
is 1.109/0.381/0.079/0.920 seconds; guest RPC is 9.290/2.553/0.475/6.480 seconds.
Unique transfer is 3.914/1.304/2.073/4.128 seconds in that same image order.
These are independent medians; concurrent operations and nested work are not additive.

Target: lower cold create and import-plus-create wall time on identical images,
with no warm-start, correctness, memory or cleanup regression. Sub-5ms cold image
preparation is not a promised acceptance criterion. Do not move preparation into
import and claim an end-to-end improvement unless combined time also improves.

## Proposed architecture

```text
Host immutable blobs -- query missing content --> Guest transfer reservation
        |                                               |
        +-- bounded binary upload ----------------------+
                                                        |
                                   write + incremental digest validation
                                                        |
                                   durable atomic blob publication
                                                        |
                                   decode + DiffID verification once
                                                        |
                                   isolated layer-local extraction
                                                        |
                                   durable immutable layer + compact receipt
                                                        |
Container create: reference validated layer chain -------+
Container start: read-only lower layers + private OverlayFS upper/work
```

Existing snapshot construction recreates the resulting namespace for intermediate
layers. Layer-local extraction is a proposed replacement, not an assertion that
the current private root mount lacks OverlayFS. First verify the existing mount
contract and kernel features. Preserve old snapshot readability; version new
receipts and never reinterpret the existing on-disk format silently.

## BACKLOG

None. Batching and streaming extraction have evidence-based deferrals recorded below.

## Execution rules

Fix one coherent cause -> focused regression checks -> one diagnostic create profile
-> review evidence -> commit/push increment. Reserve final repeated comparison for
the final candidate; do not repeat the full compatibility suite after each edit.
Run independent unit checks together only within CPU/memory budgets. Never overlap
live performance fixtures with builds or other benchmarks. Use the existing deadline
skill: 15s focused cases, previously approved 180s isolated startup fixture including
cleanup. All generated files stay on ExternalSSD scratch, with owned-process cleanup.
Do not silently extend a deadline. Keep failed receipts and mark incomplete honestly.

No performance claims based solely on operation counts or summed CPU. Report observed
wall-clock improvements and uncertainty. Dynamic memory must remain enabled and retain
reclaim behavior; admission and bounded extraction must remain safe under pressure.

## INPROGRESS

None. Implementation and measured comparison are delivered; CP-005 retains the memory acceptance gap.

## UNDERREVIEW

### CP-005 — Publish matched before/after profiles and timeline images
Description: qualify final candidate with the same report boundaries and image identities.
Is blocked by task: CP-001–004 implemented or explicitly evidence-deferred.
Approach: same shared and flattened unique PostgreSQL/API/worker/web config/layer
identities as baseline, same CPU/memory and Docker/Compose tools, fresh isolated disks.
Reconstruct archives only from verified retained identities and record any outer
archive hash change. Run serially. Reuse existing analyzers rather than inventing
new timing boundaries. Three detailed samples per workload; check same-binary trace
off/on overhead with a matched control pair per workload, expand only if inconsistent.
Acceptance Criteria: per-image owner wall/CPU, exclusive transfer/guest RPC/drain/
remainder and guest component tables; per-container CSV; six host-only SVG timelines
embedded in the PR report alongside baseline images. Include cold create, import+
cold, warm checks, memory/CPU/bytes, OOM status and cleanup. No dropped traces or
identity mismatches accepted. Investigate any recurrence of the retained EOF failure;
never retry until passing or call it fixed from a successful repeat.
Evidence: commit report and raw receipts, update PR #55 with image previews and links.
Source: `profile-container-create.py`, `analyze-startup-profile.py`, retained reports.
Review: report delivered in `docs/qa/layer-transfer-preparation/final/README.md`: six detailed samples, two same-binary controls, warm/race checks and matched-scale timelines. Latency improved, but peak aggregate RSS increased; memory non-regression remains unqualified. Historical warm-maximum/cross-engine gates and EOF root cause remain unresolved. Keep draft.
Next Action: qualify peak memory with comparable per-process footprint/compression evidence; do not infer causation from final counters or change memory policy speculatively.

## DONE

### CP-004 — Remove remaining decode/spool passes only where proven redundant
Description: reduce repeated byte processing after the snapshot change is measured.
Is blocked by task: CP-003.
Problem and Evidence: guest shared decode/spool/DiffID totals 5.772s elapsed/5.646s CPU.
Approach: combine decode, DiffID hashing and validated extraction into unpublished
staging when the archive validator can operate incrementally. Preserve deferred
hardlink handling, whiteouts, limits and final validation. If random access remains
necessary, retain bounded disk spooling and document the reason; no whole-image
memory buffering. Never replace required digest verification with size-only checks.
Acceptance Criteria: malformed archive/digest/link tests pass; no unvalidated layer
becomes visible; counters prove fewer decoded-byte passes and matched total time
improves. Retain the validated path if streaming does not improve measured behavior.
Evidence: before/after passes, bytes, CPU, disk traffic and container-create profile.
Source: archive decoder/validator and guest layer extraction.
Review: discarded extraction hash removed; required hashes and bounded random-access spool retained. Twenty focused tests and one diagnostic passed; see `docs/qa/layer-transfer-preparation/cp004/README.md`.
Next Action: CP-005 final matched profiles and controls.


### CP-003 — Materialize layer changes rather than complete intermediate trees
Description: introduce versioned immutable extracted layers and compose them at start.
Is blocked by task: CP-001; execute after CP-002 disposition to isolate measurements.
Problem and Evidence: shared filesystem construction totals 8.719s elapsed/8.077s CPU,
including 131,602 inherited hardlinks and 3.285s receipt serialization/sync work.
Approach: implement bounded layer-local extraction and compact delta receipts; reuse
content identities and existing preparation reservations. Validate whiteout/opaque
directory translation, hardlinks to inherited paths, symlink/path traversal, ownership,
modes, supported xattrs, and lowerdir ordering against the existing semantic contract.
Use a private writable upper/work per container. Explicitly handle kernel lowerdir
limits and old snapshots with a validated bounded fallback. Keep final merged-tree
validation where required until equivalent validation is proven; do not skip checks
to hit a speed target. Prune must retain all layers referenced by active roots.
Acceptance Criteria: focused layer semantics plus restart/prune/concurrent create,
read-only lower immutability and upper isolation pass. Image content and service
readiness match baseline. New shared layers avoid rebuilding inherited namespaces;
CPU/entry/receipt counts and cold-create wall time show the actual effect.
Evidence: one matched profile after the coherent implementation; preserve failed runs.
Source: `layer_store.rs`, `layer_service.rs`, sandbox root-mount implementation.
Review: implemented with version-one checkpoints; focused tests and live isolation/restart/prune passed; initial regression and revised diagnostic retained in `docs/qa/layer-transfer-preparation/cp003/README.md`. Final concurrency checks passed in CP-005; memory acceptance remains unqualified.
Next Action: CP-004 measured redundant extraction hash.


### CP-002 — Bound and measure transfer batching
Description: reduce chunk acknowledgement overhead only if CP-001 leaves it material.
Is blocked by task: CP-001.
Problem and Evidence: host reads one bounded chunk, uploads, waits for acknowledgement,
then advances. Transport wait itself is not yet isolated as the root cause.
Approach: measure remaining transfer cost first. If material, add capability-negotiated
bounded batching/windowing with explicit sequence/offset checks, cumulative accepted
offsets, backpressure and cancellation. Keep existing control-frame limits and the
old-guest path. Set and document a small fixed byte budget shared across transfers;
do not raise concurrency or allocate a whole layer in RAM.
Acceptance Criteria: corruption, disconnect, delayed acknowledgement and cancellation
tests pass; no unbounded queues; old guest interoperates; measured transfer improves
without larger total creation time or memory pressure. If no material transport
bottleneck remains, document measured deferral instead of speculative protocol work.
Evidence: bytes/chunks/acknowledgements/in-flight peak and matched before/after timings.
Source: `registry.rs`, binary upload wire and peer handling.
Review: measured deferral; staging acknowledgements total 0.103 s across 283 chunks; see `docs/qa/layer-transfer-preparation/cp002/README.md`.
Next Action: CP-003 layer-local preparation; retain bounded existing protocol.


### CP-001 — Stream the upload digest and publish the existing staging file
Description: eliminate avoidable commit-time reread/copy of freshly uploaded bytes.
Is blocked by task: none.
Problem and Evidence: upload writes and blob commit are distinct; unique guest
blob commit totals 6.188s elapsed/4.899s CPU. Transfer currently uses acknowledged
binary chunks. This does not prove round-trip latency is the dominant cost.
Approach: audit `layer_service::Transfer/write` and `layer_store` commit; maintain
SHA-256 state while accepting strictly ordered bytes, validate size/digest at commit,
sync the staging file and atomically publish it within the same filesystem. Reuse
the existing quota/reservation and parent-directory durability protocol. A partial
write poisons the transfer; it must not be retried as a successful full chunk.
Acceptance Criteria: corrupt/truncated/out-of-order uploads rejected; cancellation,
disconnect, concurrent same-digest uploads and restart never publish partial data;
successful commit does not recopy/re-hash the full staged blob. Existing stored
content checks remain unless an explicit immutable-content trust contract proves
an equivalent validation path. Profile commit/transfer bytes, CPU and wall time.
Evidence: record focused results and one matched diagnostic profile before proceeding.
Source: `jetstream/src/native/docker/registry.rs`, `guest/launch-service/src/layer_service.rs`, `layer_store.rs`.
Review: focused tests and one same-identity unique diagnostic passed; see `docs/qa/layer-transfer-preparation/cp001/README.md`.
Next Action: CP-002 measured transfer disposition.

Baseline profiling and per-container attribution: evidence through `70d9204`.
