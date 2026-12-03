# Predeclared unique-workload peak comparison

Six serial fresh create-only cases: parent, candidate, candidate, parent, parent,
candidate. Guest sources 662f93e and f8a32a1; one rebuilt host bundle from 212c659.
Two vCPUs, 4096 MiB ceiling, identical pinned unique-services archive. Detailed
tracing and native memory sampling enabled on both sides. No application start,
pressure injection, idle soak, policy change or production endpoint operation.
Each case has an authorized 180-second total budget including teardown.

Retain every receipt and failure. Stop after a cleanup failure. Compare actual
aggregate-footprint peak samples, same-sample Core resident/compressed/footprint
and other-process footprint, guest anonymous/cache/dirty ranges, and creation
wall times. Report pair direction and median/range; do not sum independent peaks
or align guest clocks. This small attribution cohort does not establish universal
non-regression or reopen existing qualified idle/pressure results. Do not select
samples or invent a tolerance after seeing results. Persistent larger candidate
footprint remains an acceptance blocker; an accounting decomposition alone does
not prove causality.
