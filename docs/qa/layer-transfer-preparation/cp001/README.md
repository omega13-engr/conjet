# CP-001 — incremental upload verification and atomic publication

Uploads now own their staging file, SHA-256 state and quota charge together. Strictly ordered accepted chunks update the digest after a complete write. A failed/partial write poisons the upload; replay and commit then fail. Commit validates accepted length, file length and digest, synchronizes that same file, publishes without replacing an existing blob, and synchronizes destination/source directories. Published quota remains charged even if a subsequent directory sync fails. Existing stored-blob hashing and DiffID validation remain.

Eleven focused layer-store cases and three reservation/cancellation cases passed under individually enforced 15-second deadlines. Coverage includes same-inode publication and absence of commit-time reread/hash/copy, corrupt/truncated/out-of-order uploads, injected partial-write poisoning, cancellation before/after file sync, concurrent same-digest publication, wrong-store ownership, abandonment, restart, quota and snapshot semantics. Linux release compilation and Swift staging passed. No protocol change or old-guest capability change.

One diagnostic uses the **same unique archive SHA-256 and all four image identities** as the baseline, two CPUs and 4096 MiB, dynamic memory unchanged. It passed in 45.252 s including cleanup, with 1,096 emitted trace records, zero loss/stack/sampling errors, no container OOM flags, unchanged production and complete cleanup. Raw command/runtime logs are omitted; receipt hash retained.

| Metric | Baseline detailed median | CP-001 diagnostic |
|---|---:|---:|
| Import | 8.039 s | 8.407 s |
| Cold Compose | 27.004 s | 23.922 s |
| Import + cold | 35.044 s | 32.329 s |
| Guest blob commit elapsed / CPU | 6.188 / 4.899 s | 0.253 / 0.197 s |
| Guest accepted-upload elapsed / CPU | 0.327 / 0.281 s | 3.993 / 3.664 s |

Hashing moved into upload; the smaller commit span alone is **not** the end-to-end benefit. Counters retain 1,143,627,849 transferred bytes and 283 acknowledged chunks. Commit has no blob-copy or hash operations; stored-content verification during preparation is still present. Exclusive per-image transfer is 3.347/1.149/1.358/2.656 s for PostgreSQL/API/worker/web. The remaining transfer interval includes host reads, transport, guest work and acknowledgements; it does not prove a round-trip bottleneck. One sample is diagnostic, not a statistical performance claim. The previously retained EOF failure is not claimed fixed.

![CP-001 unique host timeline](timeline.svg)

No application UI changed; runtime receipts and the report timeline are the relevant evidence. Continue CP-002 disposition before changing snapshot construction.
