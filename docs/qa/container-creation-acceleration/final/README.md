# Container creation acceleration — final matched results

PR #55 remains draft. The selected changes are runtime-dispatched Linux ARM64 SHA
and bounded call-local parsed ancestry reuse; miniz_oxide remains selected. The gzip
candidate was measured and not adopted. Persistent no-replay indexing and EROFS are
explicitly deferred at their integrity/prerequisite gates. This report measures
container creation only, not Compose up, process start, readiness or full startup.

See the [stream-send investigation and numbered color legend](stream-send-investigation.md).
Charts now distinguish send (01 blue), verified completion (02 orange), and final
binding (03 green); timings and raw evidence are unchanged.

## Matched conditions and outcomes

All 42 final fixtures passed: three alternating parent/candidate pairs for each of
two image workloads and three cache states (36 detailed runs), then six same-binary
candidate trace-off controls. Each run has its own approved 180-second total limit,
including setup and verified cleanup. Runs were serial; no builds or graph refreshes
ran concurrently. Every receipt reports unchanged production. No application
container was started. Containers were inspected in `created` state and event
history had no starts. Image, tool and binary consistency was checked across every
cohort; [identities.json](identities.json) records exact hashes.

Parent is the CC-001 instrumented baseline (software guest SHA); candidate is the
CC-004 guest (hardware-dispatched SHA plus bounded ancestry cache). Host binaries
and client tools are byte-identical across the matrix. Both use two vCPUs, the
same 4096 MiB ceiling and unchanged dynamic memory policy. Fresh disks are used for
every fixture. Reuse preparation/import happens separately and remains in raw
receipts and `runs.csv`; restart additionally replaces the VM and verifies the
persisted bindings and a changed boot identity. No metadata-cache benefit is
assumed across restart.

### Complete Compose create latency

Values are seconds: median [minimum–maximum] over three samples. These include
Compose client orchestration and the observation proxy. They are not the sum of
per-container medians.

| Workload / state | Parent | Candidate |
|---|---:|---:|
| shared / cold | 14.638 [14.163–15.150] | 11.290 [11.165–12.162] |
| shared / reuse | 0.233 [0.228–0.233] | 0.227 [0.226–0.233] |
| shared / restart | 0.240 [0.228–0.242] | 0.245 [0.241–0.248] |
| unique / cold | 11.415 [11.360–11.652] | 7.875 [7.858–7.914] |
| unique / reuse | 0.176 [0.175–0.192] | 0.178 [0.177–0.178] |
| unique / restart | 0.171 [0.167–0.215] | 0.207 [0.195–0.267] |

Observed cold-create median reductions are 22.9% shared and 31.0% unique in this
matched cohort. Three samples do not establish confidence intervals or p99. Reuse
is essentially unchanged. Unique restart reuse has a higher candidate median
(0.207 versus 0.171 seconds) and wider range; no reuse improvement is claimed.
The host path uses already installed bindings and has no correlated guest
preparation requests during these reuse creates. Its timing variation is not
attributed to guest hashing or HVF/kernel behavior.

Import remains visible and was not moved into an excluded phase:

| Workload | Parent import median | Candidate import median | Parent import+create median | Candidate import+create median |
|---|---:|---:|---:|---:|
| shared | 6.929 s | 7.038 s | 21.567 s | 18.701 s |
| unique | 7.413 s | 7.598 s | 18.828 s | 15.456 s |

### Per-container cold creation

Owner spans start after HTTP parsing and end before response serialization/write.
The independently timed client is the bounded observer's upstream HTTP connect/
request through full response read; Compose buffering/proxy overhead remains in
CLI create time. Client-minus-owner is a duration difference, not clock alignment.
All values below are medians in seconds.

| Workload / image | Parent owner | Candidate owner | Parent client | Candidate client |
|---|---:|---:|---:|---:|
| shared / pgvector/pgvector:pg18 | 6.412 | 5.030 | 6.413 | 5.031 |
| shared / chum-mem-api:latest | 2.045 | 1.389 | 2.046 | 1.389 |
| shared / chum-mem-worker:latest | 0.614 | 0.540 | 0.614 | 0.540 |
| shared / chum-mem-web:latest | 5.944 | 4.594 | 5.944 | 4.595 |
| unique / pgvector/pgvector:pg18 | 4.655 | 3.042 | 4.656 | 3.043 |
| unique / chum-mem-api:latest | 2.040 | 1.176 | 2.041 | 1.176 |
| unique / chum-mem-worker:latest | 3.031 | 2.564 | 3.033 | 2.565 |
| unique / chum-mem-web:latest | 4.626 | 3.559 | 4.627 | 3.559 |

[containers.csv](containers.csv) retains all 144 per-container rows, exclusive host
phase coverage and independent client durations. [schedules.csv](schedules.csv)
separates owner arrival gaps, overlap/concurrency and envelope from CLI duration.
Owner arrivals are server-side proxies after parsing, not Compose send timestamps.
[guest-phases.csv](guest-phases.csv) retains exclusive guest coverage and nested
CPU/wall/count/byte totals. Stream transfer, decode/extraction and backpressure
overlap; nested guest totals are never added to host wall coverage. Guest clocks
are not aligned to host or client origins. Missing HTTP boundaries stay explicit.

### Targeted CPU and bytes

The following are nested work CPU medians, not additive wall contributions:

| Workload | Parent compressed hash | Candidate compressed hash | Parent DiffID hash | Candidate DiffID hash | Parent parent-tree work | Candidate parent-tree work |
|---|---:|---:|---:|---:|---:|---:|
| shared | 0.988 s | 0.186 s | 2.957 s | 0.498 s | 2.401 s | 2.295 s |
| unique | 3.760 s | 0.676 s | 3.584 s | 0.642 s | 0.000 s | 0.000 s |

Shared verified compressed/decoded bytes remain 321,317,203 / 1,010,710,528;
unique remains 1,143,623,680 / 1,143,623,680. The hashing CPU reduction supports
SHA acceleration as the principal measured mechanism. The separate CC-004 pair
reduced receipt parses from 1,248 to 1,020 but did not establish a total-create
benefit. The final combined cohort does not isolate the cache's causal contribution.
Its conservative cache charge is bounded to 8 MiB per reconstruction call; those
charges are not measured RSS. Validation, alias/type/whiteout semantics and durable
publication remain in place.

### Same-binary trace controls

| Workload / state | Detailed candidate median | Single trace-off control | Difference |
|---|---:|---:|---:|
| shared / cold | 11.290 s | 10.505 s | +0.785 s |
| shared / reuse | 0.227 s | 0.242 s | -0.015 s |
| shared / restart | 0.245 s | 0.241 s | +0.004 s |
| unique / cold | 7.875 s | 7.355 s | +0.520 s |
| unique / reuse | 0.178 s | 0.249 s | -0.071 s |
| unique / restart | 0.207 s | 0.174 s | +0.033 s |

These are observations against one later off control per state/workload, not a
precise causal overhead estimate. Reuse differences can be negative. The host
sampler is identical in both modes; guest detailed sampling exists only when
profiled requests occur. No unrecorded extra repetitions were selected for a win.

### Memory and host CPU

Cold scope includes import, create, inspection and cleanup; it excludes application
startup. Reuse host samples exclude their separately recorded preparation. Sampled
peaks occur at different times and cannot be added across processes or domains.

| Workload / build | Cold sampled RSS median | Cold footprint median | Host process CPU median |
|---|---:|---:|---:|
| shared / parent | 2.467 GiB | 2.449 GiB | 23.720 s |
| shared / candidate | 2.319 GiB | 2.300 GiB | 19.770 s |
| unique / parent | 4.301 GiB | 4.658 GiB | 24.850 s |
| unique / candidate | 4.141 GiB | 4.124 GiB | 18.860 s |

All host resource observations report zero sampling errors/dropped samples. Guest
cold process/global memory peaks are in `runs.csv`; they are not request-owned
allocations or a reconciliation of host VM residency. Detailed reuse creates have
no profiled guest preparation work, so guest CPU/disk/memory are unmeasured in that
phase, not zero. Earlier preparation observations are not relabeled as reuse work.

Dynamic target changes and compression differed between samples despite identical
policy and capacity ceiling. One shared candidate peak was below 1 GiB while other
samples were much higher. The raw observations retain target minima/maxima and
compression-at-peak. These variations and the sampled scope prevent a causal
no-memory-regression conclusion; the prior memory attribution gate stays open.
Do not compare these create-only peaks directly with historical full-startup peaks.

## Timeline previews

Representative actual sample 2 is shown, not a synthetic median timeline. Every
sample has SVG and PNG under [timelines](timelines/). Cold axes are fixed at 20 s;
reuse/restart axes are separately fixed at 0.5 s across both builds and workloads.

![shared cold parent, sample 2](timelines/final-shared-cold-parent-2-detail.png)

![shared cold candidate, sample 2](timelines/final-shared-cold-candidate-2-detail.png)

![shared reuse parent, sample 2](timelines/final-shared-reuse-parent-2-detail.png)

![shared reuse candidate, sample 2](timelines/final-shared-reuse-candidate-2-detail.png)

![shared restart parent, sample 2](timelines/final-shared-restart-parent-2-detail.png)

![shared restart candidate, sample 2](timelines/final-shared-restart-candidate-2-detail.png)

![unique cold parent, sample 2](timelines/final-unique-cold-parent-2-detail.png)

![unique cold candidate, sample 2](timelines/final-unique-cold-candidate-2-detail.png)

![unique reuse parent, sample 2](timelines/final-unique-reuse-parent-2-detail.png)

![unique reuse candidate, sample 2](timelines/final-unique-reuse-candidate-2-detail.png)

![unique restart parent, sample 2](timelines/final-unique-restart-parent-2-detail.png)

![unique restart candidate, sample 2](timelines/final-unique-restart-candidate-2-detail.png)

## Decisions, targets and remaining gates

- CC-001: create-only isolation and client correlation implemented and verified.
- CC-002: Linux-only runtime SHA dispatch retained; known vectors, digest/DiffID,
  malformed/cancellation checks and matched creation evidence passed.
- CC-003: zlib-rs not adopted; lower decode CPU did not produce a total-create win.
- CC-004: bounded ancestry reuse retained, with fewer parses and unchanged validation;
  its independent total-create/memory benefit remains unestablished.
- CC-005: no persistent no-replay index shipped. The written integrity contract lacks
  a qualified immutable commitment; necessary validation remains. This criterion is unmet.
- CC-006: EROFS deferred at that prerequisite gate; running guest has no registered
  EROFS filesystem. No kernel upgrade or new storage representation was installed.
- CC-007: actual host Rust flush uses F_FULLFSYNC; actual virtio FLUSH/error tests pass.
  Specific EIO injection, in-sync/post-rename interruption and hardware power loss remain open.
- CC-008: matched create-only report complete. Memory attribution, eventual idle
  reclamation and historical unexplained EOF remain open; no retry claims a fix.

Cold <5 s and warm <1 s full-startup targets, and Kiri superiority, remain unmeasured
by this scope. Cold create itself exceeds 5 s. The proposed <100 ms prepared attachment target is also unmet in these samples:
candidate owner maxima are 105.904 ms for same-VM reuse and 123.815 ms after restart
(client maxima 106.304 / 124.298 ms). Complete four-container create is above 100 ms.
No install, merge, release, persistent service or production interruption occurred.

## Reproduction and verification

[receipts](receipts/) holds losslessly compressed exact JSON; `runs.csv` binds each
uncompressed source SHA. [matrix-index.json](matrix-index.json) preserves serial
order and all 42 outcomes. `profiles` retains all 36 analyses. The report generator
rejects missing/duplicate cases, overlapping runs, changed capacity/hashes/images,
failed cleanup, trace loss and host sampler loss.

```sh
python3 -B benchmarks/report-container-creation.py \
  --receipts docs/qa/container-creation-acceleration/final/receipts \
  --index docs/qa/container-creation-acceleration/final/matrix-index.json \
  --identities docs/qa/streamed-layer-preparation/identities.json \
  --output /Volumes/ExternalSSD/dev_workspace/tmp/conjet-create-report
```

Requires the existing `rsvg-convert` executable. Generated copies belong on ExternalSSD.
Focused checks, Rust builds and limitations are recorded in CC-001–007. Final
report reproduction, Python checks, lint, visual review and owned scratch cleanup
are recorded in `validation.json` before final publication. No full compatibility
suite or startup/readiness benchmark was rerun for this report.

Each measured fixture used `benchmarks/native-fresh-buildx.py` with the matching
staged app, pinned Docker/Compose/Buildx paths, `--cpus 2 --memory-mib 4096`, the same
ChumMem project and service archive, `--startup-warm-samples 0 --creation-only
--creation-cache-state cold|reuse|restart --startup-tracing detail|off
--sample-native-memory`. Exact order is in `matrix-index.json`; parent/candidate
order reverses for sample 2. Parent/candidate guest/tool hashes must match
`identities.json`. Do not run the matrix without its documented deadline authority.
