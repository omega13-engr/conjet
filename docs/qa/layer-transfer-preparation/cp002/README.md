# CP-002 — measured transfer disposition

Batching is deferred. The unique-image diagnostic retained the existing two-stage acknowledged binary protocol, four-MiB chunk bound, two transfer reservations and all cancellation/admission checks. Added payload-free host spans separate source reads, request/staging acknowledgement, payload writes and completion acknowledgement. No new protocol or capability is needed, so old-guest behavior remains unchanged.

| Host phase, 283 chunks | Elapsed total | Thread CPU total |
|---|---:|---:|
| Source reads | 0.415 s | 0.199 s |
| Header and staging acknowledgement | 0.103 s | 0.008 s |
| Payload write | 3.432 s | 0.898 s |
| Completion acknowledgement | 4.158 s | 0.008 s |
| Enclosing 12 blob transfers, including commit/drain | 8.836 s | 1.180 s |

Guest accepted-upload work totals 4.036 s elapsed / 3.700 s CPU; blob commit is 0.495 / 0.436 s. Guest phases are independently measured on their own clock. They are not subtracted from host phases as exclusive coverage or aligned to host timestamps. Completion waiting includes guest processing, transport and scheduling; payload write includes backpressure. The staging exchange is only 0.103 s across 1,143,627,849 bytes, and available evidence does not isolate material pure acknowledgement latency. Pipelining might overlap transport and hashing, but that benefit is unmeasured and would require protocol complexity, failure/cancellation qualification and bounded backpressure changes. It is not justified by these measurements before addressing known repeated preparation work.

Same archive/config identities and CPU/memory as CP-001. Import 8.425 s, cold Compose 23.735 s, combined 32.160 s. These single diagnostics are not a final performance comparison. Fixture passed in 43.551 s including cleanup; production unchanged, zero OOM flags, 2,227 emitted records, no drops/write/stack/sampling errors. The existing binary-upload test passed in 0.328 s including cleanup, checking bytes, request IDs, staged offsets, truncated/disconnected completion and final offsets. Release compilation/staging passed. No new batching behavior needs qualification. Retained historical EOF remains unresolved.

The new spans subdivide the existing `layer_transfer` interval; comparisons must sum their exclusive coverage with the remaining enclosing-transfer coverage. They do not extend owner-create boundaries. No application UI changed; trace receipts are the relevant evidence.
