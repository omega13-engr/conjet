# CC-004: bounded parsed ancestry reuse

One reconstruction call retains parsed delta receipts under an 8 MiB conservative
allocation charge. The charge includes string capacities and overestimates sparse
BTree node storage; it is not an RSS measurement. Histories exceeding the remaining
budget retain the original reread-on-apply fallback. At most 64 ancestry identities
remain separately bounded. The cache ends with the call; it cannot bypass checks
on a subsequent request or after restart. Existing current-receipt/tree allocations
remain additional to the cache budget. Two simultaneous preparations can each use
this budget; no admission or dynamic memory policy changed.

Every chain, depth, dependency, metadata, alias and extent validation remains in
the replay. Full previous-tree copies are omitted only for legacy non-semantic
replay and preparation paths that do not invoke the semantic delta planner. The
planner retains its original previous-tree view for whiteouts, opacity, type
replacement and inherited hardlink groups. No on-disk format or publication change.

## Paired diagnostic

| Workload | Parent create | Candidate create | Parent parent-processing CPU | Candidate parent-processing CPU |
|---|---:|---:|---:|---:|
| shared | 11.164 s | 11.191 s | 2.402 s | 2.298 s |
| unique | 8.424 s | 8.019 s | effectively zero | effectively zero |

Shared receipt parses fall from 1,248 to 1,020 across correlated operations;
within parent reconstruction, 372 becomes 249. The bounded fallback was exercised
16 times and 228 parsed receipts were reused across independent calls. Cumulative
cache-charge bytes are not a live-memory peak. Unique images have no parent chain
and retain 50 receipt parses. Its timing variation cannot be attributed to ancestry
reuse. Shared total creation is effectively unchanged in this single pair; the
candidate reduces repeat parsing and is retained for final paired qualification,
not accepted as a demonstrated total-create or memory improvement.

All four fresh-disk, two-vCPU / 4096 MiB fixtures passed within 180 seconds including
cleanup. Archives, host binaries, tools, miniz_oxide backend and SHA acceleration
are identical across the pair. No builds or graph refreshes ran concurrently.
Complete trace correlation, zero loss, stopped containers, no start events and
unchanged production were verified. Full startup/readiness is outside this scope.

[parent](parent/) and [candidate](candidate/) retain all receipts, per-container
CSV, guest phases, schedules and memory observations. Independent clocks, missing
server HTTP boundaries and nested stream timings retain their established meanings.

![Parent shared](parent/shared.png)
![Candidate shared](candidate/shared.png)
![Parent unique](parent/unique.png)
![Candidate unique](candidate/unique.png)

## Focused checks

Seven store tests and two pure semantic-planner tests passed, each invocation under
15 seconds including cleanup. The new budget test checks zero/partial/full cache
budgets, identical reconstructed metadata, parse counts 5/4/3, parent bytes unchanged,
and corruption detected by a subsequent call. Existing cases cover restart-readable
receipts, inherited links, whiteouts, malformed deltas, bounded checkpoint fallback,
parent immutability and image removal/corruption. Pure planner cases cover opacity,
root opacity, recreated directories, replacement and alias groups. These focused
checks use ARM64 macOS; Linux guest creation profiles exercise the production build,
but do not repeat the prior Linux mount/fault matrix. Existing Linux semantic
qualification remains retained from ST-002. No storage publication code changed.

Linux release build, staged signatures, Rust formatting and diff review passed;
graphify metadata was refreshed and preserved outside the commit. Prior memory,
idle, historical EOF, in-sync interruption and power-loss gates remain open.
