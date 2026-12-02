# Narrow unique-workload peak comparison

Six serial cases passed using the [predeclared order and protocol](protocol.md).
The user explicitly authorized 180 seconds per case including setup and teardown.
Actual harness times were 26.619–27.764 seconds; outer launcher times were below
28.004 seconds. All six verified runtime cleanup, unchanged production state,
complete trace correlation, and zero host/footprint/native sampling errors or
sample loss. No installed runtime was started, stopped or replaced.

Both rebuilt guest hashes exactly match the retained parent `662f93e` and selected
`f8a32a1` binaries. All host and client hashes are identical across these six cases;
see [identities](identities.json). Source is `212c659`, two CPUs and 4096 MiB.
The flattened archive exactly reproduces SHA-256
`49af78eda23e60ed03037385fcde91aa8e4b88c2bb43dfb056b2019f97c4cb9d`.
Source reconstruction verified 34 blobs without modifying the source store.
An initial preparation assigned two tags by array position and was rejected by
identity checks; correcting the container-ID mapping restored the exact archive.
No live case ran with the rejected archive. The initial guest build selected the
wrong Rust compiler; explicitly selecting stable rustc fixed it. Cargo also reused
an old timestamped archive build; refreshing source timestamps forced the candidate
rebuild. Hash checks caught both issues before runtime testing. Build logs remain.

| Pair | Parent peak GiB | Candidate peak GiB | Candidate change |
| --- | ---: | ---: | ---: |
| 1 (parent first) | 5.001 | 4.391 | -12.2% |
| 2 (candidate first) | 4.260 | 4.426 | +3.9% |
| 3 (parent first) | 4.674 | 4.230 | -9.5% |

Parent median/range: **4.674 / 4.260–5.001 GiB**. Candidate median/range:
**4.391 / 4.230–4.426 GiB**. This small cohort does not show a consistently higher
candidate footprint. It does not prove broad peak-memory non-regression, explain
all between-run variation, or qualify the original CP-005 changes against their
older baseline. No acceptance tolerance was introduced after measurement.

![Sampled aggregate peaks](peaks.png)

The same-sample process decomposition localizes the changing peak to Core.
Other-process footprint stays approximately 208 MiB. Core resident and compressed
accounting vary substantially in both binaries. Guest anonymous and supervisor
anonymous maxima stay approximately 10–11 MiB, while guest cached-page maxima span
approximately 1.78–2.15 GiB. Those guest maxima are **not host-peak-aligned** and
must not be subtracted from host footprint or presented as causal proof. Host
compression and guest cache variation remain plausible contributors rather than
a proven allocator/cache regression. Single-layer imports disable ancestry-tree
retention; no memory policy, integrity check, concurrency limit or durability
barrier was changed.

The [CSV](samples.csv) and [JSON](samples.json) contain exact values, peak times,
Core resident/compressed accounting, other-process footprint and guest maxima.
[Lossless receipts](receipts/) preserve all observations. Reproduce CSV, JSON and
SVG with `python3 analyze.py OUTPUT_DIRECTORY`; render `peaks.svg` with
`rsvg-convert` for the PNG. The chart was visually inspected. These are headless
runtime checks with no changed application screenshot surface.

Peak acceptance remains open. Existing idle convergence, post-pressure recovery
and 16-create soak evidence is unchanged; this cohort did not repeat those tests.
Creation times exclude application start and readiness. The previous 8.580-second
observation still does not establish sub-five-second startup. Required submitted
review and final-head CI remain mandatory before merge or the separate storage PR.

Independent read-only review verified all six receipts and the same-sample
accounting identities. It agreed that the earlier +7.6% increase did not reproduce
consistently, but identified absent trace-off controls, shared/multi-layer coverage
and a predeclared non-inferiority margin as limits on broader acceptance. Native
counter reads at these peaks span approximately 4–26 ms. This review is not a
submitted GitHub approval. The analyzer now rejects missing guest fields rather
than treating missing instrumentation as zero.
