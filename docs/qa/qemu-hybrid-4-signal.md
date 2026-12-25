# Hybrid on Gemma with automatic container init

**The updated Hybrid build passed all 38 boots and shutdowns on Gemma.**
The original HTTP container kept its ID and needed no `--init` flag.
Docker logged no forced exits on any of the 75 shutdowns with automatic
init. The candidate passed 90/90 FrontierOR validations across
three full passes and 162/162 memory checks. The median solver total
was **308.707 s**, down from 330.862 s in the last qualification and
324.266 s in this run's matched control.

These results apply to this host, disk and test set. Warm build timings
were mixed, the guest used more memory at Docker readiness, and one
solver's objective worsened. Hybrid remains opt-in.

## What changed

The stock Docker service restored a Python HTTP server as PID 1.
[Linux's PID 1 signal rules](https://docs.docker.com/reference/cli/docker/container/run/)
left this process running after SIGTERM. Docker waited 10 seconds, then
killed the process. The VM still unmounted the disk and powered off.
A clean VM exit alone missed the container failure.

[Conjet's boot provisioner](../../Sources/ConjetVZ/ManagedQEMUDocker.swift)
uses [Lima's early boot commands](https://github.com/lima-vm/lima/blob/v2.3.1/pkg/cidata/cidata.TEMPLATE.d/user-data#L189-L242)
to set [Docker's init default](https://docs.docker.com/reference/cli/dockerd/)
before Ubuntu starts Docker. The stock service gets a transient drop-in
under `/run`. Docker supplies the init process to
[containers with no saved choice](https://github.com/moby/moby/blob/docker-v29.5.2/daemon/oci_linux.go).
The original server's Docker ID, restart policy and null `HostConfig.Init`
stay intact. Docker's grace period is unchanged. See
[the exceptions and opt-out](../x86_64.md#container-shutdown-on-hybrid).

The [build script](../../build-support/hybrid-qemu/build.sh) backports
[the upstream translator mutex change](https://github.com/nfzerox/VirtualIntelMacOnAppleSilicon/commit/5ac274ab07a72feb8c3eca282a736132c60bc2d1)
and verifies the resulting file. On contention a vCPU
tries to obtain the shared lock for at most 10 microseconds before
blocking. Rebuild the development emulator for this change. Its QMP
identifier stays `Conjet-Hybrid-4`.

## Test design

On 24–25 December 2026, Gemma ran one VM at a time on an M3 Ultra
with macOS 26.5.1 and Lima 2.3.1. Every run used two vCPUs and 4096 MiB,
the Nehalem CPU model, Ubuntu 24.04, Linux 6.8.0-117 and Docker 29.5.2.
Every boot required the Hybrid handoff, second vCPU join, virtio page
return and a real Docker response. Every shutdown required a QMP power
request, translation flush, filesystem unmount, Linux power-off and QEMU exit. Each supervised
case had a 600-second limit including setup and teardown. Two-boot cases
used `conjet restart --timeout 20 --wait docker` between workloads.

The disposable disk from the [previous qualification](qemu-hybrid-4-persistent.md)
had been retired. This experiment initialized **one new 16 GiB sparse
disk** before the baseline. All subsequent runs, including engine swaps,
reused it in place. The [boot ledger](qemu-hybrid-4-signal.csv) includes
every attempt and the case exit code. It records the same inode, root
filesystem UUID and Docker engine ID and a new Linux boot ID each time.
The first boot included a network wait and initialization. It took
156.028 s. Start medians cover later boots of the same disk.

The fixture included an active HTTP server (`f98fa54da49d`), a signal
handler (`8c2619cb2e74`) that synced a checksum on SIGTERM, a stopped
container (`059634d4b344`), a pulled image pinned by digest, a local
commit, the web image and the `qa-state` volume. No service
was replaced to obtain a new init setting. Each boot compared identities,
states, restart policies, a sentinel in the stopped container and a
binary in the active writable layer. The service had to return the same
bytes over HTTP as the writable layer and the volume. The expected digest
came from a separate host manifest. Each later boot read the actual
shutdown markers and the preceding Docker journal.

The second baseline boot reported the same volume creation time in a
different time zone. A literal string comparison stopped the case before
a new checkpoint. The harness now compares the instants and still checks
all other fields. The next boot had to read both physical shutdown records
for the unchanged first checkpoint. The failed baseline check remains
in the ledger.

## Container and disk results

All 82 Linux boots reached Docker and all 82 VMs shut down cleanly. There
were 26 direct restarts and 55 stop/start transitions. No disk repair,
container replacement or volume restore was needed. The automatic-init
pilot used two boots, then the final daemon ran 35 boots with the original
translator (B) and 38 with the updated one (C). C passed all 38 boots and
shutdowns, including 12 direct restarts. The final boot was a readback.

| Stage | Docker shutdowns | Forced stops of the original server | New data checkpoints |
| --- | ---: | ---: | ---: |
| Before the change | 7 | 7 | 6 |
| Automatic init pilot | 2 | 0 | 2 |
| B, final daemon and original translator | 35 | 0 | 35 |
| C, final daemon and updated translator | 38 | 0 | 37 |

Docker retained the original server's null init choice on disk. The
guest showed `python` as PID 1 initially and `docker-init` after the
change. The journal showed the original ten-second timeout on all seven
baseline shutdowns and none on the 75 subsequent shutdowns. There were
**80 distinct data checkpoints and 82 verified shutdown records**. The
second boot and final audit closed without appending new data.

For the last check the runner stopped the isolated guest's Docker service
and socket explicitly. This let it inspect both exit states on disk, the
last volume record and all 82 Docker shutdown journals before powering
off the VM. The server exited with status 143 (SIGTERM), the handler
with 0 and neither reported an OOM kill. The service stop took **0.767 s**.
All other Docker stops occurred as part of the VM's regular shutdown.
At readback the three fixture images and 98 additional tags still matched
their expected IDs. The longest of the 56 supervised cases took 394.05 s.

Separate Compose probes on each engine tested an omitted init setting,
`init: true` and `init: false`. Docker honored all three. Only the opt-out
ran the Python handler as PID 1. Each service wrote its boot ID and signal
15 and exited with status 0. Stopping the three took 0.982 s with B
and 0.925 s with C. These checks cover signal delivery. An application
that ignores SIGTERM or cannot finish in its grace period can still
lose unsaved work.

## Solver performance

Each pass used all 30 practice 018 inputs, original validators, recorded
source hashes and 60-second per-solver budgets. Docker ran the same
offline AMD64 Python image without swap.
[Per-case results](qemu-hybrid-4-signal-solvers.csv)
include wall times and objectives with minimization or maximization
direction. A lower total does not imply every solution improved.
Some solvers deliberately use part of their budget. The overall statistic
is the median of three complete totals. Each CSV row also reports the
median for that input.

The first baseline used the original daemon and engine. The two
comparison arms then used the same updated CLI and daemon. **B** is the
original emulator with automatic init. **C** also includes the translator
wait change. The order was C1, B1, B2, C2, C3, B3. Every pass ran cases
27–30, 16–21, 10–15, 22–26 and 1–9 in that order on five boots.
Each group had three memory checks before shutdown.
Cache state, host contention and scheduling can vary across runs.

| Full series | Pass 1 | Pass 2 | Pass 3 | Median |
| --- | ---: | ---: | ---: | ---: |
| B, original translator | 324.237 s | 325.804 s | 324.266 s | 324.266 s |
| C, updated translator | 313.222 s | 308.707 s | 307.182 s | **308.707 s** |

All 180 solutions in the two arms and 30 initial baseline solutions
validated. Each candidate pass was faster than every control pass.
The median total fell 4.80% versus B. On individual input medians, C
was faster on 21, tied on one and slower on eight. Case 21 contributed
a large share of the difference (22.838 to 10.665 s). Case 27 went
from 19.809 to 16.631 s. Both tied on objective.

The previous two persistent-disk totals were 323.273 and 330.862 s.
The new candidate median is 4.51% below the former and 6.70% below
the latter. The initial unchanged baseline on this disk also finished
in 321.766 s. The historical 2.35% increase therefore did not reproduce
consistently. Three passes describe the observed range and do not
guarantee a future speedup.

| Minimization case | Previous 330.862 s run | Current baseline | B median | C median |
| --- | ---: | ---: | ---: | ---: |
| 13, meshed | 855 | 902 | 872 | **852** |
| 14, large | 301 | 301 | 301 | **307** |
| 19, tight-base-holdout | 1593 | 1453 | 1593 | **1453** |

The other 27 objective medians matched B and the previous 330.862 s
run. Compared with the earlier TCG reference, C improved 17 objectives
and tied 13. TCG was not rerun here.

Case 14 is a real score regression in the three full passes. The
minimization result was 307 each time, versus 301 before the changes.
Its 400 arcs and 150 commodities yield 55,247 capacity-feasible pairs,
above the solver's 12,000-pair cutoff. This selects its path-based
search. It limits greedy work to 19% of the budget and path generation
to 29%, then allows 94% of the remaining internal deadline for a
single-worker search. The internal deadline is 58% of the 60 seconds.
The same random seed can therefore explore different candidates under
different timings. This explains why faster execution does not guarantee
a better objective. It does not establish which step changed this score.
No solver or time budget was adjusted.

### Matched boots and fixed work

These medians use only the five initial solver boots, 15 control solver
boots and 15 candidate solver boots. Starts time the host command through
`--wait docker`. Restarts include stopping the running VM. QEMU exit is
measured from the stop or restart request.

| Measurement | Before | B | C |
| --- | ---: | ---: | ---: |
| Start to Docker | 27.640 s | 29.244 s | 23.752 s |
| Restart to Docker | 40.510 s | 35.369 s | 29.924 s |
| QEMU exit | 14.411 s | 4.891 s | 4.725 s |
| One-worker 14-queens | 168.16 ms | 169.70 ms | 169.70 ms |
| Two-worker 14-queens | 176.43 ms | 179.67 ms | 179.33 ms |
| Docker-ready RSS | 2440.75 MiB | 2460.80 MiB | 2506.30 MiB |
| Maximum sampled RSS | 3353.30 MiB | 3464.70 MiB | 3540.05 MiB |
| Releases of at least 345.6 MiB | 15/15 | 44/45 | **45/45** |

Each boot ran four searches per worker count and checked 365,596 or
731,192 solutions. Fixed-work medians were close between the two repeated
arms. They were slightly slower than the initial single series. Median
ready RSS was 45.50 MiB higher with C than B. RSS at readiness includes
guest cache and the emulator's own memory.

The [upstream mutex fixture](https://github.com/nfzerox/VirtualIntelMacOnAppleSilicon/blob/5ac274ab07a72feb8c3eca282a736132c60bc2d1/Source/HybridHypervisor/Tests/translation-lock.swift)
checked 40,000 protected updates with eight workers and measured
contention separately. On Gemma the median of five average waits fell from
7.2 to 1.3 microseconds. The original missed the fixture's four-microsecond
target in all five runs and the candidate passed all five.
[Alternating samples](qemu-hybrid-4-signal-locks.csv) also include a
local M1 Pro. The first complete local series missed the timing target
on both builds. Under lower load, the unchanged candidate passed five
of five with a median of 1.6 microseconds. The timing target is
load-sensitive. All those tests completed within their cleanup guards.

## Compose and container start

The [build samples](qemu-hybrid-4-signal-builds.csv) use the same web
context and Node base image digest. Each round built with
`docker compose build --no-cache`, immediately repeated with caching,
then restarted Hybrid and repeated with caching again. The base image
and filesystem were already present for both arms. The first unpaired
fixture build is recorded separately. The measurements include the
host CLI. Every cache hit required BuildKit to report both the frozen
pnpm install and the application build as cached.

| Median time | Samples per arm | B | C |
| --- | ---: | ---: | ---: |
| No cache | 3 | 64.058 s | 58.955 s |
| Immediate cache hit | 3 | 1.702 s | 1.909 s |
| First cache hit after restart | 3 | 2.580 s | 2.576 s |
| Repeated cache hits, new tags | 12 | 0.973 s | 1.158 s |
| Detached container launch | 30 | 0.519 s | 0.526 s |
| Start through HTTP response | 30 | 1.554 s | 1.369 s |
| Stop through Docker exit | 30 | 0.326 s | 0.315 s |

The [web launches](qemu-hybrid-4-signal-starts.csv) used the unchanged
fixture image in two batches of 15 per arm. Six additional launches per
arm used the rebuilt images. All 72 served the expected HTML and stopped
with status 143 and no OOM flag. No increase in the stop timeout was
needed.

### Cache-hit timing

C was slower in the initial warm samples. Four additional boots ran
[84 timed builds](qemu-hybrid-4-signal-trace.csv) in B, C, C, B order.
Each boot did one priming build and alternated ten builds of the same
tag with ten new tags. The second boot of each arm reversed the order
of these two operations. Only the per-boot diagnostic tag was retargeted.
The original images and all tags from prior boots remained intact.

| Median across 20 cache hits per arm | B | C |
| --- | ---: | ---: |
| Reuse a diagnostic tag | 0.985 s | 1.212 s |
| Create a new tag | 1.047 s | 1.090 s |
| BuildKit metadata, either group | 0.3 s | 0.3 s |
| BuildKit image export, either group | 0.1 s | 0.1 s |

The rounded BuildKit medians hide some export stalls. For new tags the
mean export time went from 0.140 to 0.215 s. Compose buffers its progress
output. The CSV records both BuildKit's reported times and the times the
host received progress lines. They cannot isolate translator CPU cost.

Four more [paired trials](qemu-hybrid-4-signal-pairs.csv) measured QEMU
and client process CPU time separately. The order was B/C, C/B, C/B
and B/C. Each boot primed the cache once and then rebuilt the same
diagnostic tag twelve times. The table excludes the eight priming
builds. It uses all 48 subsequent hits per engine. CPU time is summed
across threads. QEMU CPU time includes all guest activity.

| Cache-hit measurement | B | C |
| --- | ---: | ---: |
| Median elapsed time | 1.026 s | 1.065 s |
| Mean elapsed time | 1.077 s | 1.060 s |
| Mean QEMU CPU time | 1.274 s | 1.218 s |
| Mean client CPU time | 0.200 s | 0.200 s |

C's median was about 40 ms slower and its mean was 17 ms faster.
C had the lower median on one of the four boot pairs. The samples
share a cache and guest state within each boot. Across the different
warm-build tests, these data do not establish a consistent speedup
or rule out a regression. The translator change was retained for its
repeatable solver and startup gains.

## Memory and CPU load

C passed **162/162** releases and **398/398** HTTP checks during the
memory probes. The minimum RSS drop was 353.25 MiB and the median
379.67 MiB. B passed 157/158 releases and 386/386 HTTP checks. The
[boot ledger](qemu-hybrid-4-signal.csv) includes the separate stages
before the final daemon, and the failed control sample remains in the
[memory CSV](qemu-hybrid-4-signal-memory.csv).

The [release samples](qemu-hybrid-4-signal-memory.csv) keep the prior gate.
An in-container worker retained and verified 48 MiB and wrote a test
byte to every 4 KiB page of a separate 384 MiB mapping. It checked
zero-fill on allocation, released the mapping and checked the retained
bytes again. Host QEMU RSS had to fall at least 345.6 MiB (90%) in the
sample taken 4.5 seconds after release. The HTTP server continued returning
the exact file contents. Linux reported memory at order 5 (128 KiB)
with a per-CPU list fraction of 256. No cache flush or balloon inflation
was used.
The [bounded exit compaction](../../Sources/ConjetVZ/HybridExitReclaim.swift)
was unchanged.

| Additional stress check | B, original translator | C, updated translator |
| --- | ---: | ---: |
| Repeat cases 10–15, then 30 releases | 30/30 in 182.73 s | 30/30 in 181.59 s |
| Smallest RSS drop after this group | 356.73 MiB | 353.25 MiB |
| Sustained service | 25/25 in 151.59 s | 25/25 in 151.80 s |
| Sustained service with CPU work | 24/24 in 153.68 s | 24/24 in 151.03 s |
| Smallest drop with CPU work | 366.77 MiB | 366.66 MiB |
| Searches with one worker and with two | 396 each | 420 each |
| HTTP checks across these three tests | 164/164 | 164/164 |

The extended cases used the same six solvers **in addition to** the 30-case
series. Both sets of six validated. Their times are excluded from the
standard totals. During the concurrent test, the CPU loop ran for 155.25 s
on B and 152.64 s on C. Throughput was 7.87% higher on C in this trial.

**One B release failed on boot 19.** After cases 10–15, the third drop
was 341.687 MiB. Linux free memory rose by 383.38 MiB but host RSS had
only risen by 342.72 MiB during allocation. Some pages may have already
been resident. On boot 42, free blocks smaller than
the [Linux reporting order](https://github.com/torvalds/linux/blob/v6.8/mm/page_reporting.c#L248-L280)
grew from about 20 to 49 MiB across the last release. Counters were
added after the miss and cannot establish its exact cause. The threshold
and sampling time stayed fixed. The control failure remains in the ledger.

The control also logged a `BrokenPipeError` on boot 18. Case 19's
optional polishing worker wrote to a closed pipe. The parent's deadline
cleanup closes that pipe before joining the worker. The solver and
container exited successfully and the validator accepted the result.

## Checks and limitations

The [launch regression tests](../../Tests/ConjetVZTests/QEMULaunchTests.swift)
execute the guest script with isolated service files and a simulated
systemd interface. They cover automatic init, explicit choices, custom
units and drop-ins, a missing helper, a failed write, TCG and preflight
fallback. The local SwiftPM native debug and release products built.
All 176 selected tests passed in three guarded groups (89 in 4.50 s,
52 in 7.44 s and 35 in 4.69 s). The original combined run completed
its tests but reached the runner's cleanup reserve. The smaller groups passed
independently inside the normal 15-second limit. The monitor's native
shadow-root regression also passed.

ShellCheck passed for the builder and boot script. With four-space
indentation and a 120-column limit, the launch test file passed strict
Swift formatting checks. The formatter's two-space defaults flagged the
test file. Formatting the changed production ranges with the four-space
settings yielded no diff. The rest of that file retains existing style
warnings. SwiftPM warned about the native build system and the existing
capture at `DockerSocketBridge.swift:979`. These checks affect guest
services and emulator synchronization. They have no new graphical surface
to screenshot.

The Gemma comparison used the same development CLI and daemon for both
arms with separately built, ad-hoc signed emulators. The installed app,
other VMs and users' Docker sockets were outside this qualification.
After checking the disk for open handles and comparing the archived
manifest and journal hashes with Gemma's copies, the runner's temporary
workspace and its QA disk were removed. Only the results were retained.

| Staged file | SHA-256 |
| --- | --- |
| CLI | `6dcd7448fe8d98e2750854bb3b1f90fb9e11c3e653e48f6511f2716230f7294e` |
| Daemon | `5c7e5fa81112f38c6e3c6d86b9d1c1964257df7203f90b1c6ad78349889d8b4d` |
| B emulator | `e7ef0e754f00d006167cd87dd05eb06293e917c1d268b944f81c2ba4c6b6febf` |
| C emulator | `e313c5b161ae8b5739d35ad2023eddec4761b2f2cbf8c388935cd336479df37f` |
