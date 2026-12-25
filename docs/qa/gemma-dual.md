# Gemma release check, 25 December 2026

This is a shortened check of Hybrid AMD64 and native ARM64. It does
not certify 202 boots or all 30 FrontierOR inputs on either build.
Both profiles used two vCPUs, a 4 GiB memory ceiling, and separate
16 GiB sparse disks on the same M3 Ultra. The profiles ran one at a
time with isolated Docker endpoints. Neither disk was reset between
its tests.

## Results

| Main checks | Hybrid | Native ARM64 |
| --- | ---: | ---: |
| Clean boots and shutdowns | 6/6 | 6/6 |
| Direct restarts within those boots | 3 | 4 |
| Valid solutions | 12/12 | 6/6 |
| Memory releases meeting the RSS threshold | 39/39 | 39/39 |
| Smallest RSS drop | 350.00 MiB | 347.36 MiB |
| HTTP data checks during release tests | 88/88 | 88/88 |
| Forced stops of checked workloads | 0 | 0 |
| Compose stop modes with verified SIGTERM | 3/3 | 3/3 |

The [boot ledger](gemma-dual-boots.csv) includes the disk inode,
boot ID, data digest and shutdown evidence. Hybrid used physical
boots 84–89 after development trials. A separate cache check on boot
90 verified all earlier shutdown markers and the saved data. All 90
Docker journals recorded a completed shutdown without a forced stop.
The extra check passed two more RSS releases and six HTTP reads.
Native checked a stopped container's writable layer, an automatically
restarted service, an ordinary service, four image references and
a named volume. The final read-only volume checks verified six
shutdown records per service.

**One setup attempt failed.** The native cold build completed, but the
host had less than the [4 GiB image publication reserve](../../guest/launch-service/src/oci/packed.rs).
After the Hybrid disk audit, removing only that temporary disk restored
space. The build passed on the original native disk. The
[case log](gemma-dual-cases.csv) includes the import failure, the Node probe
and the extra cache check. Each supervised case had a 600 s wall limit
including cleanup.

## Performance

These are observations on one machine. The [earlier Hybrid results](qemu-hybrid-4-cache.md)
used 37 workload boots and three build sequences. The
[earlier native run](qemu-hybrid-4-cache-arm64.md) used 13 boots
and one build sequence. The new main results use six boots and one
[build sequence](gemma-dual-builds.csv) per backend. The different
workload mixes and short samples limit comparisons.

| Measurement | Earlier Hybrid | Hybrid | Earlier ARM64 | ARM64 |
| --- | ---: | ---: | ---: | ---: |
| Start to Docker, median | 23.197 s | 23.003 s | 1.695 s | 1.805 s |
| Restart to Docker, median | 27.065 s | 26.584 s | 3.434 s | 3.617 s |
| Host RSS at Docker readiness, median | 2,371.61 MiB | 2,347.41 MiB | 433.98 MiB | 425.29 MiB |
| Cold Compose | 41.593 s | 43.807 s | 23.043 s | 15.752 s |
| First warm Compose | 1.508 s | 1.629 s | 1.923 s | 1.672 s |
| Cache hit after restart | 2.252 s | 2.185 s | 2.502 s | 1.984 s |
| Solver time on cases 10 through 15 | 113.172 s | 113.465 s | 86.776 s | 86.853 s |

Hybrid's single cold and first warm builds took 5.3% and 8.0% longer
than the earlier medians. In the follow-up, 12 same-tag cache hits
after one warmup had a median of **0.760 s** versus 0.926 s over 48
earlier hits. Both installation and compilation were cached. This
does not establish parity on every build path.

A [short same-disk timing check](gemma-dual-boot-comparison.csv)
held the CLI and daemon fixed and switched the ARM64 host and guest
between the candidate and commit `8c83bf3` in candidate, reference,
reference, candidate order. Each pair comprised one start and one
restart. Candidate medians were 2.247 s and 3.566 s, respectively
32 ms and 75 ms slower than the reference. Median ready RSS was
397.64 versus 398.56 MiB. The durations overlap and two pairs per
version cannot resolve a small regression. A preliminary driver check
incorrectly expected no active containers after stopping the services.
The managed BuildKit worker was running. All eight measured boots
had exactly that worker active. The checks verified the three stopped
container identities, images, volume and both shutdown histories.

For the fixed-work CPU check, median times with one and two workers
were 191.12 and 194.21 ms on Hybrid. The earlier workload medians
were 189.83 and 193.91 ms. ARM64 recorded 127.45 and 132.40 ms.
On the same native disk before the Node change, a two-boot pilot
recorded 141.39 and 141.77 ms. Each boot tests both worker counts
four times. The pilot used an earlier Swift build.

[Solver results](gemma-dual-solvers.csv) retain the original SHA-256
identifiers, 60-second budgets, objectives and validation outcomes.
Both backends ran cases 10 through 15 before sustained memory pressure.
Hybrid case 13 scored 852 versus 848 previously, where lower is better.
ARM64 case 13 improved from 857 to 856. Hybrid also ran three fresh
containers solving cases 13 and 14. Their medians were 852 and 311,
versus 857.5 and 301 in
the earlier twelve repeats. Score variability remains visible.

## Memory and shutdown

The [release samples](gemma-dual-memory.csv) record host RSS before
and after unmapping 384 MiB. Every page was checked for zero fill
and written at 4 KiB intervals. A separate 48 MiB live mapping had
to retain its contents while an HTTP service returned the expected
bytes. The test required a drop of at least 345.6 MiB at the
4.5 s sample, taken before 5 s.
Concurrent returns can increase the observed drop. The sustained
tests after the solvers lasted 160.42 s on Hybrid and 152.975 s
on ARM64. Neither used cache eviction or balloon inflation.

The first test driver failed to export a journal on boot 31. Boot 32
verified the previous write, the real shutdown marker and all 31
journals before testing continued. On the earlier Hybrid code, two releases on boot 75 returned only
338.672 and 337.281 MiB. The guest had freed approximately 384 MiB
on each. Larger anonymous pages caused more misses. A two-second
delay alone still yielded 341.406 MiB in one trial. The
[updated check](../../Sources/ConjetVZ/HybridExitReclaim.swift) lets
large exits settle for one Linux reporting interval. If the same node
remains fragmented with at least 32 MiB below the reporting order,
Linux can compact it once more within the same request. A successful Pulse event records a request, which can include two passes.

The [native adapter](../engineering/docker-native-adapter.md#managed-native-container-lifecycle)
keeps the application at PID 1. The original Node 25.9.0 server
received SIGTERM but remained alive until exit 137 after 10.199 s.
[Node's default handler](https://github.com/nodejs/node/blob/v25.9.0/src/node.cc)
re-raises the signal after resetting its disposition, which interacts
with [Linux namespace init rules](https://man7.org/linux/man-pages/man7/pid_namespaces.7.html).
With the narrowly scoped preload the same [stock server](gemma-dual-web.csv)
exited 143 in 0.050 s on the isolated network and 0.083 s on the
default network. The [custom listener](gemma-dual-signals.csv) wrote
its asynchronous marker as PID 1 and returned its own exit code 42.
An exit of 143 confirms termination without SIGKILL. Apps that require
cleanup must still register their own handlers.

Additional ARM64 checks confirmed loopback with no external network,
restart policies, explicit init, a 38 s attached command and a 37 s
gap between stdin writes with following logs and exit 33. These
checks preceded the Node-only adapter change.

## Binaries

The machine tests used SwiftPM debug CLI and daemon tools with release
guest and engine binaries. Swift's release configuration compiled
separately. This check did not install, sign for distribution or publish
a release.

| Component | SHA-256 |
| --- | --- |
| Swift CLI | `a7401c9f012f289111df365550e396369d29c4f9288cac032ec1be6a59ff9a35` |
| Swift daemon | `dbbcae3a0cd8a34397a12cdc7c72b117fc015d13c442cc5f118c57e18ba4a78a` |
| Hybrid emulator | `1ec8c3f27899390e41e86cd2a33737dc8ca4ff974d4aad9b8b727697801786a5` |
| Jetstream | `0c35454099c427d7c0b159d104f8a18764557759643c7bc978fdd1f132102e35` |
| ARM64 launch service | `af905f4c4d6c783852e8809f0513361d05fe456f9cb8ee59f1ec29a2aa014938` |
