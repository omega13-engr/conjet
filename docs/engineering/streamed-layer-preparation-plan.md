# Streamed layer preparation — implementation plan

PR #55, branch `feat/persistent-host-shares-compose`; starting head `9d87b98`.
User authorized planning and implementation. Preserve production; no install,
merge or release. Keep Core dynamic memory and all integrity/durability contracts.

## Evidence and intended result

CP fixes reduced shared cold startup to 18.900s and unique to 20.389s. The final
profile still records 1.653GB / 3.431GB of guest SHA work for 321MB / 1.144GB of
uploads. Stored-blob rehashing, decoded spooling and parent-tree reconstruction
remain. Peak aggregate RSS increased and has no accepted explanation. Existing
creation EOF and durability fault-injection gaps remain open.

Use Kiri's architectural idea, not an assumption of equivalent correctness or
performance: receive compressed content, verify/decode/extract as a stream, retain
immutable extracted layers, and compose container roots. Reference inspected:
`libracoder/kiri@f554149a3186ec946e825a168b71c201ad9edbfa`,
`crates/kiri-init/src/linux/layers.rs` and `crates/kiri/src/daemon/vmlink.rs`.
Implement using Conjet's existing ownership, quotas, wire negotiation and tests.
Do not copy source without preserving applicable attribution/license obligations.

```text
Host verified manifest/config + missing layer descriptors
       |
       v
Capability-negotiated length-bounded stream (backpressure, cancellation)
       |
Guest private transaction
  compressed-byte SHA -> decoder -> DiffID SHA -> safe streaming tar extraction
       |                                              |
       +-- byte/expansion/entry limits ----------------+
                                                      v
                                layer-local directory + compact metadata
                                                      |
                          verify digests/semantics -> sync -> atomic publish
                                                      |
                   immutable layer references -> OverlayFS + private upper/work
```

The expected DiffID must be bound to the verified manifest/config before accepting
publication. Never expose staging through a mount, lookup, or success response.
An incomplete frame terminates or explicitly drains its dedicated stream; never
reuse a desynchronized control channel. Keep the existing control-frame size bound.
Existing on-disk formats stay readable. New records are versioned; no silent migration.

## Implementation tasks

### ST-001 — Implement bounded verified streaming extraction
Description: replace decoded-file spool/reread with sequential extraction in a private transaction.
Is blocked by task: none.
Problem and Evidence: decode/spool/DiffID and parent preparation remain material after CP-004.
Approach: introduce a reader-based extractor with compressed SHA and DiffID SHA,
strict declared lengths, decompression limits, archive terminator/trailing-data checks,
path confinement and bounded pending-link metadata. First exercise it from a local
blob reader, separating archive correctness from transport changes. Preserve existing
supported metadata semantics; reject unsupported entries explicitly. No whole-layer RAM buffers.
Acceptance Criteria: malformed lengths/digests/archives, traversal, link escape,
duplicate entries, truncation and cancellation fail without publication; valid outputs
match existing validator fixtures. Counters demonstrate one decoded-byte extraction pass.
Evidence: focused tests and compile result.
Source: guest layer store, layer_format and packed validation.
Review: implemented and focused/live diagnostic verified; [evidence](../qa/streamed-layer-preparation/st001/README.md). Strict Clippy retains the pre-existing exec_fixture argument-count finding.
Next Action: ST-002; no transport or final performance acceptance claim.

### ST-002 — Complete reusable-layer filesystem semantics
Description: avoid full-snapshot fallbacks for ordinary OCI deletion/link/type changes.
Is blocked by task: ST-001.
Problem and Evidence: CP-003 still creates 23,971 inherited hardlinks and reconstructs parent trees.
Approach: implement whiteouts, opaque directories, type replacement and inherited hardlink
semantics using layer-local changes and a validated parent view. Preserve hardlink identity
without mutating a lower inode; use a bounded materialization path where semantics demand it.
Use compact receipts and bounded request-local metadata reuse, not unbounded resident trees.
Keep an explicit checkpoint fallback for kernel lowerdir limits, measure its frequency.
Acceptance Criteria: reference-equivalent merged trees for each semantic fixture, parent
immutability, private upper isolation, restart and prune reachability. Same-digest concurrent
preparation publishes once. No correctness fallback removed without equivalent test evidence.
Evidence: per-reason fallback counters and focused semantic/live checks.
Source: layer_store and sandbox OverlayFS root setup.
Review: version-three semantics implemented; 25 focused tests and live restart/isolation/prune fixture passed. [Evidence](../qa/streamed-layer-preparation/st002/README.md).
Next Action: ST-003 negotiated stream; retain final memory/recovery gates.

### ST-003 — Connect streaming transfer to the extractor
Description: overlap reception, digest verification, decode and extraction without extra spool passes.
Is blocked by task: ST-001 and ST-002.
Problem and Evidence: current transfer and install are separate stages; batching alone was not justified.
Approach: negotiate a new transfer capability; use bounded length-delimited data on an
authenticated stream with backpressure and one final verified publication result. Reuse
existing reservations, quotas, deadlines and cancellation. Validate actual peer capabilities;
keep the old upload/install path for older guests. Cap preparation concurrency at the existing
limit initially. Record peak buffered bytes, bytes processed and transaction outcomes.
Acceptance Criteria: slow reader, mid-frame EOF, wrong digest/DiffID, duplicate owner,
disconnect and disk-full errors clean up and never publish partial layers; old peers work.
If blobs must remain for export/recovery, tee compressed bytes to bounded disk storage and
publish them under the same verified transaction rather than silently dropping functionality.
Evidence: protocol tests, one shared and one unique diagnostic, exact image identities.
Source: registry upload, guest peer/wire, layer service and store.
Review: implementation, focused protocol/store tests and shared/unique live diagnostics passed; [evidence](../qa/streamed-layer-preparation/st003/README.md). Live fault injection and older-peer matrix remain explicit ST-004 qualification gaps.
Next Action: ST-004 memory/recovery attribution before final acceptance.

### ST-004 — Diagnose memory and recovery before acceptance
Latest qualification: [PR55 reliability](../qa/pr55-reliability/README.md) adds
actual balloon convergence on shared/unique workloads and after pressure,
injected EIO, post-rename recovery and observed outstanding-sync process death
with reboot verification. Earlier target-only idle receipts remain diagnostic.
Peak-memory non-regression and historical EOF causation remain unresolved;
process death is not physical power-loss proof. The historical evidence below
is retained without retroactively changing its outcomes.

Description: demonstrate bounded preparation memory and recoverable publication.
Is blocked by task: ST-003.
Problem and Evidence: CP-005 memory gate remains unqualified; EOF cause remains unresolved.
Approach: attribute per-process RSS/footprint, guest anonymous/cache memory and compression
under comparable baseline/candidate conditions. Verify queues/metadata are released and idle
reclaim works. Do not disable compression, inflate guest memory or weaken reclaim to improve
timings. Inject bounded owned-fixture interruption/disk-full at transaction boundaries;
reboot and verify that only complete layers are reusable. Add EOF-stage diagnostics.
Acceptance Criteria: no partial published image, no leaked reservation/mount, active data
canary survives pressure/reclaim. Explain or fix any memory regression; absent evidence is
an open gate. A successful repeat does not resolve the historical EOF failure.
Evidence: recovery receipts and memory comparison, including failed attempts.
Source: existing isolated runtime and pressure fixtures.
Review: memory instrumentation and controlled stream fault diagnostic passed; [incremental evidence](../qa/streamed-layer-preparation/st004/README.md). Actual ENOSPC, two transaction interruption boundaries, reboot content checks and both old-peer directions passed. The active pressure/reclaim canary and reboot passed; idle convergence failed the bounded check. Peak-footprint attribution, historical EOF and interruption inside sync remain open.
Next Action: review the explicit memory/idle/reliability gates; do not relax policy or claim release acceptance.

### ST-005 — Matched profiles and PR timeline images
Description: publish final measured changes against CP-005 and the original profile.
Is blocked by task: ST-001–004.
Approach: same four shared and flattened-unique image identities, two CPUs, 4096MiB,
same tools and optimized binaries. Three serial detailed fresh-disk samples per workload;
matched trace-off control for each; warm/concurrency checks. Reuse existing analyzers,
per-container CSV, exclusive transfer/preparation tables and host-only SVG/PNG previews.
Streaming overlaps transfer/extraction: update correlation labels without double counting
or pretending an overlapping phase vanished. Preserve old metrics and explain new boundaries.
Acceptance Criteria: report import, cold create/up, combined time, per-image components,
CPU/memory/bytes, all failures, trace completeness and cleanup. No performance superiority
claim without matched Kiri measurements. PR remains draft if memory/reliability gates fail.
Evidence: docs/qa/streamed-layer-preparation with before/after images embedded in PR #55.
Source: existing container-create and startup analyzers.
Review: six detailed samples, two same-binary trace-off controls and the separate warm/concurrency fixture passed. [Matched report and timeline previews](../qa/streamed-layer-preparation/final/README.md) retain all measurements and limitations.
Next Action: keep PR draft while memory, idle convergence, historical EOF and in-sync interruption qualification remain open.

## Execution rules

Implement one coherent increment -> focused checks -> diagnostic profile if behavior
changed materially -> review -> conventional commit/push on PR #55. Do not repeat full
suites after each edit. Performance runs are serial and never overlap builds. Use existing
15s focused deadlines and approved 180s total isolated-fixture deadline including cleanup.
Use only ExternalSSD scratch, no persistent jobs, and reap owned processes. Keep failed
receipts. No unproven speed promises; no memory-policy relaxation. Stop expanding scope
once measurements meet this contract; document exact residual gaps instead of retry loops.

## INPROGRESS

ST-004 acceptance: memory footprint attribution, bounded idle-convergence failure and remaining durability/EOF gaps are explicit. ST-005 measurements/report are complete; this does not waive those gates.

## UNDERREVIEW

CP-005 memory/reliability qualification remains open; this plan does not mark it complete.

## DONE

ST-001–003 implementation and focused/live evidence; ST-005 matched measurement/report deliverables. Final acceptance remains gated by the unresolved ST-004 qualifications.

Existing CP implementation and retained profile: `9d87b98`.
