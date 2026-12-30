# AMD64 memory and mounted containers in 3.2.19

## Gemma setup

Gemma is a Mac Studio with a 32-core M3 Ultra running macOS 26.5.1.
We compared the Homebrew 3.2.18 installation with release builds of
the 3.2.19 CLI and daemon. The candidate used an ad hoc signed test
bundle with existing Core images, the native VMM and matching Go helpers.
It covered native ARM64 and direct-boot AMD64 on Conjet QEMU 11.2.0 TCG.
Hybrid and stock QEMU have separate launch tests.

Each VM had two vCPUs, 4 GiB of RAM, a 16 GiB disk and zero configured
shares. We restored each archived disk once and used the same file across
both versions, including restarts. The archives matched the inputs to the
3.2.18 Homebrew check. The previous disposable working copies had already
been removed. Each run checked the device, inode and length. The archived
container, named volume and Python and Node image IDs survived. All cases
ran under a ten-minute deadline including teardown.

## What changed

In a diagnostic build the bind grant took milliseconds while Docker
create and start took hundreds of milliseconds or more. Unmounted jobs
also stalled. Comparing translation cache sizes on the same disk showed
a large improvement at 192 MiB. The 160 MiB run still had slow starts
and 256 MiB used more host memory with similar repeated-job times.
The 192 MiB setting applies to multithreaded Conjet TCG. It allows up to
64 MiB of additional translated code on the host. The bind permissions,
data transport and ARM64 path are unchanged.

On the installed TCG guest, the per-CPU page list fraction was 0 and the
reporting order was 9. The candidate set them to 512 and 2 on the 4 GiB
guest after Docker became ready. The guest could then report free blocks
as small as 16 KiB to the host. The 150 ms reporting delay stayed the
same. These changes expire on shutdown. The daemon skips custom guest
values and uses the existing monitor queue to drain work on stop.

## Memory under load

A persistent service kept 48 MiB of state while repeatedly touching and
releasing 384 MiB over at least 150 seconds. We sampled the host VM
process RSS before release and about 4.5 seconds after acknowledgement.
A pass required a drop of at least 345.6 MiB within five seconds with
the same service and marker. No manual cache eviction or balloon
adjustment was used. The figures include other VM activity, so a drop
can exceed the allocation size.

| Engine | Release | Cycles passing | Median drop | Median RSS after release |
| --- | --- | ---: | ---: | ---: |
| AMD64 | 3.2.18 | 1/14 | 276.3 MiB | 919.2 MiB |
| AMD64 | 3.2.19 | 14/14 | 392.8 MiB | 842.9 MiB |
| AMD64 | 3.2.19 after restarts | 15/15 | 392.6 MiB | 852.8 MiB |
| ARM64 | 3.2.18 | 31/31 | 377.8 MiB | 469.3 MiB |
| ARM64 | 3.2.19 | 30/30 | 384.6 MiB | 473.1 MiB |
| ARM64 | 3.2.19 after restarts | 31/31 | 384.4 MiB | 450.5 MiB |

In the first comparison AMD64 RSS before allocation increased from
811.4 to 834.0 MiB. The median after release fell by 76.2 MiB.
The second run used the final build after a formatting and comment
change. It started at 846.0 MiB on AMD64. The two engines ran their
memory checks concurrently for part of the interval. Host build and test
work also overlapped some cycles.

## chum-mem Compose and persistence

We copied the project's Compose file and 25 SQL migrations, verified all
26 SHA-256 digests and ran only the PostgreSQL service with
`pgvector/pgvector:pg18`, no dependencies or published ports, an isolated
project and a disposable password. We excluded project environment files
and database data.

Both engines passed these checks on 3.2.19.

- The automatic bind at `/docker-entrypoint-initdb.d` was read-only.
  All 25 digests matched inside the container and writes failed.
- After restart the container, image, volume and committed test row
  matched. PostgreSQL accepted TCP connections, had 37 application
  tables plus the test table and contained both indexes from migration
  0025. Health status alone can precede the end of initialization.
- A live mount reflected a same-size edit with its timestamp preserved
  and an atomic replacement. A writable mount returned 1 MiB plus
  17 bytes intact. The daemon and Docker socket identities stayed fixed.
- Unrelated directories and symlink sources were denied. Five simultaneous
  mounts, including one file, worked.

## Paired timings

We alternated the release order between pairs. Only one test VM ran at
a time. We timed `conjet start --wait docker` and immediately ran a new
container with the 25 migrations mounted read-only. The first job
verified all checksums against the host. Three longer sessions per
release and engine added a warmup and five AMD64 or twelve ARM64 timed
`docker run --rm` jobs each. A running container checked the files 60
times, for 1,500 file checks per session. Each CPU worker verified all
365,596 solutions to the 14-queens problem. Values are medians.
Lower is faster.

| Check | Samples per version | AMD64 3.2.18 | AMD64 3.2.19 | ARM64 3.2.18 | ARM64 3.2.19 |
| --- | --- | ---: | ---: | ---: | ---: |
| Boot to Docker | 6 | 8.067 s | 8.063 s | 1.823 s | 1.863 s |
| First mounted job | 6 | 2,656.9 ms | 2,325.5 ms | 59.3 ms | 56.4 ms |
| Boot through first job | 6 | 10.783 s | 10.368 s | 1.886 s | 1.919 s |
| Repeated mounted job | 15 AMD64, 36 ARM64 | 1,848.9 ms | 908.8 ms | 54.0 ms | 52.7 ms |
| Mounted container create | 3 | 339 ms | 276 ms | 40 ms | 38 ms |
| Mounted container start | 3 | 1,084 ms | 413 ms | 37 ms | 33 ms |
| 1,500 file checks | 3 | 2.326 s | 2.254 s | 0.930 s | 0.928 s |
| 14 queens, one worker | 8 AMD64, 16 ARM64 | 627.0 ms | 613.3 ms | 140.6 ms | 140.7 ms |
| 14 queens, two workers | 8 AMD64, 16 ARM64 | 620.0 ms | 609.6 ms | 141.1 ms | 141.6 ms |

The first mounted job includes creation, startup, reads, exit and
removal. The separate create and start rows measure a container that
stays up for the read test. Median AMD64 RSS measured after the first
job rose from 714.1 to 766.9 MiB. That increase is separate from the
improvement in memory returned after large allocations.

### Dedicated reads

The first two AMD64 file checks favored 3.2.18 and the third favored
3.2.19. To separate read speed from the preceding container churn we
also booted directly into a mounted container. After one warmup per
session we timed five more passes of 1,500 checks, each using the
same running container. We reversed the order for the second pair.

Across the ten AMD64 passes per version, the pooled median rose from
2.249 s to 2.273 s (+1.0%). The individual session medians fell from
2.381 to 2.363 s and from 2.105 to 1.933 s. Total time for all ten
passes fell from 22.613 to 21.629 s. These measurements do not
establish a consistent read speed change.

On ARM64 the pooled median of the first ten passes increased 16.3%.
The two session pairs differed in direction, so we added six paired
sessions in alternating order. The additional 30 passes per version
had medians of 892.0 and 907.5 ms (+1.7%). Across all 40, the median
rose from 883.5 to 910.0 ms (+3.0%) and total time increased from
34.367 to 34.860 s (+1.4%). Five of eight session medians favored
3.2.18. The native VMM binaries had identical SHA-256 digests.
The variation leaves a small ARM64 read regression unresolved.

As a separate control, we built and staged both CLI and daemon versions
the same way and verified that the complete native VMM and helper
directories matched byte for byte. We alternated the order over six
more ARM64 pairs. The median of 30 timed passes per version increased
from 781.0 to 786.5 ms (+0.7%). Four of six session medians favored
3.2.19. Median boot changed from 1.818 to 1.806 s. An archive transfer
was active during this control. These samples are separate from the
Homebrew comparison.

### Boot variability and scope

The six mounted-job pairs above are the primary boot comparison.
Including the paired CPU and dedicated read sessions gives ten boots
per version on AMD64 and 18 on ARM64. AMD64 median boot increased
from 7.866 to 8.075 s (+2.7%) and total boot time increased 0.8%.
ARM64 median boot increased from 1.816 to 1.838 s (+1.2%) and total
boot time fell 0.2%. Host load varied. These samples establish faster
mounted AMD64 starts and more reliable memory return on this machine.
They do not rule out small changes in boot or read performance.

The Swift suite passed 508 tests with four opt-in tests skipped
(three graphical snapshots and a live TCP forwarder). The Go gateway
tests and vet passed. The modified Swift files introduced no new
formatting diagnostics. This was a headless runtime check with no
changed graphical surface.
