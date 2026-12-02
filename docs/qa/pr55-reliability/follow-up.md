# PR55 packaging and peak accounting follow-up

## Packaging

[Run 46823453341](https://github.com/omega13-engr/conjet/actions/runs/46823453341)
completed native assets and app staging, then failed after approximately 64 seconds
in `hdiutil create`: `hdiutil: create failed - Resource busy`. This is a packaging
failure. It supplies no evidence of a runtime regression. The original log does
not identify the holder of the exclusive resource; a specific Spotlight, mount,
or runner-process cause is not established.

The packaging script now captures verbose output and image/device state, retries
only that exact create error, and fails with the original status after three
attempts. Other failures terminate immediately. The one- and two-second backoffs
are bounded. It does not kill system services or detach any image. Normal image
verification, payload validation and checksumming remain required. CI retains
failure diagnostics as an artifact. This is transient-failure handling, not proof
that the original contention source was removed.

Four regression cases passed: immediate success, busy then success, persistent
busy exhaustion, and non-busy failure. Individual elapsed times were 0.015,
1.080, 3.172 and 0.046 seconds, with cleanup. `bash -n`, actionlint and whitespace
checks passed. A real small HFS+/UDZO image was created and verified locally in
6.967 seconds including cleanup. No fixture image remained attached. This
headless image-creation change has no application screenshot target; the smoke
fixture does not substitute for full packaged-app CI.

## Peak-aligned retained comparison

Run `python3 docs/qa/pr55-reliability/peak-attribution.py` to reproduce
[peak-attribution.json](peak-attribution.json) from four lossless receipts.
Select each run's actual aggregate footprint peak and the Core PID at that same
sample. Do not add independent process maxima or align guest clocks to host time.
The native counter reads span 3–22 ms; these are sampled observations.

Candidate minus parent, MiB at each run's aggregate peak:

| Cohort | Aggregate footprint | Core footprint | Core resident | Core compressed | Other processes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Initial unique pair | -265.891 | -262.953 | -751.719 | +488.844 | -2.937 |
| Converged unique pair | +339.734 | +340.250 | -91.734 | +432.156 | -0.516 |

In the final pair the higher peak is localized to Core, with higher compressed
accounting outweighing lower resident memory. The residual change after resident
and compressed accounting is -0.172 MiB. This is accounting attribution, not proof
of compression as the causal mechanism: these process counters do not identify
which guest objects were retained. The earlier pair's opposite ordering remains
visible. Single-layer unique imports disable ancestry retention, so blaming the
multi-layer retained tree for this difference is unsupported. Peak non-regression
is still unqualified; no policy or cache limit was changed to hide the difference.

## Independent review and EOF scope

A separate read-only agent reviewed `977ed20`, including the ACK helper and
bounded ancestry paths. It found no new correctness defect in those inspected
paths. It confirmed that checked aggregate accounting, transaction cleanup and
receipt revalidation do not by themselves bound total VM footprint. This is
independent analysis, **not a submitted GitHub approval**.

The ACK regression demonstrates storage consuming the old receive deadline and
the corrected bounded reply window beginning after storage returns. Incomplete
payload, storage failure and peer-disconnect checks remain relevant. The 16-create
trace-off soak observed no EOF in its four declared import/create cycles. Neither
proves what caused the historical EOF; its missing request/frame/runtime evidence
cannot be reconstructed from a successful later run. The host's overall upload
deadline is unchanged, so arbitrary storage stalls are not qualified.

Do not merge until peak acceptance, final-head CI and required submitted review
are satisfied. The separate storage PR waits for that merge. The 8.580-second
result remains one creation-only observation, not sub-five-second startup.

The authorized [six-case live comparison](peak-followup/README.md) subsequently
completed with exact workload and guest identities. Mixed pair directions and
Core accounting variation persist; all raw receipts and a reproducible chart are
retained. This adds attribution evidence without claiming the broader gate passed.
