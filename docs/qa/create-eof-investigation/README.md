# Historical container-create EOF investigation

The original incident remains **unresolved**. This change fixes a diagnostic gap
and adds evidence to distinguish future transport failures; it does not claim that a
controlled EOF, successful retry or normal create has reproduced or fixed the
historical cause. The initial diagnostic increment changed no buffers, deadlines, concurrency,
memory policy, integrity checks or durable acknowledgement rules. The subsequent
[bounded ACK follow-up](ack-deadline/README.md) reproduces and fixes a current
expired-completion-deadline defect without attributing the historical incident.

## What the retained incident establishes

The [original failed receipt](../startup-profile/live/receipts/excluded-unique-2-off.json)
reports the unique-image workload's web container failing during Compose create
with `failed to fill whole buffer`. PostgreSQL and API had been created; worker
creation was concurrent. Total fixture duration was 33.081 seconds, not a timeout.
Guest shutdown, owned-child reaping, cleanup and production preservation passed.
Those observations do not prove every transport worker remained alive throughout.

Tracing was off, both trace arrays are empty, and the retained receipt has no raw
runtime logs, command-call log, request ID, frame progress, failing connection,
worker exit reason or failed-container OOM observation. The original report
explicitly says raw command/runtime logs were omitted. `original-evidence.json`
records the retained-file hash separately from the historical raw-receipt hash;
they describe different serializations and must not be conflated.

The source snapshot accompanying the receipt at `588d2c9` predates negotiated
streamed extraction. Its layer installation uploads bounded binary chunks and
then requests image installation. The same unqualified I/O error could escape
from a host source-blob `read_exact`, handshake, upload staging/completion reply,
or image RPC reply and become a Docker daemon error. The message is therefore
not evidence that Compose itself received a truncated HTTP response. No retained
record identifies which of those reads failed. A successfully delivered guest
validation rejection is decoded as `peer rejected request: <code>`; the observed
bare EOF therefore does not establish an archive-validation failure either.

## Bounded diagnostic changes

- Frame reads retain header/payload progress and the original `io::ErrorKind`.
  Validated payload headers identify message kind and request ID. Partial header
  bytes, JSON payloads, image contents, keys and credentials are never logged.
- Host replies identify the expected request ID and phase: upload staging,
  upload completion, streamed-layer staging/completion ordinary guest RPC or handshake challenge/acknowledgement.
  Image RPC errors also identify the bounded internal operation name; local blob
  reads identify digest/offset/length. Existing peer error codes and retry
  classification remain intact; no operation is retried by this change.
- Guest upload reads and completion writes carry request/phase context. Guest
  worker errors now include the process ID and validated host VSOCK port; worker
  names retain that port for panic diagnostics. This uses the existing error log,
  not a success-path trace stream or additional background task.
- Only EOF before any byte of a new frame is a clean server disconnect. The old
  server swallowed EOF in partial headers and bodies as successful termination,
  hiding the failure from its existing connection-error logger. Partial frames
  now propagate their error; no incomplete request is executed or acknowledged.

The wire bytes and capability negotiation are unchanged. Counters require no
payload copies or new queues; error context is allocated only on failure and is
bounded by fixed header sizes, fixed phase labels and 32-character request IDs.

## Candidate mechanisms and limits

Legacy binary upload sets a one-second I/O deadline, reads the payload, writes it
to staging, and attempts its completion reply using that same deadline. A reply
attempt after expiry fails with `TimedOut`; closing that socket gives its peer an
EOF before the reply header. A deterministic Unix-socket test demonstrates this
mechanism and now distinguishes the writer timeout from the reader EOF. It does
not establish that the historical upload exceeded its deadline. The deadline is
not extended, and no late acknowledgement is fabricated.

A peer disconnect, transport reset, worker failure and truncated local source
can also produce an EOF. The retained incident does not distinguish them. There
is no evidence here assigning causation to HVF, the kernel, memory reclamation,
OOM, storage latency or a particular request. Changing those systems or selecting
a timeout/retry policy on this receipt would be speculative.

## Verification status

Focused framing and authenticated Unix-socket checks cover truncation at every
header/body offset, payload-free diagnostics, interrupted/fragmented reads,
next-frame preservation, clean versus partial disconnects, expired reply
classification, existing correlation and malformed-frame rejection. The partial
frame regression is also checked with the original broad EOF guard to demonstrate
the diagnostic defect. Native-client checks preserve ACK and transient-open
classification. Seventeen distinct focused cases passed. The original broad EOF guard failed
the regression as expected in 0.483 s including cleanup; the corrected guard
passed in 0.405 s. Exact commands, results and deadline/cleanup records are
retained in `validation.json` and `checks/`.

No full benchmark, Compose startup/readiness run, repeated failure-seeking loop,
installation or production interruption is part of this investigation. These are
backend protocol changes with no meaningful application screenshot target; the
focused socket tests and retained diagnostics are the relevant QA evidence.
The final static ARM64 Linux guest cross-build passed; its SHA256 is retained in
`validation.json`. Linux VSOCK execution was not performed. Clippy completed with
warnings (including existing deprecations/style/large-enum warnings); no warning
was suppressed. Formatting and diff checks passed. Host socket tests do not
qualify Linux VSOCK execution or reconstruct the missing historical event.

The historical gate stays open until an actual failing create has correlated
frame/request/worker/transport evidence, or a deterministic reproduction is tied
to the original failing path. Current fixtures already retain bounded runtime
logs even with startup tracing off; retain the first failure without retrying it
into a passing result. Prior memory and durability gates are outside this task.
