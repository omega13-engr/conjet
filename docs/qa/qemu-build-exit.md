# AMD64 build cancellation on the MacBook

Local development check on Apple silicon with four virtual CPUs, 8 GiB
of RAM and one persistent 16 GiB test disk on the external SSD. The VM ran
Linux 6.12.86-conjet, Docker's embedded builder and QEMU 11.2.0. The
Conjet executable used the source checksum and Darwin patch in the
[formula](../../Formula/conjet-qemu.rb). The test used the default TCG
CPU model and translation cache. The host tools were Swift debug builds.

## Interrupted builds

A static Linux x86_64 program in a scratch image touched 512 MiB of
anonymous memory, wrote a file into a BuildKit cache mount, closed it and
printed a readiness marker before waiting. The harness signalled the
Compose process group after the marker. Each pair ran in one boot, with
a warm build between exits. SIGINT returned 130. SIGKILL terminated the
client without cleanup. Both solves ended with errors in BuildKit.

Measurements are MiB of physical footprint from macOS `proc_pid_rusage`,
including compressed memory. Samples were about 100 ms apart. The size
in the second column is the file written by the build.

| Engine and daemon | Cache write | Signal | At signal | ~1 s | ~4 s | ~10 s |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Conjet TCG, 3.2.16 daemon | 640 MiB | SIGINT | 1,987 | 1,493 | 1,493 | 1,493 |
| Conjet TCG, 3.2.16 daemon | 640 MiB | SIGKILL | 1,994 | 1,589 | 1,571 | 1,543 |
| Conjet TCG, updated daemon | 640 MiB | SIGINT | 1,973 | 1,532 | 936 | 936 |
| Conjet TCG, updated daemon | 640 MiB | SIGKILL | 1,982 | 1,625 | 978 | 978 |
| Conjet TCG, updated daemon | 2 GiB | SIGINT | 3,429 | 3,053 | 1,015 | 1,015 |
| Conjet TCG, updated daemon | 2 GiB | SIGKILL | 3,437 | 3,075 | 1,083 | 1,083 |

In the 2 GiB runs the first measured footprint drop of at least 64 MiB
was at 0.41 seconds for both signals. QEMU RSS fell from 2,507 to 725 MiB
and from 2,686 to 844 MiB respectively by the samples at 4.15 and 4.13
seconds. Pulse recorded one reclaim request per failed solve and none
for the successful builds. A request does not guarantee a fixed return
time, especially with dirty cache pages or other containers running.

The uncached builds used disposable cache mounts. A later build could
not read their unfinished files. A separate persistence check first
completed a Compose build that put a marker in a named cache mount.
Two further builds using that same mount read the marker, wrote 640 MiB
each and were interrupted with SIGINT and SIGKILL. After restarting the
VM, Docker could still inspect the seed image. A new build read the
original marker and found both files at 671,088,640 bytes each.

## Speed comparison

The same disk and CLI exercised stock and Conjet TCG in the order
stock, Conjet, Conjet, stock, stock, Conjet. Each start waited for
Docker. Each boot ran three pairs of local Compose builds with a static
CPU-bound step, first with `--no-cache`, then with the cache. No external
image pulls were involved. Times include the CLI.

| Check | Samples per engine | Stock median | Conjet median |
| --- | ---: | ---: | ---: |
| Restart to Docker ready | 3 | 9.895 s | 9.906 s |
| Uncached Compose build | 9 | 5.436 s | 5.468 s |
| Time to the CPU step's output within that build | 9 | 2.697 s | 2.184 s |
| Warm Compose build | 9 | 1.946 s | 1.740 s |

Uncached times varied from 4.913 to 8.432 seconds on stock and 4.822 to
10.280 seconds on Conjet. The slowest Conjet run spent 5.0 seconds in
image export. Uncached means were 5.819 and 6.222 seconds respectively.
These small samples do not establish performance parity for all projects.
The check did not qualify Hybrid, native ARM64 or Gemma.
