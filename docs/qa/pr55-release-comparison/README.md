# PR55 release comparison protocol

Status: benchmark qualification is in progress. Merge and publication wait for
comparison review, required independent GitHub approval, and green head CI.
The maintainer accepted the existing measured peaks for this release; this does
not establish broad peak-memory non-regression or resolve historical EOF causality.

Runtime source is `e2c9f8f0e37b3b878bc52e9df77d49e35ad8c0dd`, locally staged as
3.2.0 with its freshly compiled guest and ad-hoc signatures for isolated QA.
This is not a qualified Developer ID release candidate. The required candidate
must later come from the exact reviewed merged main revision.

## Frozen comparison

Reuse `benchmarks/scenarios/docker-comparison-v1.json` unchanged (SHA-256
`2c0875bcd984e256ba25717455ed50360bc7902ed1aa4f7e42794e5279048f68`).
The plan is 91 pairs: one pilot, twelve lifecycle groups with five sessions each,
and six extended suites with five sessions each. Preserve 2,000 lifecycle samples
and ten warmups per session; all other counts and workloads remain in the manifest.
Follow its alternating engine order serially. No historical timings substitute
for this run. Native uses the optimized Native OCI backend, not legacy baseline.
Both use two CPUs and 2,048 MiB. Both perform the same untimed kernel probe before
checking running resources. Native additionally uses the existing untimed lifecycle
completion witness. Kiri is pinned 0.2.2; CLI/plugins match the manifest hashes.
The installed Compose differs, so use the retained verified frozen binary instead.

User-authorized total deadlines are 600 seconds per build case/engine and 180
seconds for each other case/engine, including setup and cleanup. Reserve twenty
seconds for cleanup. Do not reduce counts or chain windows. Record incomplete
cases and halt if owned cleanup or unchanged-production verification fails.
The wrapper retains exited process leaders with `waitid(WNOWAIT)` until their
process groups are terminated, avoiding signals to recycled PIDs. These checks
are common to both engines and may contribute to CLI elapsed times.

Use private ExternalSSD homes/configs, explicit endpoints and disposable disks;
no global context change, installation or production restart. Bind fixtures are
approved only in the isolated Native profile. Resource samples cover the owned
engine tree during suite setup/workload/cleanup, excluding launcher bootstrap.
Retain sampled RSS, physical footprint, CPU, missing-sample counts and raw data;
never interpret RSS alone as physical footprint. Sample storage is bounded at
2,048 observations, sufficient for the authorized windows at 0.5-second intervals.

The separate real ChumMem comparison must retain its Compose configuration and
mount semantics with disposable volumes, a read-only source project and staged
ExternalSSD build contexts. Use two CPUs/4,096 MiB for that stack on both engines.
Report cold/cached builds, same-image import, create, up-to-healthy, HTTP/DB readiness,
warm restarts and cleanup separately. Release remains held until those results
are reviewed too.

## Runner admission evidence

The first Native pilot stopped before samples because removable host mounts were
not enabled in its private profile. The first Kiri pilot stopped before samples
because the capacity check preceded VM startup. Both cleaned up and left production
unchanged. These attempts are retained; neither is a performance result.
Subsequent Native and Kiri pilots passed all twelve groups at 20 samples plus ten
warmups and all pilot probes. Their elapsed totals were 64.550 and 45.308 seconds;
these are runner admission observations, not the full-suite comparison.

Focused cancellation checks cover setup expiry, live-child termination and a
background child surviving its shell leader. They passed in 2.184 seconds with
verified process cleanup. Ruff and `git diff --check` passed. No user-visible app
surface changed in this benchmark harness; screenshots would not verify its
process ownership or timing semantics.
