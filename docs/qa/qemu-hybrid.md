# Hybrid Hypervisor on Gemma

The [latest short performance check](gemma-perf.md) covers both engines,
including the Hybrid translator and memory changes, native timing pairs,
and the remaining differences in cache-hit times and solver scores.

The [previous short release check for Hybrid and native ARM64](gemma-dual.md)
covers PID 1 shutdown, memory under load and retained Docker data on
two persistent disks. It reports the performance differences and
the image import that required additional host storage.

**Keep Hybrid opt-in.** On December 24, 2026 Gemma ran full x86_64
Ubuntu guests and separate diskless Linux tests on an M3 Ultra running
macOS 26.5.1. Use the
[development build instructions](../x86_64.md#experimental-hybrid-hypervisor)
to build `Conjet-Hybrid-4`.

The [same-disk qualification for warm builds and RSS](qemu-hybrid-4-cache.md)
covers the smaller lookup tables, two instruction translations and
memory return after repeated solver exits. It includes all three
30-case passes and separate repeatability checks for cases 13, 14 and 22.
The [native ARM64 follow-up](qemu-hybrid-4-cache-arm64.md) covers
the separate Jetstream profile and its Docker compatibility results.

The [previous qualification](qemu-hybrid-4-signal.md) covers
automatic signal forwarding, repeated FrontierOR runs, cold and warm
builds, and memory reclamation with the updated translator lock.

The [persistent disk qualification](qemu-hybrid-4-persistent.md) follows
one Ubuntu disk across repeated starts and restarts. It adds checks for
Docker state and for memory release immediately after solver workloads.
The fresh-disk and diskless results below predate the exit-triggered
compaction change.

## Full Ubuntu and Docker qualification

The local development CLI and daemon used Lima 2.3.1 with two vCPUs,
4096 MiB of RAM, a fresh 16 GiB sparse disk and the same checksum-verified
Ubuntu 24.04 AMD64 Docker image per boot. The control used Conjet's Darwin
QEMU 11.2.0 with TCG. Hybrid used the staged 11.1.90 build with its Nehalem
CPU model. These are end-to-end comparisons of the two Conjet profiles.
The diskless speedup tests run TCG and Hybrid 4 in the same binary.
The comparison with Hybrid 3 uses the earlier binary.

Each case had a single 600 s wall limit, including setup and teardown,
under an exception granted for this qualification. The normal 15 s rule
is unchanged. Independent VMs overlapped on Gemma. The profiles had
separate Docker sockets, no host mounts and no shared project caches.
The isolated Docker clients used explicit `DOCKER_HOST` values. Buildx
warned about selecting the named context, so the checks verified the
target Docker endpoint directly. Docker reported two CPUs and x86_64.
Hybrid required a recorded handoff, a second CPU join and an observed
return of free pages. Startup fallback to TCG would have failed the check.

### Conjet-Hybrid-4 qualification

**All seven Hybrid workload guests booted, completed their workloads and
powered off gracefully on the first attempt with the final build.**
All seven TCG guests also reached Docker and powered off. One TCG case
failed the memory threshold. The [lifecycle CSV](qemu-hybrid-4-lifecycle.csv)
records each VM, including that nonzero case exit. The observed success
rate covers this build, host and workload set.

| Measurement | TCG | Hybrid 4 | TCG time / Hybrid time |
| --- | ---: | ---: | ---: |
| Start to Docker API, median of seven | 106.682 s | 66.630 s | 1.60× |
| Compose web build, cold | 290.220 s | 104.574 s | 2.78× |
| Compose web build, warm | 6.815 s | 3.300 s | 2.07× |
| Detached container start | 3.385 s | 1.871 s | 1.81× |
| Start through verified HTTP response | 8.020 s | 3.772 s | 2.13× |
| Solver execution time, total | 849.545 s | 331.492 s | 2.56× |
| Graceful stop to confirmed exit, median | 3.619 s | 4.441 s | 0.81× |

The [30 solver comparisons](qemu-hybrid-4-frontieror.csv) use the same
practice 018 inputs, validators, optimization directions and 60 s
budgets described under [FrontierOR](#frontieror). Both engines returned
30 valid solutions. Hybrid finished faster on all 30 rows, with a
**3.49× median paired speedup** (1.07–18.91×). Seventeen pairs reached
3×. Hybrid improved 17 objectives and tied 13. The ratio of total
times weights longer cases more heavily than the median paired ratio.

The web case used the same archived project and pinned base image
described below. Both engines built cold and warm AMD64 images and
served the expected dashboard title. Readiness ranged from 53.424 to
73.979 s for Hybrid. Stops took 3.962–4.673 s including guest unmount,
Linux power-off, QEMU exit and daemon cleanup. No signal or restart
was needed. Five guests logged one successful instruction refetch each.
None reported an engine fault or fell back during startup or the workload.

The service held live data for 159.73 s with **50/50 HTTP checks**,
no restart, no OOM and **24/24 successful memory releases**. The
minimum RSS drop was 376.00 MiB (97.9% of 384 MiB), the median
380.69 MiB and the maximum 383.98 MiB at 4.5 s. TCG passed 42/42
HTTP checks over 158.70 s and 0/20 releases (254–326 MiB, median
282 MiB). Two more releases after the Hybrid web build returned
382.34 and 381.61 MiB. The 345.6 MiB minimum stayed unchanged.

Hybrid's higher baseline RSS remains a tradeoff. At readiness, median
QEMU RSS was **2,334.20 MiB on Hybrid and 921.78 MiB on TCG**. After
removing the web container and waiting 4.5 s it was 4,126.41 and
1,846.91 MiB, respectively. The measurements include emulator memory
and guest file cache. Anonymous memory reclamation does not bound total RSS.

### Isolated comparisons with Hybrid 3

The final Hybrid 4 build completed **15/15 full guest lifecycles**.
The seven workload guests above, seven additional isolated guests and
one guest exercising QMP pause/resume all reached Docker and powered
off cleanly. The final build used SHA-256
`083d0d5e45019375e0acfb12433bd76f9addb06498364a66a3ed995bc4b43dc5`
for the staged, ad-hoc signed QEMU executable on Gemma.

For the [isolated comparison](qemu-hybrid-4-isolated.csv), one guest
ran at a time. The first pair ran Hybrid 3 then 4, and the second
reversed the order. The first three pairs gave medians of 41.152 s
on Hybrid 3 and 45.695 s on Hybrid 4. We then fixed the sample at
seven pairs to match the size of the main test. The CSV retains every
observation, the build order and the guest's network status.

All 14 guests reached Docker and powered off normally. The median
time to Docker was 45.308 s for Hybrid 4 and 154.465 s for Hybrid 3.
Ubuntu's network wait hit its timeout on one Hybrid 4 boot and four
Hybrid 3 boots. The guest reported the network interface down at that
point, then recovered in each case. The difference in raw medians is
dominated by those waits. No network wait timed out in the seven
Hybrid 4 workload VMs or the pause/resume guest.

Across all seven pairs the median of the individual Hybrid 4 / Hybrid 3
boot-time ratios was 0.981. As a sensitivity check, boots without a
network wait timeout had medians of 43.889 s on Hybrid 4 (six samples)
and 41.152 s on Hybrid 3 (three samples). The small, unequal groups
leave uncertainty about full guest startup under other conditions.
Graceful stops took a median 4.041 s on Hybrid 4 and 1.956 s on Hybrid 3.
The extra time is spent after the power request.

Three pairs also built and served the web application. Cold build
medians were 92.109 s for Hybrid 3 and 88.902 s for Hybrid 4. Warm
build medians were 3.002 s and 1.938 s, respectively. In the first
pair, time to a verified response increased from 2.353 s to 3.213 s.
The [repeated starts](qemu-hybrid-4-starts.csv) use two additional
fresh guests per version, 15 new containers on each guest and one
second between removals and the next launch. Each pair reversed the
order of the preceding web comparison. Each HTTP timing starts at
`docker run` and includes the detached start, `docker exec` and polling
for the expected page title over loopback.

| Guest pair | Hybrid 3 detached | Hybrid 4 detached | Hybrid 3 HTTP | Hybrid 4 HTTP |
| --- | ---: | ---: | ---: | ---: |
| 3, Hybrid 4 first | 0.591 s | 0.690 s | 1.721 s | 2.090 s |
| 6, Hybrid 3 first | 0.828 s | 0.779 s | 2.383 s | 2.434 s |
| Median of 30 per build | 0.7315 s | 0.7345 s | 2.0785 s | 2.3095 s |

**HTTP latency remains a performance gap.** Both builds served all
30 requests. The median detached start changed by +0.4%, while
verified HTTP readiness took 0.231 s longer (+11.1%). Measured
separately, the median time from the detached return until HTTP readiness
was 1.254 s on Hybrid 3 and 1.5265 s on Hybrid 4. The starts within
a VM share its kernel and caches. These measurements cannot isolate
the application, guest scheduling and the client probe from each other.

### Conjet-Hybrid-4 diskless comparison

All **132/132 boots** finished with cleanup in 1.91–13.65 s. The
120 CPU boots alternated four configurations with 15 repetitions of
each worker count. They used TCG, Hybrid 4 with reporting order 9,
Hybrid 3 with order 5 and Hybrid 4 with order 5. All Hybrid cases
used fraction 256. The remaining 12 boots used Hybrid 4 with order 5.

| Workers | Hybrid 3 boot | Hybrid 4 boot | Change | Hybrid 3 CPU | Hybrid 4 CPU | Change | Median TCG / Hybrid 4 CPU |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1.78072 s | 1.78582 s | +0.29% | 0.18397 s | 0.18396 s | −0.003% | 3.57× |
| 2 | 1.78607 s | 1.77916 s | −0.39% | 0.18690 s | 0.18627 s | −0.34% | 3.60× |

All 30 paired speedups cleared 3× (3.43–3.74×). All eight median
checks passed the 3% limit against the previous build and the order 9
control. The standard and two heavy releases returned 418.20, 408.23
and 394.48 MiB. Process RSS can include unrelated pages freed at
the same time.

The ten power-button boots sent the request during a two-worker search.
All ten produced 731,192 solutions and powered off. The largest
absolute guest-to-host timing difference was 1.00 ms. These searches
finished on TCG in a median of 0.694 s. They are excluded from the
acceleration ratios.

### Guest shutdown in Conjet-Hybrid-4

In the earlier run, Lima sent the power button event to both failed
guests. Neither completed shutdown before the supervisor intervened.
The logs do not identify a particular guest instruction as the cause.
The [power-down patch](../../build-support/hybrid-qemu/0008-conjet-powerdown.patch)
changes how QEMU handles that event. It pauses all vCPUs at a boundary,
waits for QEMU to recover their state and flushes translations that can
be stale after engine writes. The same CPU's work queue orders the
exclusive flush before restoring QEMU's code-page tracking. Migration
and display tracking are unchanged. TCG runs the shutdown path until
power-off or reset. This does not issue QMP `quit` or terminate the VM.

The first candidate checked the guest instruction bytes at every
translated block during shutdown. Both affected solver groups validated
and eventually powered off, but took about 31 s after the request.
Both failed Conjet's unchanged 18 s limit. The diskless test measured
6.54 s for a two-worker search interrupted by a host power request.
Flushing translations alone then exceeded the diskless deadline.
Hybrid had also cleared the code dirty bits to track TCG writes. Once
there are no translations left to invalidate, restoring those bits
lets TCG track newly translated pages normally. The same interrupted
search finished in 0.67–0.68 s on three diagnostic boots.

The first build with that flush passed all five solver groups and
the service test, but the cold web build stalled during compilation.
The supervisor stopped the case after 594.3 s. A separate diskless
power-button test also lost the final workload markers. A repeat with
instrumentation showed the guest timestamp counter advancing **31.9425 s**
during **0.6985 s** of host work. The 31.244 s difference matched the
offset between the host clock used by QEMU and the engine's Mach
absolute clock. This confirms a time jump at handoff. It does not
establish the sole cause of the earlier build stall.

The [clock patch](../../build-support/hybrid-qemu/0009-conjet-tsc.patch)
uses [Darwin raw uptime](https://developer.apple.com/documentation/driverkit/kiotimerclockuptimeraw)
for QEMU timestamp reads and pause/resume offsets when Hybrid is enabled.
This keeps both paths on the engine's time base even after the host has
slept. Ordinary TCG retains its original clock. In the diagnostic rerun,
the two readings were 0.7087 s in the guest and 0.7081 s on the host.

The clock fix alone passed 132 diskless boots, the web build and the
service test. The guest for rows 16–21 still failed after all six
solutions validated. QMP requested power-off but the vCPUs never
completed the pause. The test supervisor cleaned up the failed VM.
In an instrumented reproduction after rows 27–30, one vCPU repeatedly
stopped at the TLB invalidation in `pt_slot_changed_impl`. The other
was waiting for the monitor lock in `translate_here`. Both had a
pending stop request.

The [monitor fix](../../build-support/hybrid-qemu/0010-conjet-shadow-roots.patch)
limits the private mapping exception to the low address root. The
high root uses those same indices (480 and 482) for ordinary Linux
kernel mappings. Skipping them during a write or retirement could leave
a child on the list of shadow tables after its parent was freed. The
invalidation loop would then keep selecting that child under the lock.
One diagnostic guest exercised slot 482 during 10 writes and 1,669
retirements. Three others never used either slot. All four completed
cleanly with the fix. These instrumented runs are separate from the
clean rebuild reported above.

The [native regression](../../benchmarks/qemu-hybrid/check_shadow_roots.py)
compiles the pinned monitor's slot selection and table retirement code
with a three-page test pool. It checks writes and whole-view removal
at indices 479–483 while protecting both private entries. It reproduced
orphaned children at both indices on the original source and passed on the
patched source. To repeat, use a trusted checkout of the engine pinned
in the build script, apply patch 0010 in that checkout and run
`python3 benchmarks/qemu-hybrid/check_shadow_roots.py "$engine/Source/HybridHypervisor/Monitor/monitor.c"`
from the Conjet repository. The native check covers list ownership.
The live guests exercise the hardware translation and invalidation paths.

The final qualification requires a normal `conjet stop`, successful
daemon exit, the QMP request, exactly one shutdown handoff in the
Hybrid log, Linux `poweroff.target` and `reboot: Power down`, and QEMU
exit without a termination signal. Both PID files and the forwarded
Docker socket must disappear. The outer 600 s qualification allowance
does not extend Conjet's shutdown limit.

An additional full guest completed 400 QMP stop/resume cycles,
verified Docker and powered off gracefully in a 106.68 s case. An
earlier diagnostic client kept the QMP reader open after the cycles,
delaying Lima's power request until cleanup. That run failed. The
corrected test closes both the reader and socket before Conjet stops.

### Results with the revised guest startup script

These are the earlier **Conjet-Hybrid-3** results.

**The memory and workload checks passed. Full VM stability failed.**
All seven fresh Hybrid guests reached the Docker API with both vCPUs
active, fraction 256 and reporting order 5. Five confirmed a clean
shutdown. All seven TCG guests reached Docker and shut down cleanly.
The TCG service failed the separate memory threshold below.

| Workload | TCG | Hybrid | TCG time / Hybrid time |
| --- | ---: | ---: | ---: |
| Start to Docker API, median of seven | 87.669 s | 60.832 s | 1.44× |
| Compose web build, cold | 346.871 s | 94.776 s | 3.66× |
| Compose web build, warm | 6.648 s | 3.856 s | 1.72× |
| Detached container start | 5.044 s | 1.881 s | 2.68× |
| Start through verified HTTP response | 10.506 s | 3.378 s | 3.11× |
| Solver time, sum of all 30 cases | 827.072 s | 331.963 s | 2.49× |

Docker readiness took 58.094–64.017 s on Hybrid and 76.675–98.051 s
on TCG. Median QEMU RSS at readiness was **2,371 MiB on Hybrid** and
916.66 MiB on TCG. Each build profile used one clean archive of
`chum-mem` at `44f433722aa4f055055c0e72806326ee4163ce27` and the same
Node 25 Alpine base digest. The cold run began with an empty Docker
image store. The second `docker compose build web` reused layers.
Both produced AMD64 images. An in-container loopback request checked
the dashboard title without exposing a host port. These are individual
observations and include network and host load variation.

After the container was removed and 4.5 s elapsed, QEMU RSS was
4,153.81 MiB on Hybrid and 1,852.27 MiB on TCG. Linux still had about
1,021 MiB cached in the Hybrid guest. Two subsequent 384 MiB anonymous
releases in that VM reduced RSS by 380.14 and 379.92 MiB. Successful
reclamation of those allocations leaves a higher overall host footprint.

### FrontierOR

The [per-case results](qemu-hybrid-frontieror.csv) record elapsed
seconds, raw objectives, optimization direction and SHA-256 digests.
Both profiles returned **30/30 valid solutions**. Hybrid finished
faster in 30/30, with a median paired speedup of **3.06×** and a range
of 1.06–17.61×. Sixteen pairs reached 3×. Hybrid improved 17 objectives,
tied 13 and lost none. These are local practice results, with one
observation per manifest row. They do not predict private leaderboard
scores or a uniform 3× speedup.

The offline practice 018 solver archive had SHA-256
`2c7d2c829d6b45aaedfa019697325ce0d532bc0e418650d70871153532f1771b`.
The eight solvers ran on the 12 public and 18 synthetic manifest rows.
Rows 17 and 30 reuse the same input, giving 29 distinct inputs. Each
row received 60 s. The harness verified input and source hashes,
timed subprocess launch to exit with the guest monotonic clock and
applied the handoff's schema and problem-specific checks. Each run
used an unprivileged, network-isolated AMD64 Python 3.14.11 container
with CPUs 0 and 1, a 4 GiB address space limit and no swap. Both
profiles used the same Python image digest, `sha256:4d84f2ac464feeb211ba2fdc3e8766446938404b01ab71b16171404119d20b85`.

Each profile used five fresh VMs for rows 1–9, 10–15, 16–21, 22–26
and 27–30. The Hybrid VMs for 10–15 and 16–21 exited their containers
successfully, then failed to confirm shutdown. Lima sent QMP
`system_powerdown` to both. The first guest logged no stopped services.
The second reached filesystem unmounting. Neither logged power-off
before forced cleanup. Both failed the lifecycle check even though
their outputs validated. The supervisor verified the test processes
exited. The shutdown changes above address this failure mode.

### Sustained allocation regression

A network-isolated AMD64 container kept an HTTP service and 48 MiB of
patterned data live for at least 150 s. Each cycle checked zero-fill,
wrote and read back every 4 KiB page of a new 384 MiB anonymous mapping,
released it and checked the live data after 4.5 s. The HTTP responses
had to identify the same service process before and after each release.
The memory threshold stayed at 345.6 MiB per release. The table includes
failed runs. Passing the HTTP checks alone did not qualify memory.

| Guest setting | HTTP responses | Releases meeting threshold | Minimum RSS drop (MiB) | Median (MiB) |
| --- | ---: | ---: | ---: | ---: |
| TCG, Linux defaults | 44/44 | 0/21 | 240.0 | 278.0 |
| Hybrid, fraction 256, order 9 | 50/50 | 8/24 | 301.7 | 332.0 |
| Hybrid, fraction 512, order 9 | 52/52 | 9/25 | 285.0 | 328.4 |
| Hybrid, fraction 256, order 5 set in test guest | 52/52 | 25/25 | 372.8 | 378.3 |
| Hybrid, fraction 256, order 5 set during startup | 50/50 | 24/24 | 374.6 | 378.4 |

The rebuilt Hybrid service ran for 160.08 s without a restart, OOM
or data mismatch. Its smallest RSS drop was 374.61 MiB (97.6% of the
allocation) at the 4.5 s observation.

The original Hybrid setting passed the first eight cycles. Its ninth
release returned 344 MiB, and later releases returned less. The fraction
controls how many free pages can stay on the per-CPU lists. The Linux
[reporting order](https://github.com/torvalds/linux/blob/v6.8/mm/page_reporting.c#L12-L35)
controls the minimum size of a free block eligible for reporting. The
startup script now changes the guest default from 2 MiB to 128 KiB
after successfully limiting the per-CPU lists. The host still reclaims
only guest-isolated pages. No cache drop or VM resize was used.

### Initial full-guest runs before the reporting-order change

The original Hybrid web build reached Docker in 57.940 s, built cold in
113.845 s and warm in 2.802 s, and served the page in 2.494 s.
A second build followed by a two-release memory check passed both times
(380.33 and 378.00 MiB). Those short checks missed the sustained regression.

All 30 initial Hybrid solver outputs validated, but two VM lifecycle
failures occurred. The first attempt at cases 27–30 stalled before
solver execution. Docker stopped answering, both vCPUs stayed busy and
the sampled guest instruction pointers and disk counters stopped changing.
The isolated guest was stopped through QMP. A fresh attempt within the
same time budget returned four valid solutions but failed to power down
on request. The test emulator required forced termination. Process exit
was verified separately. These observations do not establish a cause.

## Diskless comparison of reporting orders 9 and 5

With the same signed QEMU and a fixed 4 GiB guest, the diskless
benchmark loaded the balloon driver on every boot. Each round alternated
the order of TCG, Hybrid with fraction 256 and order 9, and Hybrid with
fraction 256 and order 5. Both Hybrid settings used the same limits for
per-CPU free pages. PID 1 checked both values before the first timing
marker. The harness measured time on the host and verified 365,596
solutions to 14-queens per worker. Each cell is a median of 15 runs.

| Workers | Order 9 boot (s) | Order 5 boot (s) | Boot change | Order 9 CPU (s) | Order 5 CPU (s) | CPU change | TCG / order 5 CPU |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1.712 | 1.718 | +0.36% | 0.1842 | 0.1834 | −0.39% | 3.56× |
| 2 | 1.725 | 1.715 | −0.54% | 0.1860 | 0.1874 | +0.77% | 3.55× |

All four median changes stayed inside the 3% limit. All 30 paired
CPU speedups cleared 3× (3.35–3.64×). The standard release returned
426.86 MiB and both heavy releases passed at 416.02 and 390.72 MiB.
RSS includes other pages freed during the observation. All 92 boots
(30 TCG, 30 previous Hybrid, 32 revised Hybrid) ended in power-off
and cleanup within 15 s. The diskless comparison isolates the change
in reporting order. It excludes Ubuntu, Docker and filesystem shutdown.

## Earlier diskless boot and performance with guest page-list tuning

The main diskless run passed **50/50 tuned Hybrid boots** on Gemma.
It also passed 30/30 Hybrid boots with Linux defaults and 30/30 TCG
boots. All 110 guests powered off within the 15 s limit and all process
groups exited. This is the observed rate for these cases. It does not
cover Ubuntu cloud-init, Docker builds or 60 s FrontierOR solver runs.

Every comparison used the same signed executable, kernel, initramfs,
Nehalem model, two vCPUs, 4096 MiB and 128 MiB translation cache. Each
row shows medians for 15 boots per configuration. Boot time ends at the
first CPU marker. Each worker had to find exactly 365,596 solutions to
14-queens. The last column is the median of paired TCG-to-tuned ratios.

| Workers | TCG boot (s) | Hybrid default boot (s) | Tuned boot (s) | TCG CPU (s) | Hybrid default CPU (s) | Tuned CPU (s) | CPU speedup |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 2.413 | 1.735 | 1.734 | 0.6558 | 0.1827 | 0.1832 | 3.60× |
| 2 | 2.418 | 1.733 | 1.726 | 0.6625 | 0.1868 | 0.1868 | 3.54× |

All 30 pairs cleared 3× (3.24–3.68×). The additional guard against
untuned Hybrid allows 3% variation in each median. Boot time changed by
−0.06% and −0.38%, and search time by +0.28% and −0.02%, respectively.
Tuned median peak RSS during those searches was 499.3 and 500.6 MiB,
compared with 363.2 and 364.3 MiB under TCG.

## Heavy memory regression

The earlier two-cycle case below failed again on the same binary with
Linux's default page lists. RSS fell by 315.6 and 321.9 MiB against a
345.6 MiB minimum per release. A separate cold control timed out after
13.83 s including cleanup. In a diagnostic boot, `nr_free_pages` was
27,169 pages (106.1 MiB) below its pre-allocation value just after the
first unmap. It was still 66.8 MiB below that value at the 4.5 s check.

Linux can hold freed pages on [per-CPU lists](https://docs.kernel.org/admin-guide/sysctl/vm.html#percpu-pagelist-high-fraction)
before they reach the [free lists scanned by the reporter](https://github.com/torvalds/linux/blob/v6.12/mm/page_reporting.c#L154-L181).
Setting the fraction to 256 for this 4 GiB guest brought the free-page
count back to its starting level immediately after unmap. The
[kernel sets a minimum per zone](https://github.com/torvalds/linux/blob/v6.12/mm/page_alloc.c#L5201-L5245).
The guest kept its original page reporting order, huge page settings
and RAM ceiling. QEMU still releases only isolated, reported pages.

Each heavy boot kept 48 MiB live while checking zero-fill, writing a
pattern and checking it on every 4 KiB page of two successive 384 MiB
mappings. Both live-data checks, both 4.5 s RSS checks, engine handoff,
vCPU join, Linux CPU count, poweroff and cleanup were mandatory.

| Test | Passed | Minimum RSS drop (MiB) | Median (MiB) | Maximum (MiB) |
| --- | ---: | ---: | ---: | ---: |
| Standard | 10/10 | 395.5 | 397.6 | 404.7 |
| Heavy, first release | 10/10 | 389.7 | 395.6 | 404.6 |
| Heavy, second release | 10/10 | 378.0 | 379.9 | 388.8 |

The 10 heavy cases took 13.15–13.50 s including teardown. Process RSS
includes other guest memory and translator allocations, so the drop
can exceed 384 MiB. These checks measure anonymous memory reuse and
reclamation. They do not establish a deadline for releasing file cache.

## Guest startup script verification

The main benchmark sets the value from C in PID 1. A separate check
ran the actual shell fragment emitted by Conjet under Debian BusyBox
in the VM. This caught an early implementation error. A shell `read`
returned the first digit and then EOF on the numeric procfs file, so the
script skipped the write. The corrected script matches the whole line
with `grep`. Linux read back 256 before the workload started.

With this shell initramfs, 14/14 tuned boots, 10/10 untuned Hybrid
controls and 10/10 TCG controls passed. All 10 CPU pairs cleared 3×.
The one- and two-worker median boot times changed by −0.17% and +1.11%
relative to untuned Hybrid in the same initramfs. Search times changed
by less than 0.03%. The standard release returned 399.8 MiB. All six
heavy releases passed, with a minimum drop of 378.0 MiB. Across the two
benchmark suites, **64/64 tuned boots, 40/40 CPU pairs, 11/11 standard
releases and 26/26 heavy releases passed**.

To check allocation cost separately, seven additional matched Hybrid
pairs ran three successive 384 MiB mappings with the 48 MiB live set,
zero-fill and pattern checks but no deliberate waits between cycles.
All 14 guests passed. Median time inside the allocation loop was 2.589 s
with Linux defaults and 2.582 s with the script. Median peak process RSS
rose from 980.1 to 989.0 MiB. This separate throughput check has no idle
observation and contributes no releases to the 4.5 s results.

In a separate 9.20 s integration case, the development CLI and daemon
selected the staged QEMU through QMP. A Lima test double checked that
the startup fragment matched the one in the initramfs and launched
real QEMU. Docker readiness was simulated. The CLI confirmed both vCPUs,
the Hybrid lane, 4096 MiB guest RAM, 684 MiB host RSS and a reclamation.
Linux verified reuse and powered off.

## Earlier Conjet-Hybrid-3 results with default guest page lists

All 40 Hybrid boots and 30 matched TCG boots passed in the diskless
suite. Every Hybrid run required all three observations — engine
takeover, vCPU 1 joining and Linux reporting CPUs `0-1` online. Every
guest had to finish its work and power off. The slowest case took 8.34 s
including teardown. There were no timeouts or cleanup failures.

| Workers | Engine | Boots | To CPU start (s) | CPU search (s) | Launch through poweroff (s) | Peak RSS (MiB) |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | TCG | 15/15 | 2.414 | 0.655 | 3.091 | 363.5 |
| 1 | Hybrid | 15/15 | 1.734 | 0.182 | 1.930 | 499.5 |
| 2 | TCG | 15/15 | 2.398 | 0.665 | 3.082 | 364.6 |
| 2 | Hybrid | 15/15 | 1.734 | 0.186 | 1.938 | 499.6 |

The table shows medians. All 30 pairs exceeded the 3× search target
with exact 14-queens counts. Median paired speedups were 3.60× and
3.56×. Individual ratios ranged from 3.36× to 3.69×. Both workloads
reached the first marker about 1.39× faster and finished through
poweroff about 1.60× faster. Hybrid used roughly 135 MiB more peak RSS.
Separate single boots with 1, 4 and 8 vCPUs also completed the search
with the expected number of engine joins.

For comparison with the historical program below, six more paired runs
used that same runtime-sized search on the new binary. All six completed
with correct results. The median paired search speedups were 8.30× with
one worker and 8.04× with two (three pairs each). The large difference
from the fixed-size result illustrates how sensitive translation speed
is to the exact guest instructions.

In the other 10 Hybrid boots, the guest verified its balloon driver,
wrote and checked one byte per 4 KiB page of a 384 MiB mapping, then
unmapped it. All 10 met the 345.6 MiB (90%) RSS reduction target within
4.5 s and passed a second allocation, zero-fill and data integrity check.
Median RSS was 499.8 MiB before allocation, 888.4 MiB at release and
506.1 MiB after 4.5 s. The median per-run drop was 381.6 MiB. Process
RSS also includes QEMU, the translator and other guest memory, so the
drop can exceed the allocation size.

| Sample | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| RSS drop (MiB) | 381.6 | 404.6 | 400.6 | 367.6 | 371.6 | 377.5 | 381.7 | 400.6 | 373.7 | 381.7 |

**A heavier memory test missed the 4.5 s target.** It kept a separate
48 MiB mapping live and checked zero-fill before writing each 4 KiB
page in two consecutive 384 MiB allocations. Both cycles preserved
the live data and passed readback. RSS fell by 312.8 and 299.9 MiB
at 4.5 s, or 81.5% and 78.1% of the allocation. In a separate boot
with one such allocation, RSS fell by 291.8 MiB at 4.5 s and 354.7 MiB
at 9 s. The two cases took 13.40 s and 12.33 s including cleanup.
The [Linux reporter](https://github.com/torvalds/linux/blob/v6.12/mm/page_reporting.c#L154-L181)
limits how many free blocks it sends in each pass. Lowering the minimum
report size in test guests did not reliably address the delay. The
original run left guest settings unchanged. The retest above uses the
new guest startup setting.

In a separate integration test on Gemma, the development CLI and daemon
selected the signed binary through QMP. A Lima test double launched that
command and forwarded real QEMU diagnostics. A simulated Docker endpoint
answered readiness checks. The CLI reported `qemu-hybrid`, 4096 MiB guest
RAM, 630 MiB host RSS and an observed reclamation. Linux passed the
reuse test and powered off. The whole case took 9.37 s.

## What changed

- The [pinned engine](https://github.com/nfzerox/VirtualIntelMacOnAppleSilicon/commit/c372a18d21fe7d61022147ecf554316804364f13)
  synchronizes newly translated code on M3. Its native regression check
  passed on Gemma, including rejection of repeated faults at the same PC.
- An intermediate build finished 30 matched CPU runs, then a separate
  memory boot logged `CPU1 failed to report alive state` despite an engine
  join. That case timed out and exited in 14.14 s including cleanup.
  The [QEMU patch](../../build-support/hybrid-qemu/0007-conjet-hybrid.patch)
  keeps the startup handshake on TCG. It watches for interrupt-enabled
  64-bit kernel execution by every secondary processor, following the
  [Linux startup sequence](https://github.com/torvalds/linux/blob/v6.12/arch/x86/kernel/smpboot.c#L217-L295).
  The benchmark separately verifies the online CPU list inside Linux.
- The next build scored 2.92× in the two-worker fixed-size search.
  The [build script](../../build-support/hybrid-qemu/build.sh) now applies
  an [upstream optimization for consecutive stack operations](https://github.com/nfzerox/VirtualIntelMacOnAppleSilicon/commit/c4b1f627ce4c6c5ec800cac009c42d52be60bc83)
  and checks the resulting translator source. Both engines passed an
  independent push/pop and stack-pointer check at 513 offsets, including
  runs crossing the guest page boundary.
- The balloon hook runs before Linux gets its reported pages back. It
  translates the offset across the q35 PCI hole, [unmaps the guest range](https://developer.apple.com/documentation/hypervisor/hv_vm_unmap(_:_:)),
  checks Darwin's page dispositions and replaces eligible backing with
  zero-filled memory. It [restores the guest mapping](https://developer.apple.com/documentation/hypervisor/hv_vm_map(_:_:_:_:))
  before acknowledgement. Failure to restore RAM stops QEMU. Shared,
  file-backed, misaligned and out-of-range mappings are excluded.

## Reproduce the diskless checks

Build the emulator as described above. Use a trusted Debian netboot
kernel and its matching installer initrd. This run used the following
SHA-256 digests verified against Debian's distribution list.

| Input | SHA-256 |
| --- | --- |
| `linux` | `14159c607ad9762133db41e479dafecde1d6a5fe715a8d65d292a3262e4b6bed` |
| `initrd.gz` | `8931fe75c6fefc90009f833afd6bb52d10e6f30d9723664eeee5f4258a7eabc3` |

Set `netboot` to the absolute directory containing those files and
`hybrid_dir` to the staged prefix. From the repository root, build
[PID 1](../../benchmarks/qemu-hybrid/init.c) with Zig and run the
[host benchmark](../../benchmarks/qemu-hybrid/run.py) with Python 3.

```sh
set -euo pipefail
qa="$(mktemp -d /tmp/conjet-qa.XXXXXX)"
module=usr/lib/modules/6.12.117+deb13-amd64/kernel/drivers/virtio/virtio_balloon.ko.xz
/usr/bin/tar -xOf "$netboot/initrd.gz" "$module" | xz -dc >"$qa/balloon.ko"
zig cc -target x86_64-linux-musl -static -O2 -s benchmarks/qemu-hybrid/init.c -o "$qa/init"
(cd "$qa" && printf 'init\nballoon.ko\n' | cpio -o -H newc) >"$qa/initramfs"
python3 benchmarks/qemu-hybrid/run.py "$hybrid_dir/bin/qemu-system-x86_64.hybrid" \
  "$netboot/linux" "$qa/initramfs" --pairs 15 --compare-page-lists --memory 1 --heavy 1 --powerdown 10 \
  | tee "$qa/results.jsonl"
```

The harness starts one fresh guest per case and engine. It reserves
0.8 s of the 15 s deadline for heavy teardown and 2 s for other cases.
It checks process group exit, alternates engine order and verifies
the sysctl and reporting order on every boot. `--compare-page-lists`
adds a Hybrid control using only the per-CPU change. Substitute
`--compare-previous` to use guest defaults as the control. Add
`--compare-build /path/to/previous/qemu-system-x86_64.hybrid` to
interleave an earlier binary using identical guest tuning. The
`--powerdown` boots send QMP `system_powerdown` on a separate socket
at the start of the two-worker search. They require exactly one
handoff before the correct result and guest power-off. The 1 GHz guest
timestamp counter must agree with host elapsed time to within 0.5 s
across the transition, including serial delivery latency. Other boots
reject any shutdown handoff during the measured work. The
new search fixes the board size at compile time. The older experiment
passed it at runtime, so the timings belong to separate comparisons.

## Earlier upstream CPU experiment

Gemma ran macOS 26.5.1 on an M3 Ultra with 32 host CPU cores. Each launch
booted a fresh, diskless x86_64 Linux guest directly under QEMU. The same
[upstream build](https://github.com/lima-vm/lima-hybrid-hypervisor/tree/671dc50b19009ebc8d6907a27eb1278090526907)
ran both modes. The [build script](https://github.com/lima-vm/lima-hybrid-hypervisor/blob/671dc50b19009ebc8d6907a27eb1278090526907/build.sh)
pins QEMU `6883fb508cb7` and the engine `0c29f1f0fcaf`.
The only change between paired launches was the wrapper's
`LIMA_HYBRID_HYPERVISOR` value, 0 for TCG and 1 for Hybrid.

| Workers | Mode | Correct boots | Search median (s) | Launch through poweroff median (s) | Median peak QEMU RSS (MiB) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | TCG | 5/5 | 1.592769 | 3.999 | 363.6 |
| 1 | Hybrid | 4/5 | 0.225173 | 1.630 | 462.4 |
| 2 | TCG | 5/5 | 1.620056 | 3.988 | 364.2 |
| 2 | Hybrid | 5/5 | 0.229451 | 1.639 | 465.0 |

The ratios of successful-run medians were 7.07× and 7.06× for the
search, and 2.45× and 2.43× including boot and poweroff. The one-worker
Hybrid trial in pair 3 reported a monitor fault after the second vCPU
joined, before the workload began. The runner cancelled it at the
cleanup reserve and verified process exit at 13.016 seconds. The table
excludes this failure from timing and RSS medians. All 20 attempts
finished cleanup inside the 15-second wall limit.

| Workers and mode | Host seconds between workload markers, in trial order |
| --- | --- |
| 1 TCG | 1.586697, 1.592769, 1.624337, 1.580893, 1.625097 |
| 1 Hybrid | 0.227808, 0.224790, fault, 0.225556, 0.224348 |
| 2 TCG | 1.632780, 1.597349, 1.638699, 1.600742, 1.620056 |
| 2 Hybrid | 0.229451, 0.230312, 0.241163, 0.229336, 0.227623 |

### Method

- Two vCPUs, 4096 MiB, q35 with vmport off, Nehalem, multithreaded TCG,
  128 MiB translation cache, virtio-balloon free-page reporting and
  deflate-on-OOM. No networking, persistent disk or graphics.
- Debian installer kernel `6.12.117+deb13-amd64`, verified against the
  distribution SHA-256 list. Kernel digest
  `14159c607ad9762133db41e479dafecde1d6a5fe715a8d65d292a3262e4b6bed`.
  A minimal newc initramfs contained a static x86_64 Linux C program
  compiled with Zig 0.17.1 using `-target x86_64-linux-musl -static -O2`.
- Each worker independently enumerated all 14-queens placements by
  recursive bitmask search. Each row took the lowest free bit, marked
  the column, shifted the diagonal masks and recursed, without symmetry
  reduction. One worker returned 365,596 solutions. Two workers returned
  731,192 total. Both modes had to match these counts and power off.
- The host measured monotonic time between guest serial lines before
  worker creation and after the last result. Each Hybrid success also
  required the QEMU engine takeover and second-vCPU join messages.
  TCG ran first on odd pairs and second on even pairs. RSS came from
  macOS process samples at intervals of up to approximately 35 ms.
- A separate smoke check launched both commands produced by Conjet's
  Swift selector on Gemma, including the QMP probe for Hybrid. Both
  completed the two-worker search with the expected count. The regular
  command selected the existing Darwin build. Those two launches used
  different binaries and are excluded from the matched comparison.

## Earlier upstream free-page reporting

A separate boot per mode used the same resources, kernel and Nehalem
CPU model. The init process loaded the matching Debian virtio-balloon
module, verified driver binding, wrote to every 4 KiB page of a 384 MiB
anonymous mapping and released it with `munmap`. It left the guest idle
for 4.5 seconds. Each value is one host RSS sample in MiB.

| Build and mode | Ready | Touched | Released | +1.5 s | +4.5 s | Total case (s) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Conjet Darwin 11.2.0, TCG | 348.6 | 732.1 | 732.6 | 476.9 | 349.0 | 7.807 |
| Upstream patched QEMU, TCG | 361.4 | 747.3 | 747.8 | 747.9 | 748.0 | 7.806 |
| Upstream patched QEMU, Hybrid | 467.9 | 855.8 | 856.1 | 856.3 | 856.4 | 6.666 |

Only the Darwin build returned to baseline during this observation.
The [Conjet patch](../../Formula/conjet-qemu.rb) replaces private TCG
RAM mappings. The [Hybrid engine](https://github.com/nfzerox/VirtualIntelMacOnAppleSilicon/blob/0c29f1f0fcaff59fdb6721f7ffa8b4a8c8decb65/Source/HybridHypervisor/Sources/Engine/Engine.swift)
maps guest RAM into Hypervisor.framework. Conjet now declines the
unmodified upstream build at preflight.

## Scope

The local CLI and daemon checks used isolated Lima and Docker fixtures
for handoff, old and broken binaries, in-process TCG fallback, monitor
faults and failed memory remapping. The full-guest results above used
real Ubuntu, Lima, Docker and QEMU. The earlier diskless memory runs
used the original reporting order. Earlier
[Compose measurements](qemu-x86_64.md) used different resources.
