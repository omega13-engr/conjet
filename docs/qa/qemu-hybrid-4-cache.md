# Hybrid on Gemma, December 24–25, 2026

The translation changes reversed the warm-build slowdown and the
45.50 MiB increase in memory at Docker readiness. The median score
on FrontierOR case 14 returned to 301 from 307. The new candidate
started and restarted faster on the same disk.

| Key result | Same-disk control | Candidate |
| --- | ---: | ---: |
| Warm Compose build, 48 paired cache hits | 1.456 s | **0.926 s** |
| Docker-ready RSS on solver boots | 2,525.63 MiB | **2,351.17 MiB** |
| Start to Docker, workload boots | 29.368 s | **23.197 s** |
| Restart to Docker, workload boots | 33.770 s | **27.065 s** |
| Median of three 30-case passes | 314.341 s | **310.009 s** |
| Valid solutions in those passes | 90/90 | **90/90** |
| Successful releases on workload boots | 159/162 | **170/170** |

The candidate beat the same-disk control on 26 of 30 median run
times, but the total was 0.42% above the prior run. Case 13
scored worse than the previous candidate, and case 22 scored worse
than this control in the full passes. See [objective scores](#objective-scores)
for the additional trials. The experiment measures one machine
and one disk. Hybrid remains opt-in.

## Test design

On 24–25 December 2026 (UTC), Gemma ran macOS 26.5.1 on a 32-core M3 Ultra
with Lima 2.3.1. One
full AMD64 Ubuntu 24.04 VM ran at a time, with the Nehalem model, two
vCPUs, 4 GiB of RAM and no swap. Docker Engine 29.5.2 used an isolated
socket. The host ran Docker CLI 29.10.2, Compose 5.8.1 and Buildx
0.39.1. We used a SwiftPM debug CLI and daemon alongside
a release build of the emulator. We held the daemon fixed within
each comparison and changed the staged emulator while powered off.
In the CSV files,
`current` or `a` identifies the control and `release` or `b`
identifies the candidate. Both binaries are local development builds.

The earlier qualification's temporary disk had been removed. We
initialized **one new 16 GiB sparse disk** on Gemma and kept it in
place through setup, pilots, both engines and the final readback.
The [boot ledger](qemu-hybrid-4-cache.csv) records the same disk inode,
root filesystem UUID and Docker daemon ID, and a different guest boot
ID each time. The first provisioning boot on the control took 162.036 s,
including a failed network-online wait. Docker came up. That boot and
the fifteen subsequent pilots are recorded separately from qualification.

Every case had one approved 600-second monotonic deadline, including
setup, workloads, any restart, shutdown and cleanup. The normal
15-second rule still applied to local regression checks. The host
recorded the emulator hash and required both vCPUs to join Hybrid,
page reporting, a QMP powerdown, a translation flush, unmount,
guest poweroff and a clean process exit. Individual boot IDs and
independent shutdown markers guard against counting the same boot
twice.

The HTTP server (`e71c94257996`), SIGTERM handler (`2aa2b2068baf`)
and stopped container (`f3e930699d26`)
kept their original IDs, restart policies and on-disk settings.
Checks covered a pinned Python image, a locally committed image, the
web image, a file in the stopped container, a binary in the active
writable layer and the named volume `qa-state`. The web server had
to serve the same bytes as the guest files and the host's expected
digest. The signal handler synced a checksum of the accumulated data
to the volume at shutdown. Each later boot read the entire history and
checked the preceding Docker journal.

A direct restart used `conjet restart --timeout 20 --wait docker`.
The disk stayed attached to the same profile when the emulator was
swapped while powered off. The runner kept all tags from earlier boots
and compared each name and image ID. A timed series reused a single
diagnostic tag only within that series.

## How the two comparisons differ

We used the [previous qualification](qemu-hybrid-4-signal.md) to define
the problems to revisit. We also rebuilt its emulator as the control
and ran it on the same disk as the new emulator. Both arms used the
same Conjet CLI and daemon within each comparison.

1. The first comparison changed only the emulator. The new one
   passed all 170 release probes in the main run. Two of 162 failed
   on the control. Of the 30 objective medians, two improved and 28
   tied versus the previous qualification. A small difference on
   case 22 versus the matched control led to a second workload.
2. Six new containers on one boot, each running case 22, exposed an
   additional issue. Across four boots per engine, **6 of 12** releases
   missed the threshold on the new emulator and **8 of 12** missed
   on the control. All 48 solutions validated. Both engines had a
   median score of 9971.
3. After changing how the daemon requests Linux compaction, we
   repeated the entire comparison and the six-container workload.
   All tables below use that final comparison unless labeled otherwise.
   The workload, validators, CPU allocation and memory gate stayed fixed.

The initial [solvers](qemu-hybrid-4-cache-initial-solvers.csv),
[case 22 repeats](qemu-hybrid-4-cache-initial-case22.csv),
[builds](qemu-hybrid-4-cache-initial-builds.csv),
[traces](qemu-hybrid-4-cache-initial-trace.csv),
[paired builds](qemu-hybrid-4-cache-initial-pairs.csv),
[web starts](qemu-hybrid-4-cache-initial-starts.csv) and
[signal checks](qemu-hybrid-4-cache-initial-signals.csv) are separate.
The boot and memory files include both runs and the diagnostic boots.

## Restarts and data integrity

All 202 VM boots reached Docker and all 202 guests powered
off. Of 49 direct restart requests, 48 completed. The one
[failed restart](#restart-failure-and-correction) was on an
intermediate build. All 12 direct restarts on the final candidate
completed. All 154 supervised cases finished within 600 s and
left no live child processes. The longest took 408.449 s.

The [final inventory](qemu-hybrid-4-cache-objects.csv) contains
three original container IDs, 210 distinct image IDs and the original
volume. The final readback checked 201 accumulated writes in
the volume and the writable layer, then stopped the Docker service
and socket. The server exited with status 143 and the signal handler
exited with status 0 in 1.31 s. Neither had an OOM flag.
The last shutdown recorded the same digest again because the final
boot only read data.

The [journal exports](qemu-hybrid-4-cache-journals.csv) cover every
shutdown, with no forced container stops. The first snapshot covered
boots 1–90. By boot 98 journal rotation had removed entries 1–3,
so a check that expected the complete history in a single export
failed. Subsequent exports overlap. Each shared boot ID had to
agree exactly, and every missing prefix had to have been captured
earlier. The audit independently checked each shutdown hash.

| Final candidate | Boots and clean shutdowns | New writes | RSS checks | HTTP checks during memory probes |
| --- | ---: | ---: | ---: | ---: |
| Main workloads | 37/37 | 37 | 170/170 | 414 |
| Case 22 repeats | 4/4 | 4 | 12/12 | 32 |
| Cases 13 and 14 repeats | 4/4 | 4 | 12/12 | 32 |
| Final readback | 1/1 | 0 | — | — |
| Total | **46/46** | **45** | **194/194** | **478** |

Across all stages, 14 supervised cases had a nonzero exit.
39 memory probes missed the threshold in the controls,
earlier builds or diagnostic configurations. One failed case can
cover two boots, multiple misses, or both a miss and an export
error. All failures remain in the [boot](qemu-hybrid-4-cache.csv)
and [memory](qemu-hybrid-4-cache-memory.csv) records.

The [Compose signal tests](qemu-hybrid-4-cache-signals.csv) used
one service with the default init choice, one with `init: true`
and one with `init: false`. Only the opt-out ran Python as PID 1.
Each service recorded its actual boot ID and signal 15 and exited
with status zero. Stopping the three services took 0.881 s with the
control and 0.537 s with the candidate. The original HTTP server
kept a null init choice on disk and ran behind `docker-init`
without a user-supplied `--init`. Applications still need to
handle their stop signal within the Docker grace period.

### All workload boots

We compared 37 workload boots per engine, including 25 starts and
12 direct restarts. These medians exclude provisioning, pilots,
diagnostics, supplemental solver runs and final readback. The
[prior qualification](qemu-hybrid-4-signal.csv) used the same mix
of workloads on an earlier disk.

| Median | Previous candidate | Same-disk control | New candidate |
| --- | ---: | ---: | ---: |
| Start to Docker | 24.481 s | 29.368 s | **23.197 s** |
| Restart to Docker | 30.271 s | 33.770 s | **27.065 s** |
| QEMU exit | 4.715 s | 4.968 s | 5.028 s |
| RSS at Docker readiness | 2,518.89 MiB | 2,531.13 MiB | **2,371.61 MiB** |
| Peak RSS | 3,303.72 MiB | 3,576.50 MiB | 3,395.75 MiB |

The new candidate started 21.01% faster and restarted 19.86% faster
than the same-disk control. Its slowest start took 29.011 s versus
37.657 s on the control. Its slowest restart took 29.556 s versus
40.061 s. Median host load at readiness was 10.92 on the candidate
and 11.04 on the control. The median peak fell by 180.75 MiB versus
the control and was 92.03 MiB above the earlier run. The peak and
readiness figures describe different points in the workload.

### Solver boots

The earlier 45.50 MiB increase was measured across solver boots.
We repeated the same test on 15 boots per engine, including nine
starts and six restarts with `--wait docker`. Each boot ran four
14-queens searches per worker count, checking 365,596 solutions
per worker. A restart includes stopping the previous guest.

| Median on solver boots | Control | Candidate | Change |
| --- | ---: | ---: | ---: |
| Start to Docker | 28.498 s | 22.793 s | −20.02% |
| Restart to Docker | 33.586 s | 27.572 s | −17.91% |
| Shutdown request to QEMU exit | 4.937 s | 5.093 s | +3.16% |
| RSS at Docker readiness | 2,525.63 MiB | 2,351.17 MiB | −6.91% |
| Peak RSS | 3,668.08 MiB | 3,475.33 MiB | −5.25% |
| RSS before shutdown | 2,879.70 MiB | 2,704.92 MiB | −6.07% |
| RSS drop after a release | 381.92 MiB | 381.77 MiB | −0.04% |
| One-worker 14-queens | 193.01 ms | 190.52 ms | −1.29% |
| Two-worker 14-queens | 195.75 ms | 192.65 ms | −1.58% |

The candidate used **174.45 MiB less RSS** at readiness than the
same-disk control. It also used 155.13 MiB less than the previous
candidate (2,506.30 MiB) and 109.63 MiB less than the older reference
(2,460.80 MiB). RSS covers the emulator, guest and cache together.
The smaller lookup tables explain part of that difference.

The slowest candidate start took 24.428 s and the fastest control
start took 25.065 s. QEMU exit was 0.156 s slower at the median.
Median one-minute host load at readiness was 10.30 on the candidate
and 10.35 on the control. The previous candidate reached Docker in
23.752 s and restarted in 29.924 s. Its 14-queens results of 169.70
and 179.33 ms were faster than either engine in this comparison.

## Compose and container timing

Each [build round](qemu-hybrid-4-cache-builds.csv) ran
`docker compose build --no-cache`, an immediate warm build, a
Hybrid restart, and a cached build after the restart. All used the
same web context, pinned Node base digest and a different output
tag per build. The base image was already present. These are elapsed
times through host CLI exit. A cache hit required BuildKit to report
both the frozen pnpm install and application build as cached. The
fixture's first two builds are separate.

Each engine also ran two seven-build sequences with new tags,
two [alternating traces](qemu-hybrid-4-cache-trace.csv) of 21 builds
and four [paired runs](qemu-hybrid-4-cache-pairs.csv) of 13 builds.
We kept the first build on each boot in the CSV and excluded it from
steady-state comparisons. Traces alternated between reusing and
creating a tag, reversing the order on the second boot. Paired runs
reused a diagnostic tag for all twelve hits after priming. They
recorded both QEMU and client process CPU consumption. QEMU time
includes other guest work and sums across threads.

| Median | Samples per engine | Control | Candidate | Change |
| --- | ---: | ---: | ---: | ---: |
| No cache | 3 | 65.137 s | 41.593 s | −36.15% |
| Immediate cache hit | 3 | 2.132 s | 1.508 s | −29.27% |
| First hit after restart | 3 | 2.496 s | 2.252 s | −9.78% |
| Repeated, new tag | 12 | 1.126 s | 0.771 s | −31.53% |
| Trace, new tag | 20 | 1.249 s | 0.872 s | −30.23% |
| Trace, same tag | 20 | 1.260 s | 0.872 s | −30.82% |
| Paired, stable tag | 48 | 1.456 s | 0.926 s | −36.39% |
| QEMU CPU per paired build | 48 | 1.765 s | 0.890 s | −49.58% |
| Client CPU per paired build | 48 | 0.251 s | 0.243 s | −3.17% |
| Detached start | 30 | 0.635 s | 0.401 s | −36.85% |
| Through first HTTP response | 30 | 1.469 s | 1.072 s | −27.03% |
| Container stop | 30 | 0.339 s | 0.274 s | −19.20% |

Across three rounds, the candidate's immediate hits were 1.508,
1.497 and 1.621 s. All were faster than the fastest matched control
hit of 1.666 s. The previous candidate's warm median was 1.909 s
and its control's was 1.702 s. The candidate also won all three
post-restart comparisons. In the no-cache builds, median
`pnpm install` fell from 11.9 to 10.0 s and `pnpm build` from
21.9 to 13.2 s.

The [web launch measurements](qemu-hybrid-4-cache-starts.csv)
use 30 launches per engine with the original web image. A further
six on each arm used rebuilt images. All 72 returned the expected
HTML without an OOM kill.

In the [previous run](qemu-hybrid-4-signal.md), only one of
four paired medians favored the candidate. Its combined median was
1.065 s. In this comparison, all four favored the candidate.
Elapsed times below are medians. The CPU columns show mean QEMU
CPU seconds per build.

| Pair | Order | Control median | Candidate median | Change | Control QEMU mean | Candidate QEMU mean |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Control first | 1.195 s | 0.922 s | −22.86% | 1.448 s | 0.845 s |
| 2 | Candidate first | 1.624 s | 1.064 s | −34.51% | 2.033 s | 1.139 s |
| 3 | Candidate first | 1.489 s | 0.917 s | −38.41% | 1.876 s | 0.882 s |
| 4 | Control first | 1.520 s | 0.832 s | −45.26% | 1.639 s | 0.795 s |
| All | Combined | 1.456 s | 0.926 s | −36.39% | 1.749 s | 0.915 s |

The client used almost the same CPU time on both arms. QEMU used
47.68% less CPU on average with the candidate. Individual hit times
still overlapped, ranging from 0.891 to 2.387 s on the control
and 0.784 to 1.332 s on the candidate. The 12 hits within each
boot share state.

BuildKit's rounded export median remained 0.1 s. In the alternating
traces the mean export time for new tags fell from 0.135 to 0.075 s.
The prior candidate took 0.215 s. The CSV separates BuildKit's
timings from when the host received each progress line because
Compose can buffer those messages.

## FrontierOR

Both engines used the same offline AMD64 Python container. Each
[30-case pass](qemu-hybrid-4-cache-solvers.csv) used the practice 018
input and source hashes from the previous qualification and ran the
original validators. The isolated manifest assigned 60 seconds to
every solver as before. No solver code, random seed, guest clock,
worker setting or internal deadline was adjusted for this comparison.

We alternated the six passes in candidate, control, control, candidate,
candidate, control order. Each pass used five boots, in groups
27–30, 16–21, 10–15, 22–26 and 1–9, with three memory checks on each
boot. Times are sums of solver wall times. The headline statistic is
the median of the three totals. Each per-input score uses the median
of three runs in its original objective direction.

| Full pass | Control | Candidate | Change |
| --- | ---: | ---: | ---: |
| Pass 1 | 310.542 s | 310.009 s | −0.17% |
| Pass 2 | 314.341 s | 313.057 s | −0.41% |
| Pass 3 | 330.423 s | 305.985 s | −7.40% |
| Median | 314.341 s | 310.009 s | −1.38% |

All **180 solutions validated**. The candidate saved 4.332 s at
the median versus control. The two distributions overlap. In the
[first comparison](qemu-hybrid-4-cache-initial-solvers.csv), median
totals were 319.288 s and 306.800 s respectively. Against the
[previous qualification](qemu-hybrid-4-signal.md), the new median
of 310.009 s was 1.302 s (0.42%) slower. It remains below the earlier
persistent-disk measurements of 323.273 s and 330.862 s.

The candidate had a lower median time on 26 inputs. Case 21 took
6.287 s versus 11.399 s on the control. Cases 6, 22, 24 and 27
took longer. Case 27 ranged from 13.922 s to 28.826 s on the
candidate alone.

### Objective scores

Lower is better on these five cases. Each candidate value below
comes from a full pass.

| Case | Previous Hybrid median | Control median | Candidate median | Candidate passes |
| --- | ---: | ---: | ---: | --- |
| 12, large_instance_1 | 14520 | 14520 | 13275 | 13275 / 13275 / 13275 |
| 13, meshed | 852 | 862 | 858 | 874 / 858 / 855 |
| 14, large | 307 | 307 | 301 | 307 / 301 / 301 |
| 19, tight-base-holdout | 1453 | 1453 | 1453 | 1453 / 1453 / 1453 |
| 22, medium | 9971 | 9941 | 9971 | 9941 / 9971 / 9971 |

Case 14 recovered its earlier 301 median. The comparison depends on
the reference run.

- Versus [the previous candidate](qemu-hybrid-4-signal-solvers.csv),
  12 and 14 improved, 27 tied, and 13 worsened by 6 (0.70%).
- Versus this control, 12, 13 and 14 improved, 26 tied, and 22
  worsened by 30 (0.30%).
- Versus the [older TCG reference](qemu-hybrid-4-persistent-solvers.csv),
  17 improved and 13 tied. TCG was not rerun.

Cases 13 and 14 run the same solver. On case 14 the solver allocates
19% of the input budget to greedy work and generates paths until
29% of the budget has elapsed. It then gives one search worker
94% of the time remaining before an internal cutoff at 58% of the
budget. Timing affects which paths are available to that worker.
More work per second does not guarantee a better score.

### Case 22 repeatability

The `stocksim2026` medium solver includes a two-worker search with
a four-second internal limit. Its 60-second input budget did not
change. We kept the original three passes intact and ran a
[separate repeatability test](qemu-hybrid-4-cache-case22.csv).
Each of four pairs used two boots and six fresh solver containers
per boot. The control went first in pairs one and four. The
candidate went first in pairs two and three.

All 48 solutions validated. **Both medians were 9971.** The
candidate reached the better score of 9941 in 6/24 trials versus 5/24
on the control. Median times were 7.395 and 7.641 s respectively.
The small gap in the full passes did not repeat across this larger
sample. It remains in the full-pass results above.

All **24/24 memory checks passed**, including 12/12 on the new
emulator with a minimum drop of 369.81 MiB. The minimum on the
control was 366.50 MiB. The previous daemon missed 14/24 checks
under this workload.

### Cases 13 and 14 in fresh containers

To check the score recovery, we ran [four more pairs](qemu-hybrid-4-cache-case13-14.csv)
in the same order as the case 22 checks. Each boot ran three
fresh containers. Each container solved 13 followed by 14.
The original input hashes, 60-second budgets and validators stayed
in effect. The table keeps these repeats separate from the three
full passes.

| Case | Engine | Valid | Median | Range | Prior score or better | Median time |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 13 | Control | 12/12 | 865.5 | 847–879 | 3/12 at 852 or better | 46.300 s |
| 13 | Candidate | 12/12 | 857.5 | 848–876 | 2/12 at 852 or better | 46.150 s |
| 14 | Control | 12/12 | 301 | 301–311 | 11/12 at 301 or better | 35.731 s |
| 14 | Candidate | 12/12 | 301 | 301–311 | 11/12 at 301 or better | 35.439 s |

All **48 solutions** passed their validators and all **24 releases**
passed the memory gate. The lowest drop on the candidate was
367.63 MiB. Both engines reached 301 on case 14 eleven times and
311 once. The full-run recovery from 307 to 301 held in these
repeats. The repeats show no advantage over the control on case 14.

For case 13 the candidate beat the control median by 8 points,
but remained 5.5 above the previous run's 852. Even the same emulator
varied across runs. The first comparison gave the candidate a median
of 852. The scores do not establish a reliable gain on every input.

## Dynamic memory under load

The [memory probes](qemu-hybrid-4-cache-memory.csv) retained a checked
48 MiB allocation and touched each 4 KiB page in a separate 384 MiB
mapping. They checked zero fill, freed the mapping and checked the
retained data again. Host QEMU RSS had to fall by **at least 345.6 MiB**
at the sample 4.5 seconds after release. During the test, the HTTP
service had to keep serving the correct contents. Linux page reporting
used order 5 (128 KiB) and a per-CPU list fraction of 256. There was no
cache drop, balloon inflation or extension to the sampling delay.

| Pressure test | Control | Candidate |
| --- | ---: | ---: |
| Cases 10–15, then 30 releases | 29/30 in 187.51 s | 30/30 in 160.69 s |
| Continuous memory load | 25/25 in 151.22 s | 29/29 in 154.04 s |
| Memory load with CPU search | 24/24 in 153.00 s | 28/28 in 151.07 s |

These additional six solvers validated on both engines. The
candidate scored 848 on case 13 and 301 on case 14. The control
scored 852 and 301. Neither set contributes to the full-pass medians.
The candidate's smallest drop over 30 releases was 366.63 MiB.
During simultaneous CPU and memory load, it completed 292 searches
at each worker count in 152.33 s. The control completed 288 at each
in 155.36 s. Throughput was 3.40% higher on this trial. Every web
check during the three tests succeeded (180 on the candidate, 164
on the control).

**Control failures are included.** On boot 142, host RSS fell
331.484 and 336.265 MiB on two releases even though Linux free
memory rose by 382.91 and 387.47 MiB. Free blocks below the
reporting threshold grew from about 22 to 73 MiB.

The first extended control attempt (boot 146) passed 30/30 releases
and 62 HTTP checks. The test runner's 10-second journal query then
timed out. We kept the failed case in the ledger, allowed up to
45 seconds for the growing journal and image inventory reads and
repeated that workload. The 600-second outer deadline, solver
budgets and 4.5-second RSS measurement stayed fixed. The next
journal export reconciled the entire history through boot 146.
On the repeat, the 29th drop was 345.515 MiB, below the 345.6 MiB
gate. The table counts it as a failure.

Host RSS includes other concurrent activity. The first drop can
exceed the size of the allocation when Linux returns additional
pages during the same interval.

### Why a second qualification was needed

On boot 99, Linux gained about 384 MiB of free memory on each release.
Host RSS fell by only 341.50 and 338.47 MiB on the last two. Free
memory in 128 and 256 KiB blocks reached about 100 MiB. The
[Linux 6.8 reporting worker](https://github.com/torvalds/linux/blob/v6.8/mm/page_reporting.c#L143-L220)
limits the number of reports per free list, and
[delays the next batch](https://github.com/torvalds/linux/blob/v6.8/mm/page_reporting.c#L45-L78)
by two seconds. Many small blocks can take longer to return than
the same amount of memory in large blocks. The counters are consistent
with that explanation. We did not track individual guest pages.

The original cooldown allowed only three checks during six exits.
Checking every exit alone still missed two of six probes on boots
99 and 100. The [diagnostic runs](qemu-hybrid-4-cache-diagnostics.csv)
and [experimental settings](qemu-hybrid-4-cache-variants.csv)
include all failures. Extra compaction and lower reporting orders
did not consistently help. Forcing large anonymous pages and disabling
the huge zero page passed a short trial, but risks allocating physical
memory on sparse reads. The candidate leaves those settings alone.

The [daemon](../../Sources/ConjetVZ/HybridExitReclaim.swift) now
checks one Linux node for at least 512 MiB free and 128 MiB in
blocks below 2 MiB. Only a successful compaction and another container
exit at least 512 MiB above startup RSS allow a check after 10 seconds
instead of 30. This path waits 500 ms off the event thread to let
Docker release container data. It starts no recurring task. A pending
check is cancelled before shutdown.

The first delayed version passed 6/6 probes on two boots. The version
with cancellation passed 12/12 on four further boots, with a minimum
drop of 372.91 MiB. Only Linux can report isolated free ranges to the
emulator. No application has to opt in to reclamation.

### Restart failure and correction

An intermediate change to the cooldown introduced a restart bug.
Boot 110 records the **failed** control restart. The guest unmounted and
powered off, but the daemon exited before starting its replacement.
The matching crash report showed a libdispatch trap inside
`HybridExitReclaim.finish()`. A second container exit had already
observed the work item finish. The cooldown then rejected new work,
leaving that completed item available for another wait at shutdown.

The daemon now clears the pending item whenever a wait succeeds.
A timeout leaves it available for a later check. This follows the
single successful wait rule in the macOS SDK's `dispatch/block.h`.
The [regression test](../../Tests/ConjetVZTests/HybridExitReclaimTests.swift)
covers multiple exits within a cooldown followed by shutdown.
We verified the VM was off and the isolated socket refused connections,
moved the stale socket aside and started the complete comparison again
on the same disk. Boot 111 verified all 110 earlier writes and shutdown
markers. The original failure remains in the ledger.

## What changed

The [translation patch](../../build-support/hybrid-qemu/0011-conjet-translation.patch)
keeps all 256 guest address spaces. A lookup table now holds 32,768
entries per address space. Together they reserve 128 MiB, down from
256 MiB. The block map still resolves misses. The C code and the
assembly stub use the same mask. The existing 75% refill threshold,
invalidation, return-stack guards and synchronization stay in place.

Two instructions accounted for millions of transfers to QEMU on the
build workload.

- Hybrid emits an integer-only population count when the CPU model
  advertises `POPCNT`. The generated code avoids SIMD state, so it
  also works with `CR0.TS` set. Unsupported CPUs and locked forms
  hand off before accessing the operand.
- For the unprefixed, RIP-relative kernel form of `VERW`, the monitor
  checks the selector, descriptor type and privilege, then updates
  only ZF. QEMU handles other forms, LDT selectors, difficult memory
  accesses and guests advertising `MD_CLEAR`.

The [builder](../../build-support/hybrid-qemu/build.sh) verifies the
patched monitor, stub and translator source checksum. It defaults to
the active Xcode archiver and ranlib. Explicit overrides still work.
The development package remains `Conjet-Hybrid-4`. VM launch options,
TSC, the 10 µs lock wait, Docker init and reporting order stayed
fixed. The [exit checks](#why-a-second-qualification-was-needed)
changed between comparisons.

### Profiling before qualification

These [instrumented pilots](qemu-hybrid-4-cache-profiles.csv) cover
the entire boot, a priming build, twelve steady builds, CPU and memory
probes and shutdown. The fallback and VM exit counts sum both vCPUs.
The block and refill counters are global. The times below are medians
of the twelve steady builds.

| Pilot boot | Change | POPCNT handoffs | VERR/VERW handoffs | VM exits | Warm build |
| ---: | --- | ---: | ---: | ---: | ---: |
| 8 | Prior Hybrid | 1,459,316 | 2,113,547 | 9,837,064 | 1.427 s |
| 9 | Smaller tables and scalar POPCNT | 0 | 2,117,645 | 8,386,293 | 1.189 s |
| 13 | Also handle kernel VERW | 0 | 0 | 6,012,604 | 0.840 s |

Smaller tables alone reduced RSS. They did not consistently speed up
builds. The smaller table refilled three times on boot 13 and there
were no global code cache resets. The pilot that skipped redundant
table clears did not show a consistent gain, so the patch retains
the original clearing behavior. These [pilot builds](qemu-hybrid-4-cache-pilot-pairs.csv)
and [solver samples](qemu-hybrid-4-cache-pilot-solvers.csv) are separate
from the uninstrumented comparison.

## Reproduction and local checks

Use the [development build instructions](../x86_64.md#experimental-hybrid-hypervisor).
The control corresponds to the same pinned revisions and lock patch,
before `0011-conjet-translation.patch`. Both binaries were ad-hoc signed.
All tests used isolated profiles.

To rerun the [native regression checks](../../benchmarks/qemu-hybrid/check_translation.py),
start with a clean checkout of the engine revision recorded in the staged
`SOURCES` file. From the Conjet root, set `engine_repo` to that checkout
and `stage` to the staged emulator directory.

```sh
patches="$stage/share/conjet-hybrid"
git -C "$engine_repo" apply "$patches/stack.patch" \
  "$patches/0010-conjet-shadow-roots.patch" "$patches/lock.patch" \
  "$patches/0011-conjet-translation.patch"
engine="$engine_repo/Source/HybridHypervisor"
(cd "$engine" && ./build.sh release --library-only)
python3 benchmarks/qemu-hybrid/check_translation.py "$engine"
python3 benchmarks/qemu-hybrid/check_shadow_roots.py "$engine/Monitor/monitor.c"
```

The native suite executed 1,179,648 generated `POPCNT` cases and
checked destination widths, aliasing, unaligned reads and arithmetic
flags. It also checked the disabled paths, all 16-bit selectors and
eight-bit descriptor access values in a simulated GDT, and table
isolation, collisions at the last slot, refill, replacement, view reuse and
both flush modes. The monitor test simulates RAM and page walks.
Gemma exercised the real guest paths.

The pinned engine's standalone lookup-tail test omitted the production
`code_published` helper. Its original fixture did not compile. An
isolated copy with that function, per-vCPU context storage and an
additional generation check passed. The flag analysis, invalidation,
shadow-root and translator mutex checks passed. The CLI and daemon
built in SwiftPM debug and release configurations. All 358 selected
Swift tests passed under 15-second guards. Two earlier large groups reached the
cleanup reserve and were split into independent tests. ShellCheck, Ruff
and formatting checks passed. No graphical surface changed.

## Native ARM64 follow-up

After the final AMD64 shutdown we ran [a separate ARM64 qualification](qemu-hybrid-4-cache-arm64.md)
using Native Docker and a different isolated profile. The native
runtime retained its existing PID 1 behavior. Its results are
separate from the Hybrid totals.
