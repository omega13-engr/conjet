# Transaction-scoped verified ancestry reuse

Subsequent [PR55 reliability qualification](../pr55-reliability/README.md) adds
bounded actual idle/reclaim and process-fault/reboot evidence on the selected
guest. Peak-memory non-regression and historical EOF causation remain open.
The original measurements and limits below are unchanged.

Status: multi-layer transaction reuse implemented and scoped comparison complete.
The all-image variant was rejected; single-layer imports retain the original path. Parent is `662f93e`, including the separate legacy ACK
fix. Historical unexplained EOF remains open; see the [causal limits](../create-eof-investigation/ack-deadline/README.md).

## Measured opportunity

[Retained parent work](retained-parent-work.csv) was extracted before the reuse
implementation. In the shared workload, PostgreSQL had 16 base-tree
reconstructions and 562 receipt parses; its parent-tree work totaled 1.233 s.
The web image had 14 base-tree reconstructions and 304 receipt parses, with
1.053 s parent-tree work. These are nested totals across guest requests, not
exclusive wall coverage or predicted critical-path savings. Receipt parsing,
semantic delta replay and metadata validation overlap within these totals.

## Implementation and invariants

For multi-layer histories, one logical tree follows a query/install transaction under its existing
connection lease. Preparation moves the tree into the next layer; retention
does not clone the tree or change its Arc hardlink groups. A shared atomic
budget caps conservative retention charges at 16 MiB, with 8 MiB per transaction. The
charge conservatively includes sparse BTree nodes, strings, entries, Arc
allocations and receipt proofs. A full budget discards retention and uses the
ordinary reconstruction path. It is not an RSS measurement or memory-policy
change.

Every hit reparses and validates each receipt and compares a SHA-256 of all
canonical receipt fields with the exact fields previously replayed/validated.
It also checks snapshot ownership, format markers and root directories. Exact
config and chain identities bind extraction policy. Receipt mutation fails the
request; it is not converted into a cache miss that could conceal corruption.
Older segments beyond checkpoints still receive the existing history checks.
Other installed-image bindings retain their existing independent validation.

Query replacement, abort, successful installation and disconnect release the
retained tree. Guest restart creates a new service/budget; nothing is persisted.
Pruning/removal retain the existing maintenance exclusion and lease checks.
No durable ACK, content digest, snapshot fsync/publication, worker limit,
reservation policy, decoder, transfer buffer or dynamic-memory control changes.
Structural sharing beyond the existing Entry Arcs was not introduced.

The first candidate retained single-layer trees too. It was rejected: unique
create times were 8.690 s traced / 8.966 s untraced versus parent 8.176 /
8.575 s. An opposite-order traced pair also favored the parent (candidate
9.393 s, parent 8.306 s). Sync and extraction work varied materially; these
observations do not establish a kernel, memory-governor or disk cause. The
selected implementation disables retention for one-layer manifests and uses
the original preparation, history and binding reconstruction paths. A focused
regression checks their reconstruction count and absence of cache activity.


The intermediate guarded build (`selected` in the raw index) is also retained.
Final review found its new receipt local remained alive through synchronization;
the original temporary was dropped immediately after serialization. The final
build restores that drop point. This is a source-established lifetime correction,
not proof of the cause of the variable unique-image timings. The final selected
group is named `final`; `checks/guarded-receipt-lifetime.patch` recreates the
intermediate lifetime from the final source for audit.

## Matched create-only results

All 18 serial fixtures passed within 23.0–28.6 seconds including cleanup, with
production unchanged. Same four image/config identities and archives, two guest
CPUs, 4096 MiB configured memory and unchanged dynamic-memory controls. Only the
guest supervisor binary differs. [Binary/archive identities](matched/identities.json),
[all runs](matched/runs.csv), [per-container rows](matched/containers.csv),
[guest work](matched/ancestry-work.csv), [correlated request work](matched/guest-requests.csv).

| Workload/control | Parent seconds | Selected seconds | Change |
|---|---:|---:|---:|
| Shared, trace on | 11.172 | 8.934 | -20.0% |
| Shared, trace off | 11.405 | 8.580 | -24.8% |
| Unique, trace on | 8.176 | 9.339 | +14.2% |
| Unique, trace off | 8.575 | 8.071 | -5.9% |

These are individual matched observations, not population estimates. Shared
creation improved by 20.0% traced and 24.8% untraced in the final pair. Unique results are mixed; **no unique-image
speedup or stable latency claim is established**. The final unique trace contains
zero ancestry-cache operations, confirming the single-layer guard ran. The
additional parent unique trace was 8.306 s; the selected traced result also
remains slower than that observation. No retries or omitted runs turn that into
a pass on a performance target.

Within the shared traced workload, parent-tree nested wall work fell
2.448 → 0.546 s; full-base reconstruction count fell 44 → 12. The selected trace
contains 32 verified hits and three bounded-retention fallbacks. History
validation work fell 0.722 → 0.454 s. These totals overlap other work and must not
be summed into total-create savings. Source/send/verified-ACK boundaries are
unchanged; transfer and extraction overlap. Host/guest work is correlated by
request ID without aligning independent clocks or inferring a critical path.

| Image | Shared owner seconds, parent → selected | Unique owner seconds, parent → selected |
|---|---:|---:|
| PostgreSQL | 4.842 → 3.435 | 3.502 → 4.019 |
| API | 1.358 → 1.319 | 1.217 → 1.270 |
| Web | 4.854 → 4.027 | 3.342 → 3.935 |
| Worker | 1.693 → 1.618 | 2.484 → 2.654 |

Client intervals, Compose submission gaps and concurrency are retained in each
profile's schedule, separately from owner work. Owner spans do not include HTTP
entry/parsing or response serialization/write; those missing boundaries remain
explicit on the charts. The time axis is the host clock only, fixed at 20 seconds.

Same-binary trace-on minus trace-off differences were +0.354 s shared and
+1.267 s unique for the selected build. This single pair per workload cannot
separate instrumentation overhead from run-to-run variation. Host sampled RSS
and footprint vary substantially across the cohort; these runs do not establish
a memory improvement, stable idle behavior or a kernel/VM/storage cause.

### Numbered visual evidence

[01 shared parent SVG](matched/timelines/01-ar002-shared-detail.svg) ·
[09 shared final SVG](matched/timelines/09-ar006-shared-detail.svg) ·
[02 unique parent SVG](matched/timelines/02-ar002-unique-detail.svg) ·
[10 unique final SVG](matched/timelines/10-ar006-unique-detail.svg).
The [chart index](matched/chart-index.json) also retains rejected-variant and
opposite-order comparisons. Final and parent PNG previews were visually inspected.

![01 shared parent](matched/timelines/01-ar002-shared-detail.png)
![09 shared final](matched/timelines/09-ar006-shared-detail.png)

## Verification and review

Thirteen distinct focused cases passed in 20 successful invocations; each had an
enforced 15-second deadline and verified cleanup (largest observed case 1.718 s).
The old ACK path's expected failing regression remains retained. Rustfmt and
`git diff --check` passed. ARM64 Linux release build passed. Linux Clippy passed
with two warnings: unused test compatibility wrappers and an existing exec
argument-count warning. An initial Clippy invocation selected the Homebrew
rather than Linux-capable driver; the failed log and corrected-toolchain run
are both retained. No dependency or toolchain installation was performed.

All 54 reporter-generated files reproduced byte-for-byte from the raw receipts.
The additional ancestry CSV is a reduction of those per-request rows. Review
covered cache lifetime/lock ordering, atomic budget release, immutable receipt
identity, checkpoint ancestry, policy keys, hardlinks, failed publication,
pruning exclusion and old-peer paths. This increment does not qualify the
unrun Linux fault/durability or long idle/RSS scenarios.

Selected guest SHA-256:
`c8e82950d5b6f28cf63f3b6387ffc6f60d4e41934e8760c4db42f73ce3acad02`.
The actual guest reports ARM64, SHA2 HWCAP enabled, kernel `6.12.86-conjet`,
and no registered EROFS. Decoder and kernel features were not changed.

Reproduction uses `checks/run-profile.py.txt` serially with the four staged
binary groups recorded in `matched/index.json`; `benchmarks/report-stream-send.py`
consumes those receipts and the retained image identity map. The rejected
all-image source is retained as `checks/rejected-all-image.patch` relative to
`662f93e`, plus `checks/rejected-layer-ancestry.rs.txt` at the module path. Builds,
profiles, helper commands and generated scratch stayed on ExternalSSD. Final
owned-process/socket and scratch cleanup is recorded in `cleanup.json`.

## Validation limits

Focused checks cover tree equivalence, hardlink identity, ancestor mutation,
missing roots, format markers, cancellation, bounded retention/release,
whiteouts/checkpoints, failed streamed publication, policy identity and pruning.
The existing archive-generation command was initially misclassified as one
15-second test and killed after 13 seconds; its failed log is retained. The
incomplete archive and orphan scratch were removed, no helper remained, and
artifact generation then used the existing per-helper 13+2 second bounds.
The regenerated unique archive matches the prior SHA-256 exactly.

This is headless container-create work: numbered timeline images are the visual
evidence. No app UI, container start/readiness or full startup target is tested.
Memory/idle and fault-durability gates remain open; short successful creation
fixtures cannot close them.
