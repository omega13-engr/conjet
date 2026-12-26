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
| Buildx smoke build and cached repeat | Pass | Pass |

The separate file I/O fixtures were on an external SSD with Removable
Mounts enabled. Both profiles retained an empty explicit share list.
A fifth concurrent AMD64 bind used the management stream after all four
virtio channels were in use. All five returned the expected file content.
The read-only edit check changed a file without changing its length,
then replaced the file by rename. Both changes had to be visible on the
next open.

## Measurements

Each engine used the same persistent test disk across versions with the
image already present. Version 3.2.17 had a preconfigured read-only share
for the migrations directory. Version 3.2.18 had zero configured shares.
The 3.2.17 baseline was recorded on the installed app. The candidate used debug
Swift tools, an optimized Rust runtime and the packaged Go helpers.

Each version booted three times per engine for this comparison. Boot
ends at `conjet start --wait docker`. After an unmounted control run,
each mounted `docker run --rm` computed the SHA-256 sums of the 25 files.
The first mount is the median of three first runs. Repeated runs are
medians of 15 samples each, five per boot. All times are seconds.

| Engine | Version | Boot | Unmounted | First mount | Repeated mount | 1,500 file checks |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ARM64 | 3.2.17 | 1.381 | 0.0319 | 0.0851 | 0.0764 | 2.348 |
| ARM64 | 3.2.18 | 1.396 | 0.0313 | 0.0810 | 0.0778 | 1.968 |
| AMD64 | 3.2.17 | 8.618 | 1.8271 | 2.0608 | 2.1390 | 3.191 |
| AMD64 | 3.2.18 | 8.768 | 1.9519 | 2.8940 | 2.1362 | 3.983 |

The median repeated ARM64 job changed by +1.4 ms and the AMD64 job by
−2.8 ms. The first AMD64 mounted job took an extra 833 ms, and its
unmounted control took an extra 125 ms. Boot changed by +15 ms on ARM64
and +150 ms on AMD64. With one connection per boot and 30 timed requests,
the median of the three Docker `/_ping` medians changed from 0.047 to
0.049 ms on ARM64 and from 2.228 to 3.007 ms on AMD64.
The repeated AMD64 file check still took 792 ms longer (+24.8%).

The first AMD64 automatic mount installs a checksum-verified relay in
guest tmpfs and starts its first channel. Profiles that never use an
automatic bind skip that work. In two earlier trials, starting the helper
at Docker readiness reduced first-mount time to 2.36 s. Boots took 8.81
and 8.88 s, and the first unmounted command took 2.56–2.58 s. The candidate
keeps setup on demand to avoid extra work for profiles without binds.

The repeated file-read check runs inside an already started container.
It verifies all 25 files 60 times using `sha256sum -c` (1,500 comparisons).
Each sample includes one `docker exec` and the initial digest list.
The table reports one sample per ARM64 version and a median of three
samples per AMD64 version.

Read-only QEMU directory mounts keep Linux page-cache contents on reopen
only when the host revalidates the file and sees the same file version.
The [Linux FUSE open flags](https://github.com/torvalds/linux/blob/v6.12/include/uapi/linux/fuse.h#L354-L360)
control page reuse and flushing. Single-file binds and writable mounts
keep their existing read behavior.

These are local measurements with a small sample. They do not establish
performance parity for other workloads, Hybrid, or another Mac.

## Validation coverage

The Swift suite recorded 510 passes and one opt-in live TCP test skipped.
All 228 Rust tests passed. The Go suite recorded 18 passes and one
pinned-CLI test skipped. The installed Docker CLI did not match that
fixture's required digest. The proxy package passed five runs with the
race detector. Go vet, the Linux AMD64 cross-build, Rust formatting
and Clippy completed. Clippy still reports existing warnings.
