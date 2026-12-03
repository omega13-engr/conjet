# LAYER-001 isolated baseline

LAYER-001 baseline and attribution are complete. This is a diagnostic baseline,
not reusable-layer functionality, a speedup claim, or the final matched comparison.

The final instrumented release candidate used a fresh private VM disk, 2 vCPUs,
a 4096 MiB ceiling, the real read-only ChumMem migrations folder and disposable
volumes. Persistent approvals survived an isolated daemon restart. All four
ARM64 images came from a read-only Docker archive export; the archive, Compose
file, client and host/guest binary identities are recorded in the receipts.
Production resources were not restarted, changed, installed or released.

| Final single sample | Seconds |
| --- | ---: |
| Image import | 9.181 |
| First-use Compose readiness | 13.146 |
| Import plus first-use readiness | 22.326 |
| Entire fixture including setup/cleanup | 33.846 |

[Final receipt](baseline-final.json) includes the samples, health probes, ten
container events with nonempty IDs, OOM observations, five root-mount timings,
verified host-bind content, persistent approval, complete guest teardown, reaped
children and unchanged production. The 180-second startup deadline begins before
fixture setup and reserves 15 seconds for cleanup. Ordinary focused tests keep
15 seconds. No health/readiness assertion was shortened.

[Older-guest receipt](fallback-baseline.json) uses the same new host and installed
older guest in a disposable package. That guest does not contain the v2 binary
upload capability, so the host uses bounded JSON transfers. First-use readiness
was 31.985 seconds; the complete fixture took 52.406 seconds. Host-bind equality,
readiness, cleanup and production checks passed. This verifies compatibility;
it is not a matched performance comparison.

## Where the work goes

[Exact timing totals](timing-summary.json) and per-operation records distinguish
host and guest monotonic durations. They are nested/overlapping spans: do not sum
all rows, or subtract host and guest timestamps.

- Host stored 321,349,097 unique blob bytes and reused 44,739,230 blob bytes.
- Host decompression plus DiffID hashing took 4.222 seconds across 33 layer
  visits; archive entry parsing took 0.055 seconds, and layer application 0.371.
- Whole-image flattening took 2.118 seconds and package synchronization 0.076.
- Four whole-image transfers moved 1,123,619,928 bytes in 6.935 host seconds.
- Guest hashing consumed 3.461 seconds, spool writes 0.313, metadata validation
  0.125, filesystem extraction 1.307 and publication rename 0.000059.
- Guest publication currently performs **no durability sync**; the response
  explicitly records `sync_performed: false`. LAYER-003 must add durability.
- Host create-ledger wait totaled 2.456 seconds; five guest root mounts totaled
  0.000584 seconds. These observations support targeting repeated content work
  and serialized preparation before considering kernel changes.

Host load is preserved in the receipts. This single baseline cannot establish
statistical performance, CPU or peak-memory superiority over Kiri.

## Corrections and verification

The harness now reads `Actor.ID` with legacy `id` fallback. Probe history changes
are captured even while health status stays unchanged. Output payloads and event
attributes are excluded from these observations.

The first instrumented run failed because a new root-mount timing notification
used the helper control socket after stdin replacement. The callback now runs
immediately after mounting, before stdin replacement/descriptor closure. A final
run with the rebuilt guest passed. Its cleanup also initially exposed an overly
short graceful-stop allowance; the startup lane now uses eight seconds plus a
two-second wait within the unchanged total deadline. Failed-run processes were
reaped and its temporary root removed. Failed/intermediate samples were excluded
from the final receipt and are not counted as passing qualification.

152 native Rust tests and four Python observation regressions passed under
process-group deadlines; [Rust](native-tests.log) and [Python](python-tests.log)
logs include elapsed time and cleanup. Release host, Linux guest, Swift app and
ad-hoc package builds passed, as did deep/strict signature verification, Rust
formatting, changed Python-file linting and diff checks. Linux strict Clippy has
one unchanged `exec_fixture::execute` argument-count diagnostic; see
[diagnostic](guest-clippy.log). The native-cold harness also has an unchanged
broad exception receipt handler flagged by Ruff. No lint rule was disabled.
`graphify update .` completed. These changes expose diagnostics without a new UI
surface, so the runtime receipts are the meaningful E2E evidence; no screenshot
is claimed as a live runtime check.

## Reproduction

Build the release host and Linux guest from this revision, then stage with
`build-support/stage-macos-app.sh --swift-build-system native` and the verified
NativeCore assets. Keep build outputs and the staged app under ExternalSSD.
Run `benchmarks/native-fresh-buildx.py` with explicit `--app`, `--docker`,
`--buildx`, `--compose`, `--chum-mem-project`, `--service-images`,
`--cpus 2 --memory-mib 4096 --startup-warm-samples 0` and a new ExternalSSD
`--evidence` path. It creates/removes its own scratch home and VM disk. Do not
point a fixture at production sockets or volumes.

Next: LAYER-002 host layer preservation, followed by durable guest snapshots,
bounded/cancellable preparation, snapshot-backed launch, full ChumMem integration
and the matched three-fresh/ten-warm Kiri qualification. Those remain unimplemented.
