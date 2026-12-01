# Reusable OCI layer comparison — 2026-12-01

The implementation is functionally exercised, but **performance superiority is not qualified**. All final measured fixtures passed; Conjet missed the cold, combined and warm-maximum gates on both workloads. Candidate source: `2933b71` (with the preceding layer implementation commits).

## Matched results

Seconds; medians except the warm maximum. Each row includes three fresh VM disks and ten warm starts.

| Workload | Engine | Import | Cold Compose | Import + cold | Warm median | Warm max |
|---|---|---:|---:|---:|---:|---:|
| shared | Conjet Native | 7.068 | 22.883 | 29.998 | 3.891 | 3.909 |
| shared | Kiri 0.2.2 | 1.701 | 8.852 | 10.631 | 3.695 | 3.711 |
| unique | Conjet Native | 7.611 | 25.542 | 33.144 | 3.868 | 3.912 |
| unique | Kiri 0.2.2 | 2.907 | 8.949 | 11.856 | 3.685 | 3.697 |

There were **12/12 passing fresh-disk fixtures, 40/40 passing warm starts, zero timeouts, explicitly false OOM flags for all inspected containers, and successful owned-process/socket cleanup**. Production snapshots were unchanged. Individual samples, health checks, event IDs, guest memory observations, hashes and cleanup results are in the adjacent per-fixture JSON files. `summary.json` retains every duration sample, medians, maxima and timing totals. These counts apply to the final series, not the rejected attempts described below.

## Method and scope

The engines ran serially in Kiri/Conjet pairs on the same host, with disposable ExternalSSD homes, disks and volumes. Both used ARM64 images, two vCPUs, a 4096 MiB guest ceiling, Docker CLI 29.10.1 and identical external Docker/Compose binaries. Each workload had identical image IDs across engines; Docker and Compose version identities were checked across all six fixtures. Docker negotiated API 1.47 with Kiri and 1.44 with Conjet. The Kiri running resource endpoint verified the actual CPU/memory settings. The real ChumMem migrations share was read-only and its file content was verified. No production VM, socket or container was restarted.

Each isolated fixture had the approved 180-second wall-clock limit including setup and cleanup. Warm counts were 4, 3 and 3 across the three disks. Cold/warm timings cover `compose create` plus `compose up --wait`; separate API/web readiness verification is retained as `verified_ready_seconds`. Combined time is import plus cold Compose, preserving the existing baseline definition. Engine startup precedes measurement for Conjet; Kiri lazily boots during its first import, which remains included in its import duration. The comparison is an observed serial sample set, not a statistical guarantee.

The shared archive SHA-256 is `9d039874b803fcb4e6a80172f56e32bd62a910a7980fd90ab47074527f4ca649`. The unique archive SHA-256 and construction receipts are in `unique-workload.json`. `benchmarks/unique-layer-archive.py` uses the existing validated filesystem history to emit one distinct, uncompressed flat layer per image. Thus this workload changes compression/history as well as sharing; differences between workloads must not be attributed solely to deduplication. Both engines receive exactly the same archive within each workload.

## Content work and resources

Conjet transferred **321,349,097 unique content bytes** for the shared workload, with **44,739,230 bytes reused** during host import. The old whole-image baseline transferred 1,123,619,928 bytes. The unique workload transferred **1,143,627,849 bytes**, with no shared blob reuse. Those totals were identical across all three fixtures of each workload and include OCI metadata; warm starts did not add transfers.

Median aggregate guest validation/extraction/synchronization work per fixture was **8.094 / 7.797 / 0.707 seconds** for shared content and **8.358 / 5.259 / 1.257 seconds** for unique content. These are sums of process-local monotonic spans and can overlap; they must not be summed into an end-to-end latency or compared using unsynchronized clock origins. The evidence points to validation and filesystem construction as substantial remaining costs. It does not justify a kernel change.

| Workload | Engine | CPU seconds, sum of 3 fixtures | Sampled peak aggregate RSS (GiB) |
|---|---|---:|---:|
| shared | native | 100.57 | 3.912 |
| shared | kiri | 38.35 | 3.423 |
| unique | native | 122.87 | 5.056 |
| unique | kiri | 46.00 | 3.360 |

Resources cover import, all startup samples and their cleanup observations. CPU is sampled cumulative process CPU; short-lived processes can be missed. RSS is sampled every 0.5 seconds and sums resident pages across the engine process tree, so it can miss transient peaks and double-count shared pages. Kiri’s separately hosted VM is attributed as the single new Virtualization XPC service during the isolated daemon lifetime; its PID and exit verification are retained. All final runs recorded zero sampler errors. Host aggregate RSS includes VM and host-runtime overhead and is not the configured guest-memory ceiling.

Relative to the earlier single Conjet LAYER-001 sample, shared import fell from 9.181 to 7.068 seconds, but cold startup rose from 13.146 to 22.883 seconds and combined time rose from 22.327 to 29.998 seconds. The new path adds durable content/snapshot synchronization that the old guest lacked. This is a regression in end-to-end startup despite reduced transfer volume; no overall speedup is claimed.

## Reproduction and rejected attempts

Use `benchmarks/native-fresh-buildx.py --startup-warm-samples 4` with the staged candidate, `--cpus 2 --memory-mib 4096`, the four-image service archive and the real ChumMem project. Use `benchmarks/kiri-first-use.py` with the pinned Kiri app, same project/archive and `--warm-samples 4`. Repeat with new evidence paths and fresh fixtures using warm counts 3 and 3. Repeat that sequence with the archive generated by `benchmarks/unique-layer-archive.py`. All paths must remain under ExternalSSD for generated artifacts. Do not run builds or other benchmarks concurrently.

`rejected-attempts.json` preserves failed preflight/fixture attempts and the prune regression found during live race QA. The initial unique archive carried an unintended outer PAX metadata header; Conjet rejected it and the writer was corrected without relaxing archive validation. Initial Kiri port checking did not permit TCP TIME_WAIT reuse, and a later premature memory check saw zero before lazy VM boot; both harness checks were corrected. Earlier timing series using daemon-only Kiri resource samples were diagnostic and are excluded from this final series. The live race fixture also exposed the legacy removal timeout; the final candidate fixes it and passes the regression.

Keep PR #55 draft. Live ENOSPC injection and forced interruption during synchronization remain unqualified; component quota/cancellation/recovery tests do not substitute for those fault-injection cases. Unsupported xattrs retain the existing rejection policy. See `../oci-layer-launch/README.md` for functional, concurrency and older-guest evidence.
