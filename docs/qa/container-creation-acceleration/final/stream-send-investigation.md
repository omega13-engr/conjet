# Stream-send investigation and readable timeline keys

Retained-data analysis of the final CC candidate; no new runtime experiment or
optimization. Source receipts and numeric CSVs are unchanged. Three detailed cold
samples per workload; values below are independently calculated medians.

## What the sending span actually measures

`jetstream/src/native/client.rs::transfer_layer_stream` starts
`stream_payload_send` before its bounded loop of `file.read_exact` and
`stream.write_all`. Consequently the span includes source reads, host transport
work and blocked writes/backpressure. These operations have no independent timers
inside this span. Legacy upload source-read timers do not fill this streaming gap.

After sending, `stream_verified_ack` wraps reading and validating the final
prepared reply. It can include remaining guest preparation, publication and reply
transport. The initial staging reply occurs before payload sending and can include
admission/preparation waiting. None of these are pure network-latency measurements.

## Current candidate, shared images

Seconds, medians over three samples from `containers.csv`:

| Image | Owner create | Payload send | Verified ACK wait | Final bind RPC | Correlated guest CPU |
|---|---:|---:|---:|---:|---:|
| PostgreSQL | 5.030 | 2.509 | 1.973 | 0.448 | 4.539 |
| API | 1.389 | 0.734 | 0.345 | 0.268 | 1.183 |
| Worker | 0.540 | 0.083 | 0.041 | 0.308 | 0.468 |
| Web | 4.594 | 1.876 | 1.759 | 0.902 | 4.141 |

The unique candidate payload-send medians are PostgreSQL 2.365s, API 0.704s,
worker 1.299s and web 2.188s. Compressed shared and flattened uncompressed unique
workloads perform different decoding/history work; do not attribute differences
solely to transport or deduplication.

Shared aggregate guest CPU medians from `guest-phases.csv` include streaming
decode/extraction 3.985s, parent receipt/tree 2.295s, filesystem construction 0.792s,
history reuse validation 0.662s. DiffID hashing is now 0.498s and is nested within
processing. Do not add these nested CPU values to host elapsed durations or align
independent host/guest clocks. Guest work can overlap across containers.

## Finding and next diagnostic

Guest processing is a substantial contributor; the long sending interval is not
proof that the host transport itself is defective. SHA acceleration improved
creation without changing the host binaries, supporting a guest-processing
contribution to the overall improvement. Existing traces cannot quantify how much
of a particular send interval was blocked by guest computation versus transport.
The profile also retains substantial post-send waiting and parent-tree work.

Do not increase buffers/concurrency or change the storage driver on this evidence
alone. The smallest next instrumentation, if pursued, is bounded aggregate
source-read and socket-write wall/thread-CPU/count/byte measurements inside the
existing send loop; correlate with guest receive/write/decode counters by request
ID. Off-CPU socket time still does not independently identify the blocking cause.
Use a same-binary trace-off control to quantify instrumentation effects. A separate
transport-only control would have a different validation/durability contract and
must never be presented as equivalent container creation. No such experiment ran
for this investigation.

## Chart changes

- 01 blue: source reads plus payload sending/backpressure.
- 02 orange: waiting for verified completion.
- 03 green: final guest bind RPC, not total guest preparation.
- 04 burgundy: remaining combined streaming/preparation coverage.
- Stable numeric keys appear on wide bars and all legend swatches; exact category
  and duration remain in SVG tooltips. Short segments retain the same color mapping.
- Every final chart identifies workload, cache state, parent/candidate and sample.
- All 36 final timelines and PNG previews were regenerated on unchanged axes and
  unchanged numeric evidence. Historical reports retain their historical palette.

See [candidate shared sample 2](timelines/final-shared-cold-candidate-2-detail.png)
and [its parent](timelines/final-shared-cold-parent-2-detail.png).
