# PR55 reliability qualification

Starting revision: `f8a32a1`. No release or installation is authorized.
Isolated EOF soak, idle and fault cases have a 180-second total deadline,
including setup and cleanup; other tests retain 15 seconds.

Current outcome: bounded actual idle convergence, post-pressure/reboot integrity,
injected EIO, post-rename recovery and process death overlapping an observed sync
are qualified for the retained fixtures. The original EOF cause and peak-memory
non-regression remain unresolved. PR55 stays draft; no merge or release occurred.
The [separate architecture plan](../../engineering/post-pr55-storage-plan.md) is
prepared, but its draft PR must wait for the required merge to `main`.

## Open gates at handoff

| Gate | Existing evidence | Remaining qualification |
| --- | --- | --- |
| Idle/reclaim | ST-004 pressure canary and reboot passed; two 12-second idle observations failed while PSI exceeded the unchanged 0.05 guard | Longer bounded observation with safe-policy deferrals distinguished from leaks |
| Memory | RSS, footprint/compression and guest anonymous/cache observations exist; VM accounts for most host memory | Matched workload attribution and idle convergence; RSS alone cannot qualify |
| Durability | Actual ENOSPC, pre-blob-sync and post-snapshot-sync/pre-rename interruption, restart content checks passed | EIO, interruption during sync, post-rename recovery; process death cannot establish physical power-loss durability |
| EOF | Partial-frame diagnostics and deterministic expired-completion-deadline regression passed; `662f93e` fixes that mechanism | Bounded live soak and causal regressions; historical incident remains unresolved without correlated evidence |
| Merge | PR55 draft, no submitted reviews; native assets CI passed | Required review and all CI must pass without bypass |

Sources: [ancestry report](../verified-ancestry-reuse/README.md),
[memory and recovery](../streamed-layer-preparation/st004/README.md),
[historical EOF](../create-eof-investigation/README.md),
[ACK regression](../create-eof-investigation/ack-deadline/README.md).
The 8.580-second result is one create-only observation, not stable latency or
full startup/readiness.

## CI compiler repair

Run `46803961723` failed in the Linux supervisor cross-build because `sha2-asm`
looked for absent `aarch64-linux-musl-gcc`. The workflow now ensures LLVM is
available and sets only the Linux target's clang and llvm-ar, retaining rust-lld
and the accelerated production SHA implementation. This is the same compiler
selection already qualified locally in CC-002.

`actionlint .github/workflows/ci.yml` and `git diff --check` passed. A clean
`cargo build --locked --release --target aarch64-unknown-linux-musl
-p conjet-launch-service --bin conjet-launchd` with stable Rust and those target
compiler settings passed on macOS; [build log](ci-guest-build.log). The output
was verified as a static ARM64 Linux ELF. Existing unused-method warnings remain.
Artifacts were generated under ExternalSSD scratch. No runtime or UI was changed,
so this increment has no meaningful screenshot target. Remote CI status is below.

The repair subsequently passed [CI run 46815621072](https://github.com/omega13-engr/conjet/actions/runs/46815621072)
at `590e6d9`. Later qualification changes require their own head checks.

## Qualification methods and retained limitations

All live cases use fresh isolated disks, two CPUs, 4096 MiB configured memory,
unchanged dynamic-memory policy, and the same explicitly selected Docker tools.
The source-built host bundle is identical between parent and selected fixtures;
only the guest changes. Both guest hashes reproduce the earlier report exactly:
parent `16dfda99f82d9416cc685dd025db99dc3c365214cb70a6cca96d0f4f0ab4ab11`, selected
`c8e82950d5b6f28cf63f3b6387ffc6f60d4e41934e8760c4db42f73ce3acad02`.
Rebuilt host/helper hashes differ from the earlier cohort, so these are new
matched observations, not extensions of its timing distribution.

The shared archive was reconstructed from 34 SHA-verified source blobs. Its tar
serialization hash differs from CC-001; both sides here use the same new archive
and image identities. The generated unique archive matches the previous unique
archive hash exactly. Source archives and generated builds remain temporary.

### Correcting the idle acceptance check

The previous observer accepted a reduced target and any hard-discarded memory.
The initial unique-image receipts exposed that this can occur before actual
balloon reclamation converges: target pages were 933,888 while actual pages were
594,481 (parent) and 513,792 (selected). Their several-GB endpoint footprints
therefore did not measure completed idle reclamation.

The harness now requires actual balloon pages to equal target pages for three
consecutive samples, alongside a reduced target, valid ownership ledger, hard
reclamation and zero reclaim failures. A regression explicitly feeds a reduced
target with incomplete reclamation and verifies it cannot satisfy the criterion.
No product memory setting, pressure guard, compression mode or dwell changed.
The original `idle-*` and `post-pressure-idle` receipts retain their old Boolean
result but are **target-only diagnostics**, not final convergence qualification.
Final qualification uses the separately named `converged-*` receipts.

| Final workload | Parent peak aggregate RSS / footprint GiB | Selected peak aggregate RSS / footprint GiB | Parent / selected Core idle footprint MiB | Parent / selected idle seconds |
| --- | ---: | ---: | ---: | ---: |
| Shared | 2.787 / 2.770 | 2.748 / 2.731 | 632.5 / 612.2 | 24.726 / 46.035 |
| Unique | 3.905 / 4.376 | 3.968 / 4.707 | 468.0 / 483.0 | 78.965 / 99.378 |

Each final case reached target 448 MiB and actual balloon count 933,888 for three
samples with valid ownership accounting and zero reclaim failures. Total case
times were 50.130–124.594 seconds, including cleanup. The final post-pressure
case passed in 97.437 seconds, with 64.552 seconds of idle observation and
460.4 MiB Core footprint at convergence. Actual cgroup scanning, complete canary
content, unchanged OOM-kill counters and content after VM restart passed.

These results qualify **bounded idle reclamation on the declared fixtures**.
They do not establish peak-memory non-regression: selected unique peak footprint
was 7.6% higher in the final pair, whereas the initial target-only diagnostic pair
had the opposite ordering. Both rounds remain in the data. Host compression,
guest anonymous/cache/dirty observations and per-process peaks are retained;
they do not fully attribute that variation or establish its cause. In particular,
RSS cannot substitute for footprint. No memory latency improvement or long-term
stability claim is made from these individual observations. CP-005's broader
peak-memory attribution/non-regression gate remains unqualified.

[Run results](runs.csv), [memory comparison](memory.csv),
[idle samples](idle-samples.csv), and [lossless raw receipts](receipts/)
retain outcomes, elapsed times, cleanup, production checks and the failed traced
soak. Raw JSON is gzip-compressed without dropping fields. Sampled peaks from
different processes or times must not be added together.

![Observed idle footprint](idle-footprint.png)

### ACK and EOF evidence

Three focused ACK checks passed individually under the 15-second runner. They
cover storage outlasting the receive deadline, an incomplete payload that never
reaches storage, and completion withheld until storage finishes with contextual
failure after peer disconnect. The retained earlier before/after regression is
the causal proof for the mechanism fixed in `662f93e`; it is not historical
incident attribution.

The trace-off unique-image soak passed four import/create cycles (16 container
creations) in 93.095 seconds including cleanup. Each additional cycle prunes
unused images and verifies empty installed-image bindings before reimport.
No create EOF was observed. The first, shared-image traced soak completed its four create
cycles but **failed** validation because maintenance profiles lack the parent
correlation expected by the single-create analyzer. That failed receipt remains
retained. Soak mode now explicitly requires trace-off; it does not claim detailed
profile qualification or any performance target. Runtime error diagnostics and
bounded logs remain enabled with tracing off.

### Linux storage fault boundaries

The initial isolated syscall fixture passed in 26.744 seconds total; its Docker test
invocation took 1.60 seconds. The final case adds VM restart/content validation
and passed in 32.754 seconds. A parent traces only its owned test child, using
the Linux AArch64 syscall register set to replace one `syncfs` return with EIO.
The real Store error path rejects publication, removes staging, and permits a
subsequent verified preparation. A second child is killed after snapshot rename
but before parent-directory fsync; reopening validates complete nonempty content,
the blob digest and empty staging. This is the actual Store implementation with
the existing test-only namespace ownership mapping, not a production fault flag.

This establishes **injected syscall-error handling and post-rename process-death
recovery**. The register behavior follows the [Linux 6.12 ARM64 ptrace implementation](https://github.com/torvalds/linux/blob/v6.12/arch/arm64/kernel/ptrace.c).

A separate fixture adds 64 MiB of unsynchronized work on the disposable filesystem
before resuming the child's real `syncfs` syscall. It requires `/proc` to identify
that syscall and a non-ptrace kernel wait, with no intervening traced syscall exit.
The observed wait was `wb_wait_for_completion`. The parent then sends SIGKILL and
requires termination before a traced exit; recovery checks complete content and
empty staging. The final fixture also restarts the isolated VM and revalidates
the recovered content. It passed in 32.678 seconds including cleanup.

This qualifies **process death overlapping an observed outstanding sync**. The
kernel may finish writeback before delivering SIGKILL: that detail remains unknown,
as explicitly recorded in the receipt. It does not prove cancellation of physical
I/O, a real failing block device, or physical power-loss durability. No marker at
syscall entry is presented as evidence that the syscall had begun filesystem work.

### Build and tooling evidence

Ten focused Python harness checks passed with cleanup, including preservation of
an import failure when no cleanup volume was ever created. The
Linux test executable built successfully; the syscall case runs on ARM64 Linux,
not emulation. Rustfmt, Ruff and whitespace checks pass. Linux Clippy completes
with existing unused compatibility-wrapper and exec argument-count warnings.
The initial Clippy attempt picked a driver without the Linux target; its failure
and the successful explicitly selected stable-toolchain log are retained.

The first app staging attempt rejected an old kernel checksum. Downloaded assets
from the successful PR CI match the current pin. Xcode/default SwiftPM staging
then failed on duplicate-key/Metal tooling; the repository's documented native
SwiftPM build completed and the staged signature verified. These failed logs are
retained. No installed runtime, release asset, startup registration or global
configuration was changed. This is headless runtime QA; charts and raw receipts
are the visual evidence, with no changed application screenshot surface.

## Review and remaining gates

Review covered test-child ownership/reaping, syscall entry versus running-call
observations, output validation, partial failure cleanup, finite observation and
total-case deadlines, production endpoint isolation, and the distinction between
create measurement and subsequent explicit fault/idle QA. The production guest
binary and all integrity/durability/memory controls are unchanged by this increment.
The stricter observer fixes a qualification defect, not a demonstrated runtime leak.

All 16 live receipts finished below 180 seconds with cleanup and production
preservation verified. Five earlier target-only receipts are diagnostic; one
traced soak failed correlation validation. Neither group is relabeled as passing
final qualification. Final CSV/SVG/PNG outputs are reproducible from the lossless
receipts; the PNG was visually inspected. Cleanup evidence is in `cleanup.json`.

Peak-memory attribution/non-regression and historical EOF causation are still open.
Physical power-loss guarantees are not established by these process-fault tests.
PR55 requires actual review and passing checks on its final head; no approval or
merge gate was bypassed. No architecture PR was opened from an unmerged branch.

See the [packaging and peak-accounting follow-up](follow-up.md) for the next
CI repair, synchronized peak comparison and independent review scope.
