# Persistent shared folders and startup qualification

Follow-up: [binary image transport and matched Kiri qualification](../kiri-image-transfer/README.md)
records the newer implementation, true fresh-VM samples, and verified Kiri memory
configuration. This report retains the earlier measurements as historical evidence.

Tested on the same ARM64 macOS host on 2026-12-01. The implementation is based on
`dea320c` (`fix/compose-mixed-mounts`), which contains the prerequisite communicating
ChumMem Compose implementation. The older `enhancement/speed-up` checkout was
preserved with its unrelated changes.

Persistent approvals, CLI and Profiles editing, descriptor-relative authorization,
and the real ChumMem migrations bind pass. The performance superiority goal does
**not** pass. Legacy Docker also fails the required host-folder equivalence check;
its timing samples must not be used as a matched reference.

## Functional evidence

- [Native mount checks](native-bind-proof.json): exact-root and descendant content
  hashes match the host; read-write requests against read-only approvals,
  unauthorized parents, symlink escapes, and actual read-only writes are rejected.
  A disposable read-write mount changes its actual host directory.
- [ChumMem integration](final-release.json): approval survives daemon restart without
  the deprecated environment variable. PostgreSQL combines its named data volume
  with the real read-only migrations bind. Database extension/port, API readiness,
  web, MCP initialization, ingest, worker completion, retrieval, graph/context,
  proxying, shared-memory size, and data survival across recreation pass.
  Eight Docker create/start events were captured; health transitions and probe
  timestamps are recorded independently through inspect.
- [Profiles screenshot](shared-folders.png): folder permissions, removal,
  unavailable-folder error and persistent restart notice. Saving does not restart
  the user’s workloads. Editing approvals preserves an existing 4 GiB Native
  ceiling. The screenshot uses an isolated view fixture.
- [Kiri content proof](kiri-bind-probe.json) matches the host migration file hash.
- [Legacy content probe](legacy-bind-probe.json) finds **25 host entries and zero
  guest entries**. Explicit `--mount` reports that the source path does not exist.
  Compose-style binds silently create an empty guest directory. No copying was
  used to disguise this difference.

## Attribution and optimization

The initial single-pair release experiment used two vCPUs, a 4096 MiB Native
ceiling, dynamic memory, preloaded identical ARM64 images, unchanged Compose
health checks and disposable volumes. VM boot and image import were outside
container-start timing.

| Stage | Before | Negotiated 11 KiB chunks |
|---|---:|---:|
| First Compose startup | 32.227 s | 27.385 s |
| Four cold image preparations, sum | 28.174 s | 23.369 s |
| Longest create-ledger wait | 7.642 s | 6.353 s |
| Initialized-volume recreation | 2.835 s | 2.862 s |

See [before](chummem-01.json) and [after](chummem-optimized.json). The observed
first-start reduction is 15.0%; one pair does not establish a general speedup.
The change reduces authenticated image-transfer round trips while keeping the
16 KiB frame limit, hashing, offsets, acknowledgments, cancellation and cleanup.
Capability negotiation retains 8 KiB writes for older guests. The frame regression
checks maximum envelope fields and preservation of all binary bytes.

Image preparation dominates first startup. Ordinary start-response/network waits
were tens of milliseconds, and prepared-image reuse was sub-millisecond in the
paired run. No readiness checks, health intervals/retries, memory safeguards or
Compose dependency ordering were weakened. `StartedAt` is assigned at submission,
before the guest worker launches; execution confirmation remains a separate span.

The global create ledger still covers image preparation, and the guest image
store admits one transfer at a time. Moving that work outside the ledger requires
image lifetime/reservation and rollback coordination; this PR does not pretend
that shortening transfer time makes independent cold creates concurrent. This is
the remaining measured engine bottleneck. Polling or application health timing
was not changed without evidence of a material defect.

## Stack comparison

Three fresh-database and ten initialized-volume samples per engine were completed
in rotating order. One untimed initialization per engine precedes warm samples.
All 39 measured stacks reached readiness and cleaned up. Image content IDs and
CLI/Compose identity are in [individual samples](comparison.json). The first cold
sample also includes each engine’s first-use image materialization; later cold
samples use fresh databases with prepared images. All engines remained session
scoped and idle between their turns.

| Scenario | Engine | Create-only median | Application-observed median | Compose median / maximum | Workload failures |
|---|---|---:|---:|---:|---:|
| Fresh database | Native | 0.155 s | 3.960 s | 4.025 / 28.285 s | 0/3 |
| Fresh database | Legacy, **non-equivalent mount** | 0.581 s | 5.160 s | 5.053 / 6.474 s | 0/3 |
| Fresh database | Kiri 0.2.2 | 0.086 s | 3.429 s | 3.730 / 9.411 s | 0/3 |
| Initialized volume | Native | 0.149 s | 3.407 s | 3.759 / 3.949 s | 0/10 |
| Initialized volume | Legacy, **non-equivalent mount** | 0.482 s | 4.727 s | 4.895 / 5.191 s | 0/10 |
| Initialized volume | Kiri 0.2.2 | 0.082 s | 3.480 s | 3.718 / 3.756 s | 0/10 |

Create-only is `compose create`; the subsequent Compose wait includes starts,
dependencies and health. It must not be described as isolated Docker start time.
Independent API/web observations poll every 50 ms with bounded HTTP timeouts and
can lag actual readiness. These small samples do not establish tail latency.

All engines requested two vCPUs and 4096 MiB. Native reports 4294967296 bytes and
retains Core dynamic memory. Legacy reports 4139835392 guest-usable bytes. Kiri
reports `MemTotal=0`; its actual ceiling cannot be confirmed from this API, so
strict memory equivalence remains unverified. No observed container reported
`OOMKilled`. Native guest `oom_kill` was zero at readiness and after recreation;
pressure observations and host load are retained in the diagnostic receipts.

Native does not beat Kiri’s Compose median by 10%, and its observed maxima are
worse. **Superiority is not qualified**, even apart from the invalid legacy mount
and unverified Kiri memory ceiling. A valid legacy host export is required before
repeating a fully matched three-engine qualification.

## Minimal-container results

[Individual minimal samples](minimal.json) measure create/start of `/bin/true`,
with images materialized before timing; they do not measure application readiness.
Three samples were taken for each lane per engine, with 15-second case deadlines.

| Engine | No bind median | Read-only bind median | Failures |
|---|---:|---:|---:|
| Native | 68.6 ms | 37.0 ms | 0/6 |
| Legacy | 317.6 ms | unavailable | 3/6, missing host source |
| Kiri | 41.4 ms | 41.8 ms | 0/6 |

All minimal cases cleaned up, including the three rejected legacy bind cases.
The first comparison harness attempt incorrectly treated TCP TIME_WAIT as an
active port owner; it was discarded, corrected with address reuse in the bind
preflight, and not counted as engine failures or accepted timing samples.

## Validation and reproduction

- Swift build/test compilation through the native SwiftPM build system passed.
  [35 focused Swift tests](final-swift-tests.log) passed in 1.295 seconds including
  the runner. This includes configuration, profile behavior and the screenshot.
- [104 Native Docker tests](final-rust-tests.log) passed in 1.428 seconds including
  the runner; authorization and enlarged-frame regressions are included.
- Four guest wire regressions passed in 0.344 seconds including the runner.
- [CLI profile isolation/add/list/remove](final-cli.log) passed in 1.797 seconds.
- Release host/guest builds, app staging and deep/strict ad-hoc signature
  verification passed. No candidate was installed or released.
- `cargo fmt --all --check`, Python Ruff checks for all three changed benchmark
  files, Python syntax parsing and `git diff --check` passed.
- Strict Rust Clippy is blocked by [two existing guest warnings](compose-clippy.log)
  under the available newer toolchain: deprecated `fetch_update` in `server.rs`
  and constant `chunks_exact` in `handshake.rs`. Assertions and lint rules were
  not weakened. This is an outstanding validation gap.
- `graphify update .` rebuilt the local AST graph. Generated graph files are not
  part of this feature diff.

Run `benchmarks/native-fresh-buildx.py --chum-mem-project PROJECT --service-images
ARCHIVE` with the staged `--app`, explicit Docker/buildx/Compose paths,
`--memory-mib 4096` and a new ExternalSSD `--evidence` path. It uses a fresh private
home, stops its owned daemon, verifies production unchanged, and enforces the
approved 180-second total budget with cleanup reserve. No real `.env` is loaded.

`benchmarks.compatibility.startup_comparison.compare` and `minimal` accept already
owned isolated fixture records (`name`, `endpoint`, `config`, `peer_pid`). They
verify scratch socket ownership/peer identity before mutation, use the same
archive and clients, rotate sample order, preserve initialized volumes only
between warm cases, and clean up all comparison volumes. The content proof runs
after timing so it cannot prewarm image preparation. Fixture startup/shutdown
must also remain bounded and owned by the foreground caller.

Raw command logs and disposable credentials were excluded from committed
receipts. The user’s running Conjet, containers, Docker context and startup
registrations were unchanged. Generated test/build data is removed after evidence
is retained; source commits and this report remain available through the PR.
