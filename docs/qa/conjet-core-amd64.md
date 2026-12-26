# Conjet Core AMD64 on Gemma

26 December 2026 · 3.2.14 development build · Apple M3 Ultra · macOS 26.5.1

**8 of 8 Hybrid starts on an existing direct-boot disk took under five
seconds.** Provisioning the disk took 8.47 s. A live restart included
graceful shutdown and took 7.95 s at the median. Regular TCG starts took
6.66 and 6.04 s. [Individual boots](conjet-core-amd64-boots.csv) include
every start on the final kernel and the separate firmware compatibility checks.

## Measurements

All guests had 2 vCPUs, 4 GiB RAM and a 16 GiB disk. The timer covers
the full `conjet start --wait docker` or `conjet restart --wait docker`
command. After each command, the harness checked the running accelerator,
disk identity, vCPU count and x86_64 Docker server. The Hybrid run used
the optional Conjet-Hybrid-4 emulator. Each case had a ten-minute deadline
including teardown. This is a short release check covering six FrontierOR
inputs. The 202-boot and 30-input suites remain outside this run.

| Hybrid check | Recorded 3.2.13 | Core AMD64 |
| --- | ---: | ---: |
| Persistent start, median | 21.352 s | 4.685 s |
| Live restart, median | 26.259 s | 7.947 s |
| Ready QEMU RSS, median | 2163.1 MiB | 1420.7 MiB |
| 14 queens, one worker | 160.10 ms | 158.93 ms |
| 14 queens, two workers | 170.58 ms | 167.06 ms |
| FrontierOR 10–15, total | 112.119 s | 109.715 s |
| Compose, no build cache | 158.656 s | 28.529 s |
| Cached build | 0.597 s | 0.431 s |
| Cached build after restart | 0.590 s | 0.453 s |

The 3.2.13 column comes from the December 26 Homebrew verification on
Gemma. The two guests used different Docker versions (29.5.2 on the
older disk and 29.1.3 on the direct image). Online package downloads vary.
An early development run timed out during the pnpm download. Treat these
build times as samples. The cold build missed both install and compile
layers, and both cached builds reused them. Both dashboard HTTP probes
passed and the Node containers exited on SIGTERM (143) without OOM or a
forced stop. A separate loopback HTTP request verified host port forwarding.

CPU values use the median of four workload phases (four timed samples
per worker count per phase). The validator checked all six solver outputs
with unchanged 60-second budgets. Five scores matched the recorded run.
The meshed minimization case returned **891 versus 866**. Two more runs
of that same input with the 3.2.14 host tools returned 876 and 879 on
the original guest and 870 and 886 on Core AMD64. These samples cannot
establish solver quality parity.

## Memory and disk checks

- [33 of 33 memory releases](conjet-core-amd64-memory.csv) passed. The
  service touched and unmapped 384 MiB and checked a live 48 MiB buffer
  on every request. The pass threshold was a 345.6 MiB reduction in the
  QEMU process RSS between 4.5 and 5 seconds after release. The smallest
  drop was 376.5 MiB. There were 26 cycles over 153.8 s after the solvers,
  two after restart and five around the Compose builds and restart.
- One new direct-boot disk retained the same container ID, Python and
  Node image IDs, named volume and combined volume and writable-layer
  checksum. The service journal paired the preceding boot's START and
  TERM records. Read-only 9p mounts worked under TCG, and the disk
  returned to Hybrid. The harness checked that every session stopped
  without a forced process cleanup.
- A separate copy of the archived 3.2.13 Hybrid disk matched its original
  SHA-256 before startup. It booted in 21.020 s and restarted in 25.857 s.
  The original container, images and volume contents survived. The host
  left it on the firmware path without adding a kernel or boot manifest.
  This verifies coexistence and reuse. There is no in-place conversion.

## Tested artifacts

Linux 6.12.86-conjet and Core 1.3.2 came from an isolated Linux builder.
The kernel and static init were cross-compiled for x86_64. The root was
bootstrapped with Ubuntu Noble packages and the repository packer.
The macOS staging check used ad-hoc signatures and the AMD64 assets.
It did not publish an app or replace the installed Homebrew version.

- Kernel SHA-256 `51135396b3d54e1f21983785b047c73ae7c33d9e4e4eb5b9d8af9ae33771282a`
- Root archive SHA-256 `f404eb19b4acae3f1e250bfd90164563b0da7cca251048ca7a2d577a022954b2`
