# Hybrid restarts on one persistent disk

On 24 December 2026, Gemma ran full x86_64 Ubuntu 24.04 guests through
Conjet and Lima 2.3.1. The M3 Ultra host ran macOS 26.5.1. Each guest
used two vCPUs, 4096 MiB of RAM and the **same 16 GiB sparse raw disk**.
Each case had a 600 s limit including startup and teardown. Guests ran
one at a time, with no host shares, isolated client configuration and a
private Docker socket.

## What survived

**All 31 transitions preserved the expected containers, images and volume.**
The 32 distinct boots comprised one initialization, 16 stop/start pairs
and 15 `conjet restart` operations. The original daemon ran boots 1–19.
The updated daemon ran boots 20–32, including the first start after the
binary change. It passed all 13 boots, 13 graceful VM power-offs, 30
FrontierOR cases, 30 repeated web launches and 51 memory releases. These
results cover this host and workload set.

The [boot ledger](qemu-hybrid-4-persistent.csv) records the disk inode,
filesystem UUID, Docker engine ID, unique Linux boot ID and the checksum
read on each boot. Every guest had to hand off both vCPUs to Hybrid, show
free-page reporting, pass the Docker checks, unmount filesystems and
power off through QMP. The shutdown path flushes translations before
returning to TCG. There were no forced VM terminations, recovery boots or disk replacements.

* A running HTTP service used `unless-stopped`. A second container used
  `restart=no` and had to stay exited. The checks compared container IDs,
  image IDs, restart policies, OOM flags, restart counts, a binary in the
  writable layer and a sentinel read from the stopped container.
* The checks pinned the pulled image by digest and verified a locally
  committed image. They checked the web image ID before any rebuild and
  on later boots. The final build used a separate image tag.
* A named volume and the active container's writable layer held matching
  append-only records. An independent host manifest supplied the expected
  SHA-256. The service had to return those bytes over loopback HTTP.
  Starting on boot 4, a separate container also wrote and synced a hash
  when it received SIGTERM. The next boot had to find that exact record.

All **29 data checkpoints** and **28 shutdown records** were read back.
Boots 4 and 7 ended before a new data checkpoint was written. The last boot
was a reader of the final checkpoint. No image pull, container recreation
or volume restore was used to repair a failed check.

### VM shutdown and container shutdown

Linux and QEMU shut down gracefully on all 32 boots. Docker recorded a
10 s SIGTERM timeout for the original Python HTTP server running as PID 1
on each of the first 29 shutdowns. Docker forced that process to exit.
The test server's data had already been synced. These runs establish
persistence of committed data, without guaranteeing the safety of
unsaved application buffers.

On boot 30 the test stopped that server with SIGINT and kept its
container for subsequent readback. A new container ran the same server
with Docker's `--init` flag. Both subsequent restarts preserved the
two deliberately stopped containers and restored both active services.
The journal recorded **zero forced exits on both control transitions**.
Median time from stop or restart request to QEMU exit was 14.44 s on
the candidate with the original server, and 5.03 s across the last
three shutdowns. The last guest's journal was not inspected after its
final power-off. No changes were made to users' restart policies.

The [follow-up qualification](qemu-hybrid-4-signal.md) tests the fix on
an existing container created without `--init` and compares repeated
solver runs on one disk. The measurements above predate that change.

## Memory under load

The baseline passed the sustained service test, yet missed the threshold
after four solver groups. In one series the guest returned roughly
384 MiB to its free lists while host QEMU RSS dropped only 268–318 MiB.
The [memory measurements](qemu-hybrid-4-persistent-memory.csv) use a
384 MiB anonymous mapping, a live 48 MiB pattern and a 345.6 MiB minimum
RSS drop after 4.5 seconds. Every 4 KiB page was checked for zero-fill,
written and read back. Measurements include other guest activity, so RSS
can fall by more than the allocation.

| Check | Original daemon | Candidate |
| --- | ---: | ---: |
| Releases immediately after the five solver groups | 1/13 | 15/15 |
| Minimum post-solver RSS drop | 198.97 MiB | 371.30 MiB |
| Sustained service | 151.20 s | 154.45 s |
| Releases during sustained load | 25/25 | 25/25 |
| HTTP checks during sustained load | 52/52 | 52/52 |
| Minimum sustained RSS drop | 372.38 MiB | 373.33 MiB |
| Releases after Compose builds | 4/4 | 4/4 |
| All candidate releases, including launches and shutdown controls | — | 51/51 |

The candidate passed all 128 HTTP checks during the allocation tests.
Its median RSS drop was 379.47 MiB. Median QEMU RSS at Docker readiness
was 2,467.16 MiB, compared with 2,443.17 MiB before the change. Peak
observations were 4,402.91 and 4,586.55 MiB respectively.

The original run sampled one release after cases 1–9 and three after each
other group. The candidate sampled three after every group. For the
four groups with three measurements on both builds, the result changed
from **0/12 to 12/12**. QEMU logged a successful page return on every
boot, which alone did not establish that large releases would succeed.

Smaller page reports, alternative huge-page sizes and more aggressive
automatic compaction failed to recover enough RSS consistently. A single
manual compaction after cases 27–30 yielded drops of 459.16, 382.12 and
382.14 MiB. A second trial with the highest automatic compaction setting
returned only 228–265 MiB until a manual request. See the
[diagnostic measurements](qemu-hybrid-4-persistent-probes.csv). These
additional probes are separate from the default and candidate checks.
In that file, `128` and `16` are transparent huge-page sizes in KiB,
`huge` enables the guest's default huge-page size, `compact` requests
one compaction and `proactive` raises automatic compaction after that
manual request.

The candidate uses the [existing Docker event stream](../../Sources/ConjetDaemon/main.swift)
to request a [bounded check](../../Sources/ConjetVZ/HybridExitReclaim.swift)
after a container exits. Each solver group produced exactly one successful
compaction event. It makes no change to the solver container, boot script,
QEMU binary or Linux's compaction policy. The guest may still retain file
cache. Workloads that stay in one long-running process do not generate
a container exit. [Linux compaction](https://docs.kernel.org/6.8/admin-guide/sysctl/vm.html#compact-memory)
can move live pages, so latency for unrelated concurrent work remains
unmeasured.

## Performance

| Median | Original daemon | Candidate |
| --- | ---: | ---: |
| Reuse disk, start to Docker | 39.63 s (10) | 27.64 s (6) |
| Full restart to Docker, original service | 54.76 s (8) | 43.00 s (5) |
| Full restart to Docker, service with init | — | 32.37 s (2) |
| One-worker fixed CPU search | 185.86 ms | 178.29 ms |
| Two-worker fixed CPU search | 188.98 ms | 181.62 ms |

The first boot took 56.32 s and is excluded from the reuse medians.
All seven candidate restarts together had a median of 41.89 s. Start
and restart use host time through `--wait docker`. The fixed 14-queens
search ran inside the persistent AMD64 container, with four repetitions
per worker count on 18 original and 13 candidate boots. The guest measured
the search and verified 365,596 and 731,192 solutions respectively.
The two versions ran sequentially. Cache state and changing host load
limit the comparison.

| Compose and HTTP checks | Original daemon | Candidate |
| --- | ---: | ---: |
| First build on this disk / rebuild with `--no-cache` | 109.238 s | 60.643 s |
| Immediate warm build | 2.058 s | 1.471 s |
| Cached build after restart | 3.369 s | 2.612 s |
| First verified HTTP response after restart | 2.551 s | 1.638 s |

Both used the same archived web project at commit
`44f433722aa4f055055c0e72806326ee4163ce27` and the same Node base digest.
The candidate retained the base layers on disk, so these first-build
numbers are not a controlled cold comparison. All 30 [repeated starts](qemu-hybrid-4-persistent-starts.csv) (series `v`)
on the candidate succeeded, 15 on each side of a restart. Median time
to detached return was 0.598 s and to the expected page title was
1.487 s. Both sets of 15 exits produced zero compactions.

The [FrontierOR table](qemu-hybrid-4-persistent-solvers.csv) contains the
same 30 practice 018 rows, archive, validator, source and input digests as
the [earlier qualification](qemu-hybrid.md#frontieror). All 30 results
were valid on each persistent run, each with a 60 s budget. Earlier
fresh-disk Hybrid and TCG columns are historical comparisons.

| Solver metric | Result |
| --- | ---: |
| Fresh-disk Hybrid 4, earlier run | 331.492 s |
| Persistent disk, original daemon | 323.273 s |
| Persistent disk, candidate | 330.862 s |
| TCG, earlier run | 849.545 s |
| Median paired TCG time divided by candidate time | 3.23× |

The candidate finished faster on 18 of 30 rows than the original
persistent run. The median paired ratio was 1.002×. Total time rose
2.35%, with cases 21 and 27 adding 17.28 s between them. The two
persistent runs tied on 28 objectives. Case 13 improved from 857 to 855,
and case 19 worsened from 1453 to 1593. Both are minimizations. Against
the TCG reference the candidate was faster on all 30 rows, improved 16
objectives and tied 14. The exit handler runs after solver completion.
One scored observation per row and fixed build order cannot establish causation
or rule out smaller regressions.

## Accounting and reproducibility

The first three boots created the fixture and tested Compose. Boot 4
restored all data, then the harness read a new service's readiness file
too early. No solver ran on that attempt. The check now waits for the
current boot ID. Boot 7 used the input manifest's shorter limits on
cases 13–15. The full group was rerun at 60 seconds per solver. Boot 16
tested a temporary automatic compaction setting. The ledger retains all
attempts and their original exit codes. A nonzero case exit covers the
whole case, including probes, even if the individual boot succeeded.

Seventeen supervised cases finished in at most 340.941 s each. All six
candidate cases passed on the first attempt. There were no case timeouts,
forced supervisor cleanups or leftover processes. The checks required a
successful Docker-ready wait and verified the effective engine on every
boot. The warmup, deliberately changed guest settings and earlier failures
remain in the raw results. The ledger repeats the case exit and wall time
for each boot belonging to that case.

The [guest configuration](../x86_64.md) describes the new exit checks.
The Swift regression command selected `HybridExitReclaimTests`,
`QEMULaunchTests`, `VirtualizationProbeTests`, the QEMU controller tests,
Docker events, Pulse, daemon protocol and daemon supervision. All 52
passed under a 15 s guard. The native SwiftPM build succeeded after the
default SwiftBuild test build failed to compile SwiftTerm's Metal shader.

The staged, ad-hoc signed Hybrid 4 emulator had SHA-256
`96b07645b113ea64625e4f279f740ebc273828c238752ac8f95d16dc82b38f87`.
The candidate daemon had SHA-256
`7f11ef9d42744111951a8faf43ae094e4fcc0ce7407d8ded6623f70cb4e1054b`.
The isolated VM and disk were retired after verification. The installed
Conjet application and its existing Docker state were outside this test.
