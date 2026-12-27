# Automatic project bind validation

The 3.2.18 candidate was tested on a local Apple silicon MacBook with
isolated Conjet homes and Docker sockets. The macOS app was staged with
an ad hoc signature and verified with `codesign --verify --deep --strict`.
The Docker CLI and Compose plugin used the socket for each test profile.
The machines used two vCPUs, 4 GiB RAM and 16 GiB persistent disks.

## Compose and file access

On 3.2.17, running the PostgreSQL service from the root of chum-mem with
no approved folders reproduced `host bind source lies outside the configured root`
on Native Docker. In the candidate, Compose resolved the same mount from
the original Compose file.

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
| Buildx smoke build and cached repeat (earlier 3.2.18 build) | Pass | Pass |

The separate file I/O fixtures were on an external SSD with Removable
Mounts enabled. Both profiles retained an empty explicit share list.
A fifth concurrent AMD64 bind used the management stream after all four
virtio channels were in use. All five returned the expected file content.
The read-only edit check changed a file without changing its length,
then replaced the file by rename. Both changes had to be visible on the
next open.

## QEMU mount changes

Conjet checks `/_ping`, `/version` and `/info` in order. With private
virtio ports available, the proxy starts preparing one checksum-verified
relay in guest tmpfs after forwarding the first successful `GET /info`
response. Docker readiness does not wait for preparation.

Preparation supplies no client descriptor, host source or mount ID.
The worker confirms that it found the port before accepting a lease.
It opens the port only after authorization. If a mount arrives before
preparation starts, it sets up the worker on demand. A mount during
preparation waits with cancellation. Early setup has a five-second deadline
and an authorized request can retry a failed setup. An unused worker
retires after one minute. After a lease ends the idle limit is ten
seconds. No worker is installed on the guest disk.

For read-only QEMU directory binds, Linux may reuse regular-file
attributes for 1 ms to avoid redundant metadata requests around a read.
Name and directory validity stay at zero. Each open revalidates the file
identity. Reusing guest pages requires an unchanged size, modification
time and change time. Writable binds, single-file binds and native ARM64
keep their prior behavior.

## Measurements on the MacBook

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
that trigger. The final trigger waits for Docker's last readiness response.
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

## Validation coverage

The Swift suite recorded 510 passes and one opt-in live TCP test skipped.
All 229 Rust tests passed. The Go suite recorded 22 passes and one
pinned-CLI test skipped because the installed Docker CLI did not match
the fixture's required digest. The proxy package passed five runs with
the race detector. Go vet, the Linux AMD64 cross-build, Rust formatting
and Clippy completed. Clippy still reports existing warnings.
