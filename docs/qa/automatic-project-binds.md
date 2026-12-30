# Automatic project bind validation

## Mac Studio comparison

We ran the bind checks on Gemma, an M3 Ultra Mac Studio. Each version
used the same build settings, two vCPUs, 4 GiB of memory and a 16 GiB
persistent disk. The staged apps passed `codesign --verify --deep --strict`.
We built the Swift tools in debug mode, the Rust VMM in release mode
and the Go helpers with the packaging script. The AMD64 engine used
Conjet QEMU with multithreaded TCG.

The reference is the 3.2.17 release source (`95c4a83`) with the migrations
folder explicitly shared read-only. Both 3.2.18 versions use automatic
binds and zero configured shares. Each engine reused a single benchmark
disk across all three builds, separate from the PostgreSQL checks.

### What changed

- The AMD64 proxy begins setup on the first connection to Lima's private
  Docker forward. The signed bundle supplies the executable. A private
  virtio port carries the bytes after a guest handshake. The management
  connection carries the expected length and SHA-256 digest. The guest
  publishes the helper in its private tmpfs only after verification.
- Preparation passes no host file, client descriptor or mount identifier.
  The proxy closes the upload connection before the port can carry a
  mount. Preparation has a five-second deadline. An authorized request
  can retry over the management connection. An unused worker expires
  after one minute or ten seconds after a lease ends.
- Both engines buffer short FUSE requests and avoid redundant descriptor
  operations. ARM64 teardown waits for a completion signal and joins the
  worker to check the guest acknowledgement.
- For read-only directory mounts, both engines revalidate each regular
  file on open. Guest page reuse requires an unchanged file identity,
  size, modification time and change time. Regular-file attributes can
  be reused for 1 ms. Names and directory attributes have zero validity.
  Writable and single-file mounts are excluded from this optimization.

### Timings

We ran three full rounds in rotating order. Three additional rounds in
reverse order measured boot and the immediate command only.
Boot ends at `conjet start --wait docker`. The very next command ran
`docker run --rm` with the read-only migrations mount and computed all
25 checksums. We verified these against the Mac. Total time was measured
from launch through that command. It includes Docker create, start,
file reads and removal. It is measured independently of the column medians.

After a separate warm-up job, we measured five more complete mounted
jobs per AMD64 boot and twelve per ARM64 boot. The final column measures
one `docker exec` computing the initial digests and checking the 25
files 60 times in a running container. All times are medians in seconds.

| Engine | Build | Boot | First mounted job | Total | Repeated job | 1,500 checks |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| AMD64 | 3.2.17 configured | 7.0105 | 2.5141 | 9.5245 | 1.8683 | 3.142 |
| AMD64 | 2e028da automatic | 7.0515 | 2.87305 | 9.9255 | 1.7590 | 1.705 |
| AMD64 | Candidate automatic | 7.0225 | 2.4861 | 9.5720 | 1.5403 | 1.559 |
| ARM64 | 3.2.17 configured | 1.1880 | 0.0798 | 1.2725 | 0.0666 | 1.906 |
| ARM64 | 2e028da automatic | 1.2095 | 0.07905 | 1.2815 | 0.0722 | 2.216 |
| ARM64 | Candidate automatic | 1.2075 | 0.0624 | 1.2590 | 0.04845 | 0.830 |

Relative to `2e028da`, the candidate reduced the median AMD64 launch
through first job by 353.5 ms. Repeated jobs took 12.4% less time on
AMD64 and 32.9% less on ARM64. File checks took 8.6% and 62.5% less
time, respectively. Median boot fell by 29 ms and 2 ms.

Against 3.2.17, the AMD64 first job took 28 ms less and total time
took 47.5 ms more. The candidate finished sooner in five of the six
paired rounds. Median boot took 12 ms more on AMD64 and 19.5 ms more
on ARM64. Gemma was in use during testing. AMD64 candidate boot times
ranged from 6.232 to 7.773 s. The historical 809 ms gap was measured
on a different Mac. These samples cannot establish zero overhead or
predict a MacBook result.

### Same-build controls

We also compared automatic binds and a preconfigured read-only share
using the same candidate, CLI, disk and migration contents. A positive
paired difference means the automatic path took longer. Each pair ran
in adjacent slots, with the order balanced across eight pairs. The
last column is the median of the eight individual differences. The
first two columns are medians of the raw durations.

| Check | Configured (s) | Automatic (s) | Paired difference (ms) |
| --- | ---: | ---: | ---: |
| AMD64 boot | 5.965 | 6.1535 | −27.5 |
| AMD64 first job | 1.56415 | 1.9527 | +154.0 |
| AMD64 launch through first job | 7.545 | 8.092 | +139.5 |
| AMD64 repeated job, same VM | 1.52905 | 1.58055 | −71.2 |
| ARM64 repeated job, same VM | 0.0397 | 0.0410 | +0.9 |

For the cold checks we booted once per command. The first four pairs
had launch-through-completion medians of 7.545 s configured and 8.698 s
automatic. The second four measured 7.489 s and 7.545 s. We retained
both groups. A measurable first-job difference remains against an
explicit share on this build.

For the repeated jobs, both sources were present in the same running
VM. We warmed each once, alternated which path ran first in the pair
and checked all 25 hashes on every run. The AMD64 raw and paired
medians differ in direction. These samples do not establish an advantage
over preconfigured mounts within the same build.

## Compose and file access

On Gemma we used a private copy of the chum-mem Compose file and its
25 migration scripts with the original file modes. The first ARM64
attempt used owner-only copies and exited during initialization. We
restored the source modes in the copy and used a fresh project and
database volume for the checks below. The private parent directory
remained accessible only to the test user.

```yaml
- ./infra/migrations:/docker-entrypoint-initdb.d:ro
```

The test used `docker-compose up -d --no-build --no-deps postgres` with a
separate project name, a private database volume, a temporary password and
published ports disabled. The test left chum-mem and personal profiles unchanged.
The service used `pgvector/pgvector:pg18`. The API, web and worker services
were outside this check.

| Check | ARM64 Native Docker | AMD64 Conjet QEMU TCG |
| --- | --- | --- |
| Fresh PostgreSQL initialization with default mount settings | Healthy | Healthy |
| SQL files matching host SHA-256 | 25/25 | 25/25 |
| Profile stop, boot and explicit container start on the same disk | Healthy, 25/25 | Healthy, 25/25 |
| Inspect reports the Mac source, correct destination and read-only mode | Pass | Pass |
| New mounts with unchanged daemon and Docker socket identities | Pass | Pass |
| Live host edits, file replacement, writeback and 1 MiB + 17 byte copy | Pass | Pass |
| Write to read-only bind, symlink and sibling with fabricated labels | Denied | Denied |

Both profiles retained an empty explicit share list. PostgreSQL first
reported healthy 3.084 s (ARM64) and 17.657 s (AMD64) after profile
launch. After restarting the VM and starting the same container, those
times were 2.990 s and 10.842 s. We compared container IDs and volume
names across the restart.

A fifth concurrent AMD64 bind used the management stream after all four
virtio channels were in use. All five returned the expected file content.
The read-only edit check changed a file while preserving its length and
modification time, then replaced it by rename. Both changes were visible
on the next open.

## Mac Studio validation coverage

The Swift suite had 510 passes and one opt-in live TCP check skipped.
We used a temporary copy of XCTest with the Mac Studio's Command Line
Tools and captured 15 QA screenshots. All 230 Rust tests passed.
The Go suite had 23 passes and one skip because the installed Docker
CLI differed from the pinned fixture. The project proxy also passed
five runs with the race detector. Go vet, Linux AMD64 cross-compilation,
format checks and Clippy completed. Clippy reported existing warnings.

## Historical MacBook comparison at 2e028da

All timings are medians in seconds. Each engine reused its persistent
benchmark disk with the image already present. Boot ends at
`conjet start --wait docker`. The installed 3.2.17 app had a preconfigured
read-only share. The 3.2.18 candidates had zero configured shares. The
staged apps used debug Swift tools, optimized Rust and packaged Go helpers.

### First mount after an unmounted control

The [earlier 3.2.18 build](https://github.com/omega13-engr/conjet/commit/40416076fc67bf51e74d3836cfcb2abe4308434d)
recorded an 833 ms AMD64 first-job gap and a 24.8% file-check slowdown
against 3.2.17. This comparison repeats that workload. Each version
booted three times per engine. After checking the engine and timing
Docker pings we ran one unmounted job and five repeats, then one
mounted job and five repeats. Each mounted `docker run --rm` computed
the SHA-256 sums of all 25 files. Repeated jobs are medians of 15
samples per row.

The file-check column times one `docker exec` in a running container,
including the initial digest list and 60 passes of `sha256sum -c` over
the 25 files. The table uses three samples for each version and engine.

| Engine | Version | Boot | Unmounted | First mounted job | Repeated job | 1,500 checks |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ARM64 | 3.2.17 | 1.351 | 0.0399 | 0.0974 | 0.0764 | 2.311 |
| ARM64 | Candidate | 1.328 | 0.0409 | 0.0906 | 0.0827 | 2.195 |
| AMD64 | 3.2.17 | 8.548 | 2.3841 | 2.2219 | 2.0864 | 3.680 |
| AMD64 | Candidate | 8.716 | 2.7733 | 2.1121 | 2.1371 | 2.988 |

In this series, the AMD64 first mounted job took 4.9% less time than
on 3.2.17 and the file checks took 18.8% less time. Boot took 168 ms
longer and repeated mounted jobs took 50.7 ms longer. On ARM64 the first
mounted job took 6.8 ms less and repeated jobs took 6.3 ms longer.

### Mount as the first command after boot

This separate test ran the mounted command immediately after startup,
without an intervening Docker command. The client verified the checksums
against the Mac. The last column uses measured end-to-end times.
The first two rows use three boots each. The earlier automatic
implementation used five boots.

| AMD64 QEMU TCG | Boot | First command | Boot through completion |
| --- | ---: | ---: | ---: |
| 3.2.17 configured | 8.936 | 2.3420 | 11.281 |
| Updated automatic | 8.472 | 3.4179 | 12.090 |
| Earlier automatic (4041607) | 8.803 | 3.6428 | 12.448 |

Across the two three-boot series, the median of all six AMD64 boots
was 8.820 s on 3.2.17 and 8.674 s on the candidate. The groups moved
in opposite directions. A command issued immediately can still wait for
the helper. The test includes authorization, Docker create, start, file
reads and exit. This measures the complete job. The candidate took
809 ms longer from launch through completion than 3.2.17.

### ARM64 comparison with automatic mounts

Only the AMD64 bridge prepares a worker. We also interleaved three boots
per build on the same native disk to check for ARM64 effects from the
shared file server. Both builds here use automatic binds.

| ARM64 Native Docker | Boot | First mounted job | Repeated job | 1,500 checks |
| --- | ---: | ---: | ---: | ---: |
| 4041607 | 1.319 | 0.0846 | 0.0797 | 2.463 |
| Updated file server | 1.315 | 0.0857 | 0.0817 | 2.439 |

### Load and design checks

The comparison ran on a working MacBook. Load varied across boots.
For example, during concurrent compilation one experimental build
took 22.006 s to boot and 5.7853 s to run an unmounted job. The version
comparisons above use separate boot series. The ARM64 benchmarks
used the same CLI, daemon and Rust binary as the final build. These
measurements do not establish parity for all workloads, Hybrid or
other Macs.

An experiment started the helper as soon as Lima accepted a connection.
A trace showed a 59 ms mount step compared with 620 ms before optimization.
In five complete runs, median boot rose from 8.803 s to 9.537 s. We dropped
that trigger. Revision `2e028da` waited for Docker's last readiness response.
The Mac Studio candidate changes both the trigger and the transport.
One timing attempt in the experiment passed the immediate command but
encountered a container name left over from a prior run. The retry used
a unique fixture name and checked removal.

To compare the file paths under the same load, a separate test of the
updated file server mounted identical copies of the migrations from an
external SSD in one container. Four 1,500-check samples per mode
alternated against the same verified digest list. On AMD64 the median
was 3.535 s with a configured share and 2.756 s with an automatic mount.
On ARM64 the corresponding times were 2.581 s and 2.500 s. This test ran
before the final change to the AMD64 setup trigger.

### Validation at 2e028da

The earlier 3.2.18 checks included a Buildx smoke build and a cached
repeat on both engines. These were outside the Mac Studio mount checks.
The Swift suite recorded 510 passes and one opt-in live TCP test skipped.
All 229 Rust tests passed. The Go suite recorded 22 passes and one
pinned-CLI test skipped because the installed Docker CLI did not match
the fixture's required digest. The proxy package passed five runs with
the race detector. Go vet, the Linux AMD64 cross-build, Rust formatting
and Clippy completed. Clippy still reports existing warnings.
