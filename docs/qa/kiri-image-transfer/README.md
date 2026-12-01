# Binary image transfer and Kiri comparison

Measured on the same ARM64 macOS host on 2026-12-01. Baseline is Conjet
`1f2f20e` (negotiated 11 KiB JSON/base64 image writes). The candidate adds
negotiated binary image upload; no application or Compose health settings change.

## Results

| Metric | Previous Native | Binary Native | Kiri 0.2.2 |
|---|---:|---:|---:|
| First-use Compose median / max (3 fresh VMs) | 26.880 / 27.142 s | **13.388 / 14.227 s** | 9.701 / 9.850 s |
| Warm Compose median / max (10 restarts) | 2.889 / 3.872 s | **2.914 / 3.916 s** | 3.716 / 3.739 s |
| Image-load median | 9.201 s | 9.487 s | 1.646 s |
| Import + first-use median | 36.343 s | **22.742 s** | 11.399 s |
| HTTP-verified first-use median | 26.890 s | 13.400 s | 9.726 s |
| HTTP-verified warm median | 2.895 s | 2.922 s | 3.732 s |
| Accepted stack samples passing | 13/13 | 13/13 | 13/13 |

Binary transport reduces the first-use median by **50.2%** versus the previous
Native implementation. Import plus first use improves **37.4%**. Warm timings are
essentially unchanged versus Native baseline (median +25 ms).

Against Kiri, Native's warm median is **21.6% lower**, but its warm maximum is
**4.7% higher**. Native's first-use median remains **38.0% higher**, and import
plus first use takes about twice as long. Therefore the overall superiority
requirement, including a no-worse maximum, **is not met**. This remains a draft
qualification, not a claim that Conjet is faster overall.

See [summary and exact samples](summary.json), [baseline receipts](baseline.json),
[candidate receipts](native.json), and [Kiri receipts](kiri.json). All accepted
fixtures verified the real host migration hash, reported no OOM kills, and
completed cleanup with production unchanged. Kiri's actual running configuration
was 2 CPUs / 4096 MiB on every sample. Binary hashes and image content IDs identify
the tested artifacts; [Kiri identity](identity.json) records the official binary.

A preliminary run failed on an HTTP disconnect immediately after Compose
readiness. The observer now handles HTTP protocol errors and final checks retry
within a bounded window. All final rounds were rerun with that identical harness;
the preliminary results are excluded. A separate prequalification run was
intentionally canceled when rejecting the compression experiment. Both cleaned
up successfully. These exclusions are recorded in [discarded attempts](discarded.json).

The next architectural target is avoiding full-image flattening/copying and
reusing content-addressed layers between images. The source audit supports this
hypothesis, but this report does not claim an unmeasured layer-store improvement.

## What Kiri does

Audited official Kiri **0.2.2**, source commit
`686bffa5f38ba6ecc3d086c36ec7148cd7fb976a`, matching the measured release:

- [VM link](https://github.com/libracoder/kiri/blob/686bffa5f38ba6ecc3d086c36ec7148cd7fb976a/crates/kiri/src/daemon/vmlink.rs)
  sends raw layer bytes after a typed header, avoiding base64 bulk encoding.
- [Guest layer store](https://github.com/libracoder/kiri/blob/686bffa5f38ba6ecc3d086c36ec7148cd7fb976a/crates/kiri-init/src/linux/layers.rs)
  receives a bounded stream, unpacks it, syncs, and publishes it by rename with a
  completion marker. Layers persist and can be reused between images.
- [Engine](https://github.com/libracoder/kiri/blob/686bffa5f38ba6ecc3d086c36ec7148cd7fb976a/crates/kiri/src/daemon/engine.rs)
  serializes missing-layer uploads under its layer mutex. This is not evidence
  of parallel image uploads. Guest processes use namespaces/cgroups and overlay
  roots without a Docker daemon in the guest.
- [Resource API](https://github.com/libracoder/kiri/blob/686bffa5f38ba6ecc3d086c36ec7148cd7fb976a/crates/kiri/src/daemon/api.rs)
  exposes `/kiri/resources`. Its actual running capacity resolves the previous
  report's uncertainty from Docker `MemTotal=0`.

No Kiri implementation code was copied. Conjet's new protocol follows its own
existing authenticated stream and copy-upload conventions.

## Change and bounds

The guest advertises `native_image_binary_4m_v1`. A kind-41 header carries boot
identity, connection-owned transfer ID, expected offset, length (1–4 MiB), and a
1–1000 ms I/O budget. The guest validates authorization, generation, ownership,
remaining transfer size and offset before allocating a buffer or sending READY.
The host validates the correlated READY before writing raw bytes and checks the
correlated final offset acknowledgment. Reads occur outside the global ledger.

Existing complete-package SHA verification and commit publication remain in
place. Truncated reads/timeouts close the connection, whose lease removes the
pending spool. Older guests continue negotiating 11 KiB or original 8 KiB writes.
Buffers are bounded; no new background process or persistent registration exists.

This reduces protocol overhead but does not implement Kiri's layer reuse model.
Conjet still flattens packages on host import and materializes complete images in
the guest. The cold create ledger and guest's single pending transfer still
serialize independent cold image preparations.

Pilot experiments: raw 256 KiB chunks completed first startup in 13.70 s; raw
4 MiB chunks in 13.96 s. A tested deflate variant took 21.49 s and was removed.
These single runs do not establish a chunk-size advantage; the accepted change
is binary transport, not a claim that 4 MiB beats 256 KiB.

## Method

Each engine gets three separate fresh VM disks. Each fixture imports the same
four ARM64 image IDs from one local Docker archive, measures its first Compose
create/up-to-healthy, then restarts initialized database volumes. The three
fixtures contain 4, 3 and 3 warm samples (10 total). Engine order rotates across
rounds. Only one test VM runs at a time. VM boot is outside image-load and Compose
timing; image load is reported separately and added to first startup for an
import-to-ready comparison. That sum excludes the small identity-check interval
between the two measured phases.

All engines use two vCPUs, 4096 MiB, the same Docker CLI/Compose plugin and the
unchanged ChumMem Compose file. API/web are observed independently every 50 ms;
transient HTTP disconnects retry only within a two-second verification
window per endpoint after Compose returns. Observed readiness can lag true readiness. The
report includes both Compose completion and HTTP-verified completion. Image
identity, host bind content SHA, actual Kiri resources, OOM flags, guest pressure,
host load and fixture cleanup are retained. Credentials are disposable and are
omitted from retained evidence.

The approved isolated-startup exception permits 180 seconds per complete fixture,
including setup and teardown. Focused unit cases retain the normal 15-second
limit. Production runtime/configuration is checked before and after each fixture.
These small samples describe this workload and host, not general tail latency.

## Reproduction

Build release host/guest binaries and stage each app with
`build-support/stage-macos-app.sh`; baseline uses `1f2f20e`. Keep build outputs and
all fixtures under `/Volumes/ExternalSSD/dev_workspace/tmp`.

```sh
python3 -B benchmarks/native-fresh-buildx.py \
  --app "$candidate_app" \
  --chum-mem-project "$chum_mem_project" \
  --service-images "$same_four_image_archive" \
  --startup-warm-samples 4 --memory-mib 4096 \
  --docker /opt/homebrew/bin/docker \
  --buildx /opt/homebrew/lib/docker/cli-plugins/docker-buildx \
  --compose /opt/homebrew/lib/docker/cli-plugins/docker-compose \
  --evidence "$qa_root/native-1.json"
```

Repeat with warm counts 3 and 3, each invocation using a new isolated fixture.
The helper enforces the 180-second setup-to-cleanup deadline. Apply the same
harness's `compatibility.first_use_startup.measure` to an owned official Kiri
0.2.2 endpoint. Kiri was launched with the repository's foreground
`build-support/run-kiri-speedup.py` helper, a fresh private data/socket/config root,
`KIRI_CPUS=2`, `KIRI_MEMORY_MIB=4096`, no Finder integration and private proxy ports.
The Docker command hook invoked `measure` rather than `info`, under the same
180-second preparation deadline; it used the same external Docker/Compose paths
as Native. Kiri's `/kiri/resources` was checked on every sample. Do not point this
harness at the user's normal runtime or reuse a VM disk for first-use samples.

## Validation and limits

- `cargo test --workspace --no-run` compiled the host tests; deadline-wrapped
  test binaries passed **113 Native tests** in 1.826 s including runner overhead
  and **5 wire tests** in 0.392 s. See [Native log](native-tests.log) and
  [wire log](wire-tests.log). New coverage checks bounded headers, exact binary
  payload preservation, incorrect READY IDs/offsets, missing final acknowledgments
  and incorrect completion offsets.
- Release host/ARM64 Linux guest compilation, Swift release staging with the
  native build system, and deep/strict ad-hoc signing verification passed.
- [Full ChumMem workflow](functional.json) passed: database extension and port,
  1 GiB shared memory, API/web readiness, MCP, ingest, worker completion, retrieval,
  repository graph/context, and persisted data across recreation. Shared-folder
  approval survived daemon restart.
- [New host with previous guest](older-guest-fallback.json) passed the same full
  workflow using negotiated JSON fallback. Its startup was 29.48 s, consistent
  with exercising the older transfer path rather than the new binary path.
- `cargo fmt --all --check`, Ruff on both changed Python files, and
  `git diff --check` passed. `graphify update .` completed successfully.
- `cargo clippy --workspace --all-targets -- -D warnings` remains blocked:
  the available Rust 1.100 toolchain reports existing `fetch_update` deprecation,
  `chunks_exact` lint, and macOS test-only dead-code warnings in guest modules.
  See [Clippy output](clippy.log); the unchanged baseline reproduces the
  [same diagnostics](baseline-clippy.log). No lint rules were weakened.

No Swift UI changed in this follow-up; the internal transfer protocol has no
meaningful screenshot target. Runtime integration receipts validate the affected
behavior. Earlier shared-folder UI screenshots remain in the preceding report.
The cold-start and maximum-latency target remains unmet; no candidate was installed
into the user's running app and no production runtime was interrupted.

[Cleanup verification](cleanup.json) found no remaining owned runtime processes.
