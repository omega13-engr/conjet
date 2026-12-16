# Compose Dockerfile loading on fix/overall

Measured on 2026-12-16 using isolated native ARM64 profiles on the same M1 Pro as the [startup measurements](native-build-startup-3.2.2.md). The baseline includes those earlier performance changes on top of `7179523`. The candidate also supports shared Dockerfile sessions, retries a closed worker connection sooner and clones packaged OCI layers on APFS before verifying them. Both used the same guest, daemon and QA app shell. The signed release remains on hold.

## Reproduction

Three services shared one directory. Web used `Dockerfile`. API and worker used `Dockerfile.rust`. Each 806-byte recipe built from scratch, copied a marker and wrote a unique service label from a build argument. A monotonic clock timed the Docker CLI from launch through exit. A reader recorded each progress line as Compose wrote it. The engine was ready at launch and its BuildKit worker was cold. The immediate second invocation reused the worker. Each case had a fresh private VM and a 15-second limit including setup and cleanup.

The gateway rejected the extra gRPC `Control.Session` request while all three solves referenced its ID for their local inputs. BuildKit waited for the missing session, then fell back to another session. The small transfer itself finished within one progress tick. Compose printed the earlier service first and the web line after the wait. The steps overlapped, so adding their durations would count the same wait twice.

## Results

Five pairs alternated which build ran first. Times are seconds. BuildKit displays tenths of a second per step. A displayed zero is below its reporting precision.

| Measurement | Baseline median | Patched median |
| --- | ---: | ---: |
| First Dockerfile line for any service | 2.543 | 2.461 |
| Web Dockerfile line | 7.554 | 2.461 |
| Longest reported Dockerfile step | 5.0 | 0.0 |
| Cold command through exit | Timed out in all five cases | 2.561 |
| Immediate rebuild to first Dockerfile line | Unavailable | 0.252 |
| Immediate rebuild through exit | Unavailable | 0.312 |

All five baseline cases reached the Dockerfile completion lines and ran out of work time in subsequent input loading. All patched builds and rebuilds completed. Output inspection checked all three service labels after each cold build. Each runner confirmed cleanup and unchanged production state.

| Round | First line before | Web before | First line and web after | Cold exit after | Rebuild exit after |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 2.8449 | 8.0082 | 2.5722 | 2.7197 | 0.3199 |
| 2 | 2.5433 | 7.5539 | 2.4443 | 2.5464 | 0.3119 |
| 3 | 2.6210 | 7.6363 | 2.4868 | 2.5939 | 0.3133 |
| 4 | 2.5214 | 7.5376 | 2.4605 | 2.5614 | 0.3123 |
| 5 | 2.3692 | 7.5343 | 2.4585 | 2.5566 | 0.3121 |

## Regression checks

Run the registry-free equivalent with a private staged app. The fixture uses compact recipes, names the second file `Dockerfile.worker` and reports each timing in the case receipt.

```sh
python3 -B benchmarks/docker-compatibility.py --app "$isolated_app" \
  --case compose-shared-context --case FIX-008 --case DC-063 \
  --case DC-065 --case DC-066 --case DC-061 --case buildx-bake \
  --case compose-amd64 --case compose-build-metadata \
  --case docker-build-metadata --case ubuntu-metadata --case native-run
```

All 12 cases passed on the final build. The shared-context check reached the web line at 2.74 s and finished the command at 2.84 s. The 17-target case finished in 10.33 s including setup and cleanup. A separate gateway test closed the first worker connection before its HTTP/2 preface. Discovery recovered in 0.10 s with the new transport settings, compared with 1.00 s with the previous production defaults. The test injected the disconnect, so this comparison measures recovery time only.

## Dockerfile frontend

A second comparison held the session and worker fixes constant and varied only how the mirror fetched large layers. API and worker used `# syntax=docker/dockerfile:1.7`. Each pair used fresh profiles and the public registry. The frontend layer was about 11.24 MB. The candidate streamed directly to the mirror’s existing digest writer over a pooled connection. Both variants in this comparison used one 8 MiB layer buffer and a single file stream.

| Pair | Separate transfer, frontend step | Pooled transfer, frontend step | Separate transfer, full command | Pooled transfer, full command |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1.5 s | 0.9 s | 6.0793 s | 5.4753 s |
| 2 | 1.4 s | 0.9 s | 5.6016 s | 5.7731 s |
| 3 | 1.5 s | 0.9 s | 5.8474 s | 5.3985 s |

The network was uncontrolled. Frontend layer time fell in every pair. Full command time increased in the second pair, where image config resolution took 2.3 s with pooling and 1.6 s without. The earlier five-pair test needed no registry and preceded this transfer change.

## Final mixed build and limits

The final mirror can use the idle buffer slot for a second file stream. It still permits at most two simultaneous layer transfers and one buffered layer. A local regression test transferred 56 MiB over loopback into a streaming sink. Another checked that a second file stream occupies the free slot, blocks a third transfer and returns the slot on completion.

The original project was unavailable. A synthetic cold Compose project combined `node:25-alpine` for web with `docker/dockerfile:1.7` for API and worker. The first Dockerfile lines appeared at 2.69 s and BuildKit reported 0.0 s for both steps. Both lookups reported 1.8 s. The frontend layer took 0.9 s and both scratch services finished exporting. The Node pull had a 56.04 MB layer outstanding when the work budget expired after 9.47 s. Including startup and cleanup, the case ran for 12.84 s. This run gives no full Node build time.

The gateway tests cover source-only capabilities, duplicate IDs, capacity, cancellation in both directions and normal image export. The VM and memory policies, worker expiry and release settings are unchanged by this follow-up. There is no changed GUI surface. The evidence comes from CLI progress, exported image labels and lifecycle checks.
