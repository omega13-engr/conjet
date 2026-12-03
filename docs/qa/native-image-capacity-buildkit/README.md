# Native image capacity and BuildKit discovery patch

Date: 2026-12-03. Base: `e2f42dd8899fb6f9b8677470413b30c7a389fd16` (3.2.0).

## Confirmed defects

The host OCI store rejected a new manifest once its `images` directory reached 16 records. Rebuilds with different configurations consume records even when retagging the same name. Read-only production inspection found exactly 16 records, roughly 5.2 GiB in the store, and over 300 GiB available on the SSD. The error described a fixture limit, not an exhausted SSD. A separate fixed 16 GiB aggregate host-store budget was also unrelated to actual disk capacity.

Both count guards and the disk-store aggregate ceiling are removed. Admission reads available bytes using `fstatfs` on the locked store descriptor. Legacy JSON accounting, per-image and archive budgets, digest validation, atomic publication, fsync, rollback and bounded metadata remain. Image metadata validators no longer reject otherwise valid stores solely because they contain more than 16 identities. The backing disk can still fill; this does not promise unlimited images or tags.

The lazy BuildKit worker had no ready-transport wait for read-only discovery. A real gRPC fixture closes the first connection before the HTTP/2 preface and accepts the next. The old bridge fails immediately; the patch recovers for `Info` and `ListWorkers`. A permanently unavailable worker respects a 50 ms caller deadline. Discovery has a five-second maximum; `Solve` is unchanged. This establishes the controlled startup-disconnect defect, not a unique explanation for every historical EOF in production.

## Evidence

| Check | Result |
| --- | --- |
| Old image-count behavior with the new regression | Fails at the former limit; retained `capacity-before.log` |
| Patched store: 40 rebuild manifests, shared blob, retagging, reopen, duplicate reimport | Pass; 3.049 s including runner cleanup |
| Old discovery with the new tests | All three fail; retained `discovery-before.log` |
| Patched discovery and caller deadline | All three pass; 0.611 s including cleanup |
| Focused Rust registry, image metadata and BuildKit upgrade tests | 28/28 pass individually within 15 s |
| Go bridge tests, including pinned Buildx over HTTP upgrade and context/archive transfer | 11/11 pass individually within 15 s; no skipped tests counted |
| Optimized isolated runtime: import 24 images, restart VM, verify all 24 | Pass; 7.174 s total, cleanup and production preservation verified |
| Optimized isolated runtime: two real Compose builds and output-image inspection | Pass; 7.488 s total; builds 3.349 s and 0.266 s |
| Optimized Rust and Go builds, strict staged-app signature verification | Pass |
| Clippy | Exit 0 with existing warnings retained in log; not warning-free |
| Workflow actionlint and whitespace checks | Pass |

The isolated Compose file contains one service, `worker`, building `FROM scratch` and copying a proof file. It exercises the default BuildKit path and image import without a registry dependency. It is not a full ChumMem rebuild, performance comparison, or broad Docker compatibility qualification.

The runtime tests use an isolated copy of installed 3.2.0 with the optimized patched host runtime and bridge, ad-hoc signed for local testing. Receipts identify the exact binaries and unchanged guest/kernel. This is not yet the final Developer ID-signed 3.2.1 DMG. No installed app, production process, context, socket or image was changed. CLI/API behavior has no meaningful GUI screenshot target; raw command logs and structured lifecycle receipts are retained instead.

Retained text logs have trailing whitespace removed; result values and structured receipts are unchanged.

## Reproduction and release gate

Permanent regressions live in `jetstream/src/native/docker/{registry,image}.rs` and `buildkit-gateway/discovery_test.go`. Compile separately, then execute individual cases under the 15-second setup-to-cleanup deadline. The retained `evidence/run-bounded.py` enforces cancellation/reaping. The Go tests were run with `CONJET_DC063_DOCKER` and `CONJET_DC063_BUILDX` pointing at the pinned installed clients.

The `evidence/live-*.py` files are the exact one-time scripts used, including their original ExternalSSD QA path. They call the existing isolated `native_cold` launcher with custom patch-only case IDs; they do not claim baseline compatibility rows. Reuse requires replacing the QA path with a fresh owned root and supplying the staged patched app.

CI and the release-candidate workflow now execute the bridge regression suite, and CI watches bridge changes. Merge/review and final signed, notarized package qualification precede release publication. Homebrew metadata changes only after the final DMG checksum is known.
