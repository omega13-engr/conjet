# PR55 reliability qualification

Starting revision: `f8a32a1`. No release or installation is authorized.
Isolated EOF soak, idle and fault cases have a 180-second total deadline,
including setup and cleanup; other tests retain 15 seconds.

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
so this increment has no meaningful screenshot target. Remote CI remains pending.
