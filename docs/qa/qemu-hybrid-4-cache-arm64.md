# Native ARM64 follow-up on Gemma

On December 25, 2026 we ran Native Docker on Gemma after the
[202-boot AMD64 disk audit](qemu-hybrid-4-cache.md). The two runs
used separate profiles. **Native ARM64 kept its existing PID 1
default.** The results below include the failures in the original
configurations and results of diagnostic tests.

## What ran

This used the same debug Swift CLI and daemon as the final Hybrid
comparison, with a private copy of the signed Jetstream VMM and
ARM64 guest assets from Gemma's installed app. We checked the
emulator profile had stopped and the AMD64 disk's inode, size
and modification time stayed unchanged during each ARM64 case.
We left the installed runtime, normal Docker socket and startup
settings alone.

Each guest boot had two vCPUs, a 4 GiB ceiling, dynamic memory and
one 16 GiB sparse ARM64 volume disk. The Docker server reported
`linux/arm64`. We checked the image metadata, Linux machine type,
Node architecture, native backend, profile-specific VMM process
and memory-control socket. Each case had a 600 s wall-clock limit
including teardown.

| Component | SHA-256 |
| --- | --- |
| Conjet CLI | `140ef58197c239e5a17cceff97bc29dbd19c8a3c33de8c5da831eafbaed046ba` |
| Conjet daemon | `9c5a4cd14bd9f575198f86f27f3b0553c465bec0c645efe0f3f640a240a3bf0a` |
| Native VMM | `4af4da17ae6e7fb306e9e025f48a7b487b5ca043fd1d4e637263a26f451d76b2` |
| ARM64 kernel | `07afcf622f6389423b6190c76ea68b217de637dd8ad08b3d5625cff16dc6d022` |

## Results

All 13 ARM64 boots reached Docker. The 10 supervised cases included
three direct restarts. Six cases passed end to end, including the
complete solver pass. Four recorded [failures](#failures-and-follow-up-checks).
All cases stopped their VM and completed within the deadline.
The longest took 246.91 s.

| Measurement | Observed |
| --- | ---: |
| Start to Docker, median of ten | 1.695 s |
| Restart to Docker, median of three | 3.434 s |
| One FrontierOR pass | 30/30 valid in 251.656 s of solver time |
| Repeat of cases 10–15 before sustained load | 6/6 valid |
| All RSS releases | 55/55 |
| Sustained release after the six cases | 31/31 in 152.664 s |
| Minimum RSS drop | 348.969 MiB |
| HTTP checks during memory tests | 128/128 |
| Saved data writes in both copies | 10/10 |
| Shutdown markers on the named volume | 9/10 |

All recovery checks used ARM64 disk inode `82011272`. The service
container `7f3cdd4d1767`, volume `armcheck` and four references to
two image IDs survived the restarts. Three tags identified the web
image and one identified Python. On each recovery the HTTP service
had to return bytes matching its writable layer and named volume.
We then read the volume from a separate read-only mount after the
service stopped. The boot ledger leaves the guest boot ID empty on
the two checks that failed before it was captured.

The native pass scored 852 on case 13, 301 on case 14 and
9941 on case 22. The repeat before memory pressure scored 857 on
case 13 and 301 on case 14. There was one complete ARM64 pass and
three full AMD64 passes per emulator. The native and Hybrid runs
used different kernels, images and Docker engines. These
measurements do not provide a controlled speed ratio between the
two architectures.

## Failures and follow-up checks

Four supervised cases returned a nonzero status. Two involved
the same interrupted solver run. Each is in the
[boot record](qemu-hybrid-4-cache-arm64.csv).

1. **Loopback in an isolated container.** The web build succeeded
   but the HTTP client got `Network unreachable` from
   `127.0.0.1` with `--network none`. A small Node TCP server in
   the same image returned `EADDRNOTAVAIL` when it tried to bind
   to loopback. The same probe passed on the default network.
   The [bridge setup](../../guest/launch-service/src/bridge_fixture.rs)
   brings up loopback when attaching a bridge peer.
2. **Stopping the web container.** On the default network the
   unmodified server served the expected page. It did not stop
   within Docker's 10 s grace period. Docker recorded exit 137
   with no OOM. The [native adapter](../../jetstream/src/native/docker/request.rs)
   selects the workload init only for an explicit request.
   [DC-010](../../benchmarks/compatibility/cases/test_lifecycle.py)
   tests that a normal workload starts as PID 1. We left that
   contract unchanged. With `--init` on the diagnostic web
   container only, the same image stopped in 0.106 s with exit 143.
   This does not count as a pass with the default.
3. **Waiting for solver completion.** Attached `docker run`
   returned 125 after 35 s with `wait deadline elapsed`.
   Cases 27 and 28 had validated and 29 had started. The
   [native wait handler](../../jetstream/src/native/docker/http.rs)
   uses a 35-second wait. The full pass ran each group in a
   separate container started with `docker run -d`. The runner
   checked its status through exit, read the logs and required
   exit 0 with every validator passing. Each solver still had
   60 seconds. The two partial results are excluded from the full pass.
4. **Shutdown following the interrupted run.** The observer
   found exit 137 for the active Python signal handler after
   the VM stopped. Its third data write survived, but the third
   shutdown marker was absent. The [native Docker owner](../../jetstream/src/native/docker.rs)
   requests `KILL` for active containers during shutdown.
   The original keeper container, four image references and volume
   were retained. Every later check compared the entire data
   history and required all other shutdown markers. Explicit
   `docker stop` calls on the signal handler exited 0.

The native tests exercised the existing behavior. No ARM64
implementation or default changed.

## Workload checks

The [Compose builds](qemu-hybrid-4-cache-arm64-builds.csv) used
the same web target as the AMD64 test, with `linux/arm64`.
The no-cache build took 23.043 s. The immediate warm build took
1.923 s and the cache hit after restart took 2.502 s. BuildKit
reported the frozen installation and app build cached for both
hits. The cold and warm tags had the same image ID. The
[additional web checks](qemu-hybrid-4-cache-arm64-web.csv)
include the explicit init choice, time through the first successful
HTTP probe, exit status and OOM flag.

We kept the [original 30 inputs](qemu-hybrid-4-cache-arm64-solvers.csv),
solver sources and validators byte-identical. The offline Python
3.14 bundle used Linux ARM64 wheels at the same 16 dependency
versions. All 306 ELF files were AArch64. Each solver container
ran without network access, as a non-root user with CPU affinity
to vCPUs 0 and 1. Every group checked the source and input hashes,
the solver's own deadline, solution schema and objective feasibility.

The [memory check](qemu-hybrid-4-cache-arm64-memory.csv) used
the same retained 48 MiB allocation, 384 MiB page-touch workload,
345.6 MiB RSS drop threshold and 4.5 s sampling delay as on AMD64.
It measured the native VM process. HTTP responses and retained
bytes had to match before and after each release.
