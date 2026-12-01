# CC-002: Linux guest runtime-dispatched SHA

The Linux guest selects sha2 0.10.9's `asm` feature. Its ARM64 backend checks SHA2
HWCAP at runtime and retains the software fallback. No global target CPU flags,
OCI digest substitutions, validation changes, host backend changes or durability
changes are introduced. Both actual guests report SHA2 HWCAP true. The staged
host core hashes are identical; guest hashes and resolved target features are retained.

## One paired diagnostic per workload

| Workload | Parent create | Candidate create | Parent compressed / DiffID CPU | Candidate compressed / DiffID CPU |
|---|---:|---:|---:|---:|
| shared | 14.618 s | 11.457 s | 1.044 / 2.950 s | 0.187 / 0.494 s |
| unique | 12.275 s | 8.253 s | 3.749 / 3.532 s | 0.680 / 0.642 s |

These directional diagnostics support retaining the candidate for final matched
repetition, not a statistically established improvement. Runs were serial in
parent/candidate order on fresh disks, two CPUs / 4096 MiB, identical archives,
client tools, host binaries and detailed tracing. No builds or graph refreshes
ran concurrently. All four passed trace correlation, stopped-state inspection,
no-start events, cleanup and unchanged-production checks within 180 seconds.
Import remains separate in raw receipts. Full startup/readiness was not measured.

Shared compressed and decoded bytes remain 321,317,203 and 1,010,710,528;
unique remains 1,143,623,680 for both counters. These are nested hashing totals,
not additional wall coverage. Client/owner timing and memory observations are
retained in per-container JSON, CSV, raw receipts and schedules under
[parent](parent/) and [candidate](candidate/). No memory acceptance is inferred.

![Parent shared](parent/shared.png)
![Candidate shared](candidate/shared.png)
![Parent unique](parent/unique.png)
![Candidate unique](candidate/unique.png)

All previews use the same 20-second host-clock axis. Guest clocks remain independent;
missing server HTTP boundaries and overlapping stream/backpressure remain explicit.

## Focused validation and build evidence

Five accelerated SHA/extraction tests passed individually under the enforced
15-second total deadline, with cleanup and no timeout: single/multiblock known
SHA vectors, verified extraction, bad compressed digest/DiffID/length/cancellation,
failed-stream staging/quota cleanup, and malformed archive handling. The focused
binary is ARM64 macOS built with `--features sha2/asm` to exercise acceleration;
these are not Linux syscall/fault qualification. Actual Linux fresh-disk diagnostics
verify the accelerated production guest against the same OCI digest identities.
Fallback remains upstream runtime dispatch; this machine cannot emulate missing
SHA hardware in these runs. Existing software-path tests are retained in CC-001/ST.

The first cross-build failed because sha2-asm's build script sought an unavailable
`aarch64-linux-musl-gcc`. That failure is retained. Setting target-specific
`CC_aarch64_unknown_linux_musl=/opt/homebrew/opt/llvm/bin/clang` and
`AR_aarch64_unknown_linux_musl=/opt/homebrew/opt/llvm/bin/llvm-ar` built successfully
with the existing stable Rust 1.94 guest toolchain and rust-lld. No compiler installed.
Host production binaries were copied unchanged; staged signatures verified.
`rustfmt`, diff whitespace review and graph update completed. No UI behavior changed.

Source selection: [pinned sha2 ARM64 dispatch](https://github.com/RustCrypto/hashes/blob/sha2-v0.10.9/sha2/src/sha256/aarch64.rs).
Prior memory, idle, historical EOF and power-loss gates remain open. CC-003 compares
one gzip backend next; final repeated qualification is CC-008.
