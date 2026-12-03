# Legacy upload ACK and transaction-scoped ancestry reuse

Approved scope: PR #55, existing branch. No install, release, EROFS, persistent
index, scheduler changes or full startup benchmark. Preserve dynamic memory,
integrity, durability, production and historical uncertainty.

1. AR-001 DONE (current mechanism only; historical cause open): reproduce a legacy completion ACK after its receive
   deadline expires; fix only a proven defect. Keep the original unexplained EOF open.
2. AR-002 DONE: quantify repeated ancestry reconstruction with retained
   receipts and a matched create-only parent profile before changing reuse.
3. AR-003 DONE (multi-layer only; all-image variant rejected): bounded transaction-owned verified ancestry reuse, tied to
   connection/generation and query leases; retain policy identity, pruning,
   hardlink semantics and validation. No structural sharing without evidence.
4. AR-004 DONE (final binary qualified; historical gates remain open): focused regressions, serial matched parent/candidate create-only
   profiles with identical images and trace-off controls, numbered CSV/SVG/PNG
   evidence, review, incremental commits/pushes, and owned-resource cleanup.

Focused tests use an enforced 15 seconds including cleanup. Only isolated
create-only fixtures have the existing 180-second total exception. All scratch,
builds and temporary scripts stay under ExternalSSD. No concurrent benchmarks.

Evidence: [matched report](../qa/verified-ancestry-reuse/README.md). Shared create
improved 20–25% in this cohort. Unique measurements remain mixed; no unique
performance claim. Historical EOF, long-idle/RSS and fault-durability gates stay
open. No persistent index or new structural-sharing representation was added.
