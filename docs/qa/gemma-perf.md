# Gemma performance check, 25 December 2026

This shortened release check compares Hybrid AMD64 and native ARM64 on Gemma
with the [previous short check](gemma-dual.md) and same-disk controls.
It covers six workload boots per engine. The additional Hybrid cache tests
and ARM64 timing pairs are reported separately. It does not qualify
202 boots or all 30 FrontierOR inputs.

**Release decision.** The release owner accepted the measured differences
for 3.2.13 on 25 December 2026. All final workload boots, memory
releases and solver validations passed. Hybrid cold and first-warm build
medians improved. The post-restart cache hit, native start times and Hybrid
solver objectives did not consistently match their references.

## Six workload boots per engine

| Check | Hybrid AMD64 | Native ARM64 |
| --- | ---: | ---: |
| Clean boots and shutdowns | 6/6 | 6/6 |
| Direct restarts among those boots | 3 | 4 |
| Memory releases meeting the threshold | 39/39 | 39/39 |
| Smallest RSS drop | 352.78 MiB | 348.52 MiB |
| HTTP data checks | 88/88 | 88/88 |
| Valid solutions including repeats | 12/12 | 6/6 |
| Verified Compose stop modes | 3/3 | 3/3 |
| Forced container stops observed | 0 | 0 |

| Median on the workload boots | Previous Hybrid | Hybrid | Previous ARM64 | ARM64 |
| --- | ---: | ---: | ---: | ---: |
| Start to Docker (s) | 23.003 | 21.414 | 1.805 | 2.249 |
| Restart to Docker (s) | 26.584 | 26.350 | 3.617 | 3.511 |
| Ready RSS (MiB) | 2,347.41 | 2,309.08 | 425.29 | 423.13 |
| One-worker fixed CPU test (ms) | 191.12 | 172.69 | 127.45 | 126.05 |
| Two-worker fixed CPU test (ms) | 194.21 | 179.09 | 132.40 | 129.45 |

The extra three Hybrid build boots added six successful releases and
18 HTTP checks. The full nine-boot candidate sequence returned at least
352.78 MiB on all 45 releases. The sustained tests covered 30 releases on
Hybrid and 31 on ARM64. Both lasted over 150 seconds.

## What ran

Gemma is an M3 Ultra. Both isolated profiles used two vCPUs, a 4 GiB ceiling
and a 16 GiB sparse disk. We used a new test disk for each architecture and
reused it throughout that engine's checks. Hybrid ran the full x86_64
Ubuntu guest. Native ran linux/arm64 with the HVF backend. Each supervised
case had a 600 s wall limit including shutdown. No installed profile or
Docker endpoint was switched.

The [case log](gemma-perf-cases.csv) includes controls, development failures
and final runs. The [boot ledger](gemma-perf-boots.csv) includes disk inodes,
boot IDs, RSS, CPU times and shutdown evidence.
The [ARM64 timing pairs](gemma-perf-boot-comparison.csv) have their own
ledger. Readiness timing ends at the Docker API. The control is the local
build at the start of this change, including the existing Node fix.
The Hybrid `postpaths` control used the original translator with the
updated readiness probes. `reference` used the original CLI and engine.

The test CLI and daemon were Swift debug builds. Both VM engines used
release builds. The native comparisons held the signed host and guest
binaries fixed. We also compiled the release CLI and daemon separately.
The tested Hybrid executable had SHA-256
`fe288d767e735ff7b95315b491846e5898d9b802d886eac19191cf14a9806b12`.
An independent clean build and the tested engine shared the pinned
[translation source digest](../../build-support/hybrid-qemu/build.sh)
and passed signature verification. Their executable hashes differed.
These measurements do not cover a packaged DMG.

## Performance

A [translation patch](../../build-support/hybrid-qemu/0012-conjet-decode.patch)
reduces the work to encode constants on ARM64 and inlines the common
15-byte x86 instruction fetch. Partial reads still stop at an unmapped
guest page. The [translator tests](../../benchmarks/qemu-hybrid/translation/translate.c)
cover logical immediate encodings, constant loads and fetch boundaries.
The [startup probes](../../Sources/ConjetCore/DaemonProcessSupervisor.swift)
check the local daemon and native Docker socket sooner and back off against
a monotonic deadline. They retain the daemon ping, liveness and Docker
API checks. The longer guest socket path keeps its existing backoff.

The [build log](gemma-perf-builds.csv) distinguishes Compose builds with
`--no-cache`, the first warm build, a cache hit following a restart, and
same-tag hits after a single warmup. Both pnpm installation and compilation
had to run on cold builds and hit cache on warm ones. Docker could reuse
the base image and package downloads. Host activity and small sample counts
limit attribution to the code changes.

### Hybrid Compose

| Seconds | Previous short check | Same-disk control | Final run 1 | Final run 2 | Final median |
| --- | ---: | ---: | ---: | ---: | ---: |
| Cold | 43.807 | 35.939 | 35.140 | 35.519 | 35.330 |
| First warm | 1.629 | 1.487 | 1.360 | 1.531 | 1.446 |
| Cache hit after restart | 2.185 | 2.216 | 2.120 | 2.407 | 2.264 |

The two-run cold and first-warm medians were 1.7% and 2.8% faster than
the same-disk control. The post-restart median was 2.1% slower than that
control and 3.6% slower than the previous short check. The second warm
build was also slower than the same-disk control. Twelve additional same-tag
hits after warmup had a median of 0.736 s, previously 0.760 s. The large
difference between the earlier cold build and this run's control shows why
a comparison across days or host conditions can overstate a code change.

### Native ARM64

The two workload starts took 2.6725 and 1.8255 s. The first followed
replacement of both Swift executables. Four workload restarts ranged
from 3.445 to 3.816 s. Native cold, first warm and post-restart builds
took 15.441, 1.795 and 2.674 s, respectively, against 15.752, 1.672
and 1.984 s in the previous short check. We have one sequence on each
build for this comparison.

The first timing driver run required a decimal BuildKit worker suffix.
The [worker naming rule](../../jetstream/src/native/docker/build_api.rs)
uses hexadecimal characters. We kept that incomplete run in the case
log, pinned the observed worker's exact name and reran the timing pairs.
The VM and adapter exited cleanly on that attempt.

All timed pairs verified that only that worker ran, the three stopped
containers kept their identities, the image references and volume matched,
and both shutdown histories remained intact. Each version had four
start/restart pairs in the original comparison. In the warmed comparison
we kept the current control for two pairs, ran four on the candidate and
two more on the control. The first pair after each binary replacement
is recorded separately as `switch`. The previous series ended on the control.

| Native medians (s) | Control start | Candidate start | Control restart | Candidate restart |
| --- | ---: | ---: | ---: | ---: |
| Original four pairs per version | 2.338 | 2.130 | 3.330 | 3.383 |
| Four warm pairs per version | 1.902 | 1.869 | 3.394 | 3.291 |

The two switch pairs started in 2.530 and 2.585 s. Both exceeded every
warmed start. Starts improved in both comparisons against the same-disk
control. Restarts were 52 ms slower in the original comparison and
103 ms faster when warm. The small sample and overlap in timings limit
what we can conclude about the size and direction of the change.

## Solver validity and quality

We reran FrontierOR inputs 10–15 and three additional pairs of 13 and 14
on Hybrid. The [solver log](gemma-perf-solvers.csv) includes the original
input and solver digests, direction, objective, validation status and elapsed
time. All cases kept the original 60-second solver budgets. Lower is better
for the two Barnhart cases.

| Hybrid comparison | Case 13 | Case 14 |
| --- | ---: | ---: |
| Previous short check, main | 852 | 301 |
| Final short check, main | 855 | 307 |
| Previous short check, three repeats, median | 852 | 311 |
| Same-disk original translator, three repeats, median | 867 | 301 |
| Final repeats, all three | 861, 873, 852 | 301, 307, 307 |
| Final repeats, median | 861 | 307 |

Hybrid's other four objectives matched the previous short check. The six
solver times summed to 113.146 s versus 113.465 s previously. The solver
uses elapsed-time cutoffs for path generation and search, including
two parallel search workers on case 13. A fixed time limit allows different
amounts of search work across runs. The samples do not establish consistent
score parity. No solution was selected from multiple attempts for the main
comparison.

On native ARM64, case 13 improved from 856 to 852. All five other objectives
matched. Time on the six solvers fell from 86.853 s to 86.148 s. These
totals sum the solver timings and exclude container startup.

## Dynamic memory

Each [memory sample](gemma-perf-memory.csv) touched 384 MiB, released it
and required host RSS to fall by at least 345.6 MiB after 4.5 to under
5 seconds. A separate 48 MiB allocation had to retain its contents and the
original HTTP service had to answer correctly. The sustained sequence followed
six solvers and lasted at least 150 seconds. We kept the same thresholds
for every attempt.

| Hybrid attempt | Reporting block | Per-CPU list target across guest | Passing samples | Minimum RSS drop |
| --- | ---: | ---: | ---: | ---: |
| Translator pilot, `hload` | 128 KiB | 16 MiB | 2/30 | 319.14 MiB |
| Original translator, `postpaths`, three samples after repeat solves | 128 KiB | 16 MiB | 2/3 | 336.48 MiB |
| `liveheavy` | 32 KiB | 8 MiB | 23/30 | 338.13 MiB |
| `held` | 16 KiB | 8 MiB | 25/30 | 341.74 MiB |
| First deferred check, `sustain` | 16 KiB | 8 MiB | 25/30 | 334.94 MiB |
| Deferred check with residual RSS guard, `hstress` | 16 KiB | 8 MiB | 9/30 | 331.53 MiB |
| Final, `hcore` | 16 KiB | 8 MiB | 30/30 | 357.52 MiB |

In `held`, Linux freed 385 MiB at sample 26. The net increase in free
blocks smaller than 128 KiB was about 49 MiB. Host RSS dropped 344.42 MiB.
[Linux limits reports per free list](https://github.com/torvalds/linux/blob/v6.8/mm/page_reporting.c#L143-L220),
and the counters cannot identify which individual pages reached macOS.
The guest also released anonymous memory around two minutes after solver
exit. The [new check](../../Sources/ConjetVZ/HybridExitReclaim.swift)
allows one follow-up after a large exit that required compaction. It
checks the process identity, RSS and fragmentation again. In `sustain`,
RSS had fallen to about 100 MiB over the ready value by the recheck.
The original 128 MiB trigger remained appropriate for initiating the work.
The follow-up now stops below 64 MiB of residual RSS. It can be
superseded by another exit or cancelled at shutdown. We left cache eviction,
huge-page policy and native memory management unchanged.

On `hstress`, early misses began at sample 3. Sample 23 returned 331.53 MiB.
The second compaction was followed by a drop of 428.72 MiB on sample 24 and
at least 380 MiB on each remaining sample. The final build gives pending
frees half a second between the first compaction and the existing conditional
second pass. Both still share the two-second command timeout.
On `hcore`, the net increase in free blocks under 128 KiB
was 29 MiB at sample 23 and 13 MiB at sample 24. We saw one compaction
event by the third release, two by the end and no compaction errors.
All 62 HTTP reads succeeded. This is a single sustained run.

## Persistence and shutdown

Hybrid kept one disk through 22 physical boots. Boots 14–22 used the final
build. Those nine boots included five direct restarts, the six main boots
and three additional build checks. All nine stopped cleanly. The last
boot read back the volume digest, 22 shutdown markers and all Docker
journals. Each journal had one completed shutdown and zero container
timeouts. The checks retained container identities, image IDs and a named
volume, including writes from earlier unsuccessful memory tests. The
final service stop took 0.618 s. See the [service timings](gemma-perf-web.csv)
and [signal checks](gemma-perf-signals.csv).

On native ARM64, both stock Node processes ran as PID 1 and exited 143 in
0.150 s and 0.149 s. The custom SIGTERM listener wrote its marker as PID 1
and returned 42 in 0.300 s. Native workloads retained their default PID 1
behavior. Hybrid's default used docker-init. Explicit Compose init choices
and SIGTERM handling were checked on both engines.

## Local checks

The release CLI and daemon compiled. The seven focused Swift test groups
passed 215 tests, including cancellation, replacement, custom guest settings
and the fragmentation threshold. A preliminary group timed out waiting for
the SwiftPM build lock. The sequential verification completed under the
15-second local limit per group. The translation and shadow-root checks
passed, including 1,179,648 POPCNT comparisons. ShellCheck, C formatting,
Swift formatting on changed lines and whitespace checks passed. The changes
affect process timing and guest memory accounting. There is no changed
graphical surface to capture.
