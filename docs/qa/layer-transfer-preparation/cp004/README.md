# CP-004 — remove a discarded extraction digest

The extraction copy computed SHA-256 over each already-verified decoded extent and discarded the resulting digest. That computation is removed. Stored-blob hashing, complete decoded DiffID verification, exact extent lengths, byte/quota limits, cancellation, final tree validation, sync and atomic publication remain unchanged.

The parser uses seekable tar entries, deferred hardlinks and validated random-access extents. Bounded disk spooling therefore remains; combining decoding with publication would need a different validator and is deferred. No required integrity check is replaced with a size check.

Twenty focused layer/format/reservation cases passed in 3.531 s including cleanup. The new regression verifies that preparation still hashes the full tar twice (stored-blob identity and DiffID), copies the exact payload and performs no extraction hash. Existing corruption, malformed archive/link/history, cancellation, quota and atomicity cases pass. Linux release compilation and Swift staging passed.

One same-identity shared diagnostic passed in 38.317 s, production unchanged and cleanup complete, no OOM flags, 1,348 emitted records and zero loss/stack/sampling errors. Guest filesystem construction changed from CP-003's 4.982 s elapsed / 4.792 s CPU to 2.949 / 2.553 s. The extraction SHA phase is absent: 990,563,490 bytes of discarded hash processing were removed. Required hash operations remain (1,653,376,828 total guest hash bytes, including accepted uploads). Decoding still processed 1,010,710,528 bytes into the bounded spool.

Cold Compose was 21.140 s and import 7.118 s, combined 28.258 s, versus the prior single diagnostic's 22.000 / 6.673 / 28.674 s. Independent phase variation and concurrency mean the removed nested CPU time is not an equal end-to-end saving. Final repeated comparisons remain CP-005; this diagnostic is reused as its first shared detailed sample because the staged binaries are unchanged. The historical EOF is not claimed fixed.

![CP-004 shared host-only timeline](timeline.svg)

No application UI changed; runtime receipts and timeline are the relevant evidence.
