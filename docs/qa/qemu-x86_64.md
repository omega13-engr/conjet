# QEMU verification on Gemma

These are individual runs on an Apple Silicon Mac on December 23, 2026.
They cover the [two x86_64 modes](../x86_64.md) in the development build
on `fix/overall`. Each case used an isolated profile, Docker configuration
and disk. The installed app and default VM were left in place.

## Compose builds with Native Docker

The workload was the `web` target of a clean copy of the `chum-mem`
Dockerfile and its build inputs. The first two cases each selected one
platform. The combined cases built two web services together using the
same context and different image tags. Each cold and warm pair ran in
a fresh VM with six vCPUs, a 16 GiB memory ceiling and a 16 GiB sparse
disk. The first build had an empty project cache. The second build used
unchanged inputs. BuildKit reported both platforms. Its worker ID, PID
and start time matched across each pair.

RSS is the resident set of the Mac VM process in MiB. Build peaks are
samples approximately 250 ms apart. The last column was measured
1.5 seconds after the Compose command returned. Times include registry
access and image import. They exclude VM boot and the observation period.

| Platform | Build | Seconds | Before | Peak | Return | +1.5 s |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| ARM64 | Cold | 22.100 | 614 | 1,576 | 1,425 | 588 |
| ARM64 | Warm | 1.763 | 588 | 886 | 694 | 618 |
| AMD64 via QEMU | Cold | 81.118 | 588 | 1,846 | 1,406 | 632 |
| AMD64 via QEMU | Warm | 2.380 | 632 | 820 | 789 | 657 |
| Both in one Compose build | Cold | 71.563 | 598 | 2,549 | 2,150 | 608 |
| Both in one Compose build | Warm | 3.043 | 608 | 989 | 952 | 645 |
| Both, final app payload | Cold | 88.131 | 607 | 2,551 | 2,185 | 634 |
| Both, final app payload | Warm | 5.121 | 634 | 1,044 | 957 | 668 |

The last pair used the entire ConjetTools directory from the staged app.
Gemma verified the archive checksum and signatures before running the
test. Neither combined case restarted BuildKit or returned a worker EOF.

Both images passed architecture checks and returned HTTP 200 on the web
root from inside the service. The following start times exclude the
separate `compose create --pull never` step and readiness probe.

| VM and service | Create (s) | Start (s) | Before start | Start return | HTTP ready | Stop return | Stop +1.5 s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ARM64 VM, ARM64 web | 2.190 | 0.120 | 831 | 850 | 924 | 774 | 636 |
| ARM64 VM, AMD64 web | 2.434 | 0.377 | 901 | 910 | 1,132 | 833 | 678 |
| ARM64 VM, both web services | 2.751 | 0.127 | 1,218 | 1,240 | 1,391 | 985 | 687 |
| ARM64 VM, both from final app | 4.315 | 0.174 | 1,266 | 1,319 | 1,414 | 998 | 695 |
| x86_64 VM, AMD64 web | 2.419 | 3.181 | 1,556 | 1,584 | 1,624 | 1,624 | 1,618 |

The cross-engine case exported the AMD64 result with `docker image save`,
stopped Jetstream, then booted Ubuntu under QEMU TCG with four vCPUs and
4 GiB RAM. Docker became ready in 70.031 seconds with a pre-staged, verified
disk image. Loading the 98,799,104-byte tar took 29.870 seconds. Docker
found `chum-mem-web:qa` by name, reported `amd64`, created the service with
pulling disabled and ran the same HTTP check. The full case including
cleanup took 226.746 seconds.

## Cold build entirely inside x86_64 Linux

With eight vCPUs, an 8 GiB guest ceiling and a 16 GiB disk, the complete
`docker compose build web` command succeeded inside the x86_64 VM using
the Conjet Darwin build of QEMU. This case used the same project inputs
and a fresh guest disk without importing a prebuilt image.

| Step | Seconds |
| --- | ---: |
| Boot from the pre-staged release image until Docker was ready | 72.764 |
| Compose cold build, including export and unpack | 205.701 |
| Image inspection, reporting `amd64` | 0.196 |
| VM stop | 2.454 |
| Entire case, including setup, sampling and cleanup | 283.399 |

The QEMU process measured 1,049 MiB before the build and 2,062 MiB at
its sampled peak and at command return. It still measured 2,063 MiB
1.5 seconds after image inspection. Compilation and export completed
within the five-minute limit with little time to spare. A separate
two-vCPU case built a reduced target including the base image, Corepack
and source copies in 41.611 seconds, then 4.035 seconds warm. Those
reduced times exclude dependency installation and project compilation.

## Full x86_64 VM memory

The comparison used the same four-vCPU, 4 GiB configuration and a reduced
Node service using the project's base image. A separate Node process
touched 384 MiB and exited while the web service kept running. The
measurement covers QEMU's RSS, including translated code and Linux cache.

| QEMU 11.2.0 | Ready | Allocation peak | Exit +1.5 s | Exit +4.5 s | Stop +1.5 s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Stock | 1,348 | 1,716 | 1,716 | 1,716 | 1,717 |
| Conjet Darwin patch | 1,231 | 1,612 | 1,612 | 1,254 | 1,246 |

The patched build returned about 358 MiB by the 4.5-second sample.
A repeat using two vCPUs and 2 GiB returned 368 MiB over the same
interval, from 1,465 MiB at process exit to 1,097 MiB.
Reducing the guest reporting order from 9 to 2 in a disposable VM did
not improve the 1.5-second sample. The shipping configuration keeps the
kernel default. Full-system emulation did **not** meet the 800 MiB
post-workload target. Guest free-page reporting does not evict the Linux
file cache. No trial forced a global cache drop or retired a warm worker.

In a separate two-vCPU, 2 GiB experiment, the VM measured 783 MiB at
boot and 1,127 MiB after a reduced Compose build and service stop. Linux
charged 235 MiB of inactive file cache to containerd. A one-off request
to reclaim inactive cache in the Docker and containerd cgroups left RSS
unchanged at 1.5 seconds and lowered it to 987 MiB at 4.5 seconds. The
next build reused its layers in 3.062 seconds. The guest recorded 308 file
page refaults by the second stop. This test used a disposable guest with
swap off. Conjet does not issue this request on normal builds or stops.

## Compatibility checks

- A new two-vCPU, 2 GiB profile selected QEMU with
  `vm backend set qemu` and reached Docker in 69.940 seconds without a
  pre-staged image. RSS was 780 MiB at readiness and 1,121 MiB 1.5 seconds
  after stopping the reduced service. `conjet run --platform linux/x86_64`
  reported x64. Switching the stopped profile back to Jetstream started
  ARM64 on the same named Docker context and preserved the x86_64 disk.
- Native Docker started AMD64 and ARM64 services from the same
  `node:25-alpine` tag in one fresh `compose up` in 7.554 seconds and
  restored both after a VM restart. RSS was 555 MiB and 686 MiB 1.5
  seconds after the first and second stops.
  Docker API 1.49 platform-specific inspect, history and save succeeded.
  The exported archives matched their requested architectures. An API
  1.44 client also ran each variant with pulling disabled. Both archives
  reloaded and ran. Digest-pinned runs and archive loads rejected the
  opposite architecture.
- The full VM reported `x86_64` through the guest shell and Docker. A
  restart preserved the named volume and sparse disk while increasing
  its capacity from 16 to 20 GiB. The service responded on the same
  loopback port. Both macOS temporary-directory aliases reached the
  selected read-only share, and writes were refused.
- `conjet mem status` and JSON output identified the full VM. Across
  four samples before service start, during use, after restart and
  after stop, reported host RSS was within 1 MiB of macOS `ps`.
  The `intel` profile selected the `conjet-intel` Docker context without
  a `DOCKER_HOST` override.
- With the final app payload and two vCPUs, the 2 GiB x86_64 VM reached
  Docker in 75.572 seconds at 795 MiB RSS. The reduced service reached
  1,093 MiB. After the allocation exited, RSS went from 1,484 MiB to
  1,152 MiB by 4.5 seconds and 1,102 MiB 1.5 seconds after service stop.
  With Guest Shell enabled, `ssh` ran as the guest user and `shell` as
  guest root. Both commands were blocked by default and after disabling
  the switch again. The Docker image inventory stayed unchanged.
- No Rosetta, host login item or global SSH configuration was needed.
  The private app and DMG used ad hoc signatures. Checks verified the
  bundled interpreter, its license and source notice in the app, menu
  helper and mounted CLI payload. The optimized system emulator was built
  from the pinned upstream source with the formula patch. Installing the
  formula from the public tap was outside this test.

## Clock diagnostics

With interactive shell access disabled, `conjet doctor clock` read
[Docker's system time](https://github.com/moby/moby/blob/master/daemon/info.go)
over the profile socket. The guest was 561 ms behind at boot, 24 ms
behind when the service was ready and 4 ms ahead after stop. With the final
app payload, corresponding offsets were −1,226 ms, −11 ms and +1 ms.
Both initial readings exceeded the 100 ms threshold. The measurements
include transport latency and use the request midpoint. [Lima handles synchronization](https://github.com/lima-vm/lima/blob/v2.3.1/pkg/hostagent/timesync.go)
after its guest agent connects. No helper container ran to set the clock.

## Local verification

The 21 Swift test batches recorded 356 passes and one skipped opt-in live
forwarder test. The Rust workspace recorded 559 passes. The three
hardware-dependent checks also passed on Gemma with an entitled test
binary. All seven CLI profile checks passed. ShellCheck and
`git diff --check` passed. The repository-wide Rust format check still
reported existing differences. Comparing the changed files with their
baseline showed no new Rust formatting differences or Clippy warnings.
The default Swift formatter reported style warnings.

## Test limits

Buildx rejected a single `--platform linux/amd64,linux/arm64 --load`
target with its Docker exporter before compilation. The successful
combined build used two separately tagged Compose services. The native
store does not advertise a containerd snapshotter.

Full cold builds and complete startup cases had a five-minute wall-clock
limit including setup and teardown. Other checks had a 15-second limit.
Full x86_64 cold web builds with one, two, four and six vCPUs did not
finish within the allowed time including boot and teardown. Two six-vCPU
cases reached the final image unpack, one using an experimental ThinLTO
build. The formula retains the original compiler settings. Timings vary
with host load and registry response time.
