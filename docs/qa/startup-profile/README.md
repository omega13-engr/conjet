# Startup profiling audit — no optimization applied

Follow-up: [measured live CPU/storage profile and trace-overhead controls](live/README.md).
See also the [per-container creation profile and host-only timelines](container-create/README.md).
The audit below describes the earlier retained traces; its missing-instrumentation
statements remain historical, not claims about the new live receipts.

Source under investigation: `2933b71`; retained evidence published in `0fb4180`.
This audit reprocesses all six accepted Native fixtures from
`../oci-layer-comparison/`. It does not rerun a VM, change production, or claim a
new benchmark. Input SHA-256 values are recorded in `shared.json` and `unique.json`.

**Status: high-level wall-clock attribution complete for retained samples;
fine-grained CPU, storage, and hypervisor attribution incomplete.** Do not use
this report to claim the complete underlying cause is proven.

## Measured location of the delay

Seconds, medians across three separate disks for each workload. Each metric's
median is computed independently: medians need not sum exactly.

| Boundary | Shared images | Unique images |
|---|---:|---:|
| Host import command | 7.068 | 7.611 |
| Cold Compose create + up/wait | 22.883 | 25.542 |
| Compose create command | 19.113 | 21.724 |
| Create fraction of cold Compose | 83.5% | 84.6% |
| Subsequent up/wait phase | 3.784 | 3.891 |
| Union of correlated native cold-create spans | 18.970 | 21.624 |
| Transfer OR preparation coverage inside that union | 18.901 | 21.542 |
| Remaining native create time outside those spans | 0.070 | 0.074 |

The CLI create boundary and native create union are different boundaries. The
remaining CLI overhead is not assumed to be runtime work. Cold create spans are
selected by container IDs in the first-use event records, excluding warm samples
and diagnostic container creation. Guest timings are never placed on the host
clock. Interval unions prevent counting concurrent operations twice.

For shared images, the host-observed guest-preparation coverage is 16.896 seconds
and transfer coverage is 2.465 seconds. These overlap; **do not add them**.
For unique images, preparation coverage is 14.800 seconds and transfer coverage
is 8.701 seconds, also overlapping. One image's transfer can overlap another
image's preparation. Coverage identifies where the host waits, not the internal
cause of that wait or a formally reconstructed dependency critical path.

The create-ledger wait overlapping cold creates is around 16 microseconds in
both workloads. The measured global create-ledger wait is not the major current
bottleneck. This does not rule out other uninstrumented locks or scheduling waits.
Network readiness and start-response spans occur after creation: their zero
intersection with create spans does not mean they cost zero.

## Host import attribution

`layer_receipt_publication` is an inclusive span around layer validation and
receipt construction, **not just a metadata flush**. Its shared-workload median
union is 5.121 seconds. Of that, 4.202 seconds intersects
`layer_decompression_diffid`. Adding those two values would double-count work.
The unique-workload values are 3.491 seconds and 1.690 seconds respectively.

`disk_layer` includes reading, decoding when compressed, spool writes and DiffID
hashing. The existing span cannot separate these costs. The host import's time
outside these spans is not classified as any particular algorithm or syscall.

## Guest work and source audit

The retained comparison reports shared aggregate validation/extraction/sync work
of roughly 8.094 / 7.797 / 0.707 seconds. These are process-local work totals,
possibly overlapping across operations, not independent wall-clock contributions.
The `validation_ns` timer includes more than validation in the narrow sense.

Verified source paths:

- `jetstream/src/native/oci_stage.rs::publish_layer_receipt`: decodes each layer,
  checks DiffIDs, parses archive entries, applies filesystem history and validates
  final metadata before publishing the host receipt.
- `guest/launch-service/src/layer_store.rs::prepare`: reloads and validates the
  parent metadata tree, builds an inherited-file index, rehashes the stored blob,
  decodes it into a temporary spool, checks DiffID, parses the archive, applies
  history and validates the resulting metadata tree.
- The same function constructs a complete resulting directory tree for each
  chain snapshot. Inherited regular files use hardlinks, not byte copies; directory
  and symlink creation, inherited-file checks and hardlink operations are still
  repeated. New file extents are copied from the decoded spool and hashed. Receipt
  generation, ownership/mode updates and filesystem synchronization also occur.

These operations are confirmed to exist. **Their individual contributions have
not been measured.** It would be incorrect to conclude that parent-byte copying,
SHA-256, `syncfs`, storage latency, or HVF exits individually dominate from this
source inspection alone. In particular, inherited files are hardlinked and the
observed sync work total is much smaller than validation/extraction totals.

## What the next live profile must capture

Instrumentation only; no optimizations or disabled correctness checks:

1. Give each import, image, layer, request and preparation job a correlated ID.
   Add process/clock identity, thread ID, parent span ID, start/end times, explicit
   outcome, and emitted/dropped-event totals. Never record payloads or credentials.
2. Split host import and guest validation into blob hash, decode/spool, archive
   parse, parent receipt load, metadata validation and history application.
3. Split extraction into inherited hardlinks, directories, symlinks, new-file
   copies/hashes, permissions, receipt serialization, flush and atomic publication.
   Count bytes read/written, entries visited, links created and layers reused.
4. Record preparation reservation/channel/lock waits separately from active work.
   Measure per-thread CPU time alongside elapsed time. Their difference is
   off-CPU time, not automatically disk wait.
5. Capture isolated guest disk request counts, bytes, outstanding requests and
   completions during each phase. Use existing HVF exit/wakeup counters if present;
   if unavailable, report that gap rather than assuming a hypervisor cause.
6. Compare trace-off and trace-on runs of the same binary and archive, with fresh
   disks, identical settings, no concurrent benchmarks and alternating order.
   Use three pairs initially; report every sample and overhead rather than
   asserting that instrumentation is free. Sampling must be bounded and drained
   before teardown; saturation invalidates detailed attribution.
7. Preserve image/CLI/binary identity, guest-memory pressure, OOM counts, host
   load and cleanup. Keep 15-second focused tests and the already-approved
   180-second total isolated-fixture deadline including cleanup.

This is the missing profiling specification, **not an optimization plan**. Kiri's
external timing remains a reference; without corresponding internal traces it
cannot establish which Kiri algorithm explains the difference.

## Harness and reproducibility

```sh
python3 -B benchmarks/profile-startup-receipts.py \
  docs/qa/oci-layer-comparison/native-shared-measured-{1,2,3}.json
python3 -B benchmarks/profile-startup-receipts.py \
  docs/qa/oci-layer-comparison/native-unique-measured-{1,2,3}.json
```

The analyzer fails on missing success/cleanup/production evidence, unknown clocks,
invalid intervals, trace-cap saturation and missing cold-container correlation.
It reports per-stage sums and unions distinctly, clips to the cold-create union,
and preserves explicit limitations. A below-cap trace is not proof of completeness
because the original emitter has no loss footer. Source receipts are unchanged.

No trace-disabled control, per-thread CPU attribution, syscall timing or block/HVF
profile exists in these receipts. The report deliberately does not invent them.
No production resources, application settings or runtime algorithms were changed.
