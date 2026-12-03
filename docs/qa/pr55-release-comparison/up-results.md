# Matched prebuilt ChumMem Compose-up results

Three alternating pairs; one first up and one warm up per engine/case.
All times below are milliseconds except CPU seconds and memory MiB.
Readiness columns are sequential verification upper bounds from the same up start,
not independent earliest-ready events. Warm timing excludes the preceding down.

| State | Engine | Samples / failures | Up median | Health verified | DB verified | API verified | Web verified |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| first | native | 3 / 0 | 12,633.6 | 12,953.9 | 13,062.0 | 13,182.8 | 13,191.8 |
| first | kiri | 3 / 0 | 8,535.9 | 8,802.3 | 8,897.4 | 8,979.3 | 8,987.3 |
| warm | native | 3 / 0 | 3,337.2 | 3,630.3 | 3,752.8 | 3,867.5 | 3,874.7 |
| warm | kiri | 3 / 0 | 3,150.3 | 3,458.9 | 3,570.0 | 3,651.2 | 3,660.7 |

Setup, cleanup, case duration and CPU are per-case medians; memory is the maximum sampled peak across cases.
Resource sampling spans import, both ups, verification and Compose cleanup; launcher bootstrap is excluded.
These are sampled peaks, not continuous maxima.

| Engine | Cases / failures | Import ms | Compose cleanup ms | Launcher elapsed ms | CPU s | Peak RSS MiB | Peak footprint MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| native | 3 / 0 | 7,079.6 | 2,628.0 | 36,603.6 | 21.9 | 3,426.8 | 3,409.0 |
| kiri | 3 / 0 | 1,590.1 | 2,155.9 | 20,285.2 | 9.6 | 3,018.1 | 1,773.1 |

First up uses a fresh isolated engine and empty disposable volumes after importing the same images.
Warm up retains the engine, its cache and initialized volumes. Host page cache is uncontrolled.
Two CPUs and 4,096 MiB on each engine; real Compose settings and read-only migration bind semantics.
No build, pull, global context change, production restart or installation occurred in this cohort.
Prebuilt images do not qualify rebuilding current ChumMem source.
Native launcher starts its VM before this sampler; Kiri starts its VM lazily during measured work.
Thus resource values describe this workflow scope, not equal VM-boot-inclusive accounting.
Sampler errors: 0; footprint errors: 0; dropped observations: 0.
Elapsed columns use the launcher clock, including fixture setup/cleanup but excluding interpreter startup.
Parent totals are retained for five cases; the first Native parent stopwatch was not recorded.

The full matrix and build comparison are deferred, not passed. Earlier partial attempts remain retained.
This three-pair cohort is descriptive; release still requires results review, independent approval and green CI.
The earlier 8.580-second creation-only observation remains separate from startup readiness.

Raw receipts: [checks/up](checks/up). Per-sample values: [up-samples.csv](up-samples.csv).
Per-case resources: [up-cases.csv](up-cases.csv). Reproduce with `python3 analyze-up.py`.
