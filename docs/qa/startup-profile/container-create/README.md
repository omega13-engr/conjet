# Container creation component profile

**Retained-data analysis only. No runtime changes, new VM fixtures, optimization or memory-policy changes.** This report attributes all 24 cold-created containers in the six accepted detailed receipts from `../live/`. Input hashes and full parent/request/config/manifest identities are retained beside each analysis. The failed unique attempt remains excluded under the earlier report; this analysis adds no reliability claim.

Median measured owner-create times are **10.448 / 3.019 / 0.593 / 7.337 seconds** for shared PostgreSQL / API / worker / web, and **9.801 / 3.976 / 5.301 / 9.318 seconds** for unique images. Most owner wall coverage is transfer and the guest-preparation RPC. Guest CPU/phase measurements below explain the observed work without treating those nested durations as additional host latency.

## Boundary and correlation contract

An exact HTTP API-entry-to-client-response latency is **not captured**. The measured `create_total` starts in `Owner::create_item_cancellable` after HTTP parsing, route validation, name checks and ID allocation. It ends when the owner returns, before HTTP response serialization and `Reply::send`. Diagrams explicitly mark the missing endpoints. Create event wall-clock timestamps are not used to align monotonic clocks.

Cold event container IDs select the four owner spans. Host parent-span ancestry assigns transfer/preparation/drain work to each container. The transferred config digest must match exactly one of the fixture’s image IDs. Shared-image names come from verified config identities; unique-image names come from verified flattened-layer digests. The manifest is independently taken from the descendant preparation span. `guest_link` request IDs join guest pages to that same host ancestry. Image order, timestamp proximity and Compose names are not used as identity guesses.

| Component | Observed boundary / limit |
|---|---|
| HTTP parsing and route admission | Before `create_total`; missing spans. The owner capacity/name check occurs later inside the owner span, but has no separate timer. |
| Initial image lookup and pinning | `prepare_create_image`: initial ledger acquisition, tag/config lookup, installed check, layer-plan construction and channel setup are not separately timed. They remain in the owner remainder. |
| Reservation and queueing | Guest `reservation_wait` and `coordination_wait` are correlated by request. `create_ledger_wait` is the **later** host ledger acquisition after image preparation; it does not time the initial lookup lock. |
| Blob transfer | `layer_transfer` includes upload and commit; the exclusive partition removes nested `profile_drain`. Query/begin exchanges preceding that span remain in the owner remainder. Guest upload/commit/hash/sync work is separately measured. |
| Guest validation/decode/filesystem/sync | Host `guest_layer_preparation` encloses the install RPC and trace drain. Guest nested spans split parent-tree checks, blob hash, decode/spool/DiffID, archive/history/metadata, filesystem construction, sync and publication. |
| Mount and late image/spec preparation | `mount_preparation` covers host bind/volume validation; `image_preparation` is the later process-spec/image resolution call, not the earlier cold-layer preparation. |
| Writable root | Actual private-overlay mount is performed during **start**, not create. Retained `root_mount_ns` measures that mount only; upper/work-directory setup and the rest of sandbox setup lack separate spans. No start cost is charged to create. |
| Metadata persistence | Host `publish_containers` is inside the owner remainder and lacks its own span. Guest snapshot receipt serialization/sync is measured inside filesystem construction; it is different from host container metadata persistence. |
| API response | JSON serialization, socket write and client receipt happen after the owner span and are unmeasured. A successful create event is not a response-delivery timestamp. |

Source audit: [HTTP dispatch and reply](../../../../jetstream/src/native/docker/http.rs#L2391), [owner creation and metadata publication](../../../../jetstream/src/native/docker.rs#L4658), [layer transfer/install](../../../../jetstream/src/native/docker/registry.rs#L68), and [start-phase root mounting](../../../../guest/launch-service/src/sandbox_fixture.rs#L948).

## Host timeline and per-container coverage

![Shared first detailed fixture — host clock](shared-1-detail.svg)

![Unique first detailed fixture — host clock](unique-1-detail.svg)

All six standalone SVGs are retained. Each uses only its own host clock, with zero at its first measured owner entry. Green is the host-observed guest RPC interval; it is not guest CPU. [containers.csv](containers.csv) contains every container ID, image/config/manifest identity, entry/return offset, CPU and coverage value. The JSON files additionally list every correlated guest request and its separate guest-clock timestamps.

Seconds below are medians over three fixtures per image. Exclusive columns partition each individual owner span without double counting. Independently calculated medians need not sum exactly. “Remainder” is unattributed owner wall time, **not** proven waiting or metadata time.

| Workload / image | Owner wall | Host thread CPU | Transfer excl. | Guest RPC excl. | Trace drain | Remainder |
|---|---:|---:|---:|---:|---:|---:|
| shared / postgres | 10.448 | 0.173 | 1.109 | 9.290 | 0.050 | 0.008 |
| shared / api | 3.019 | 0.058 | 0.381 | 2.553 | 0.010 | 0.030 |
| shared / worker | 0.593 | 0.011 | 0.079 | 0.475 | 0.008 | 0.031 |
| shared / web | 7.337 | 0.130 | 0.920 | 6.480 | 0.028 | 0.038 |
| unique / postgres | 9.801 | 0.473 | 3.914 | 5.649 | 0.134 | 0.003 |
| unique / api | 3.976 | 0.197 | 1.304 | 2.615 | 0.015 | 0.033 |
| unique / web | 9.318 | 0.357 | 4.128 | 5.030 | 0.083 | 0.036 |
| unique / worker | 5.301 | 0.191 | 2.073 | 3.032 | 0.051 | 0.042 |

Host mount preparation, late image/spec preparation and the later ledger wait are retained as separate exclusive categories in CSV/JSON rather than rounded into the table remainder. Host elapsed-minus-thread-CPU includes waiting for the guest and other unclassified off-CPU time; it is not an estimate of disk wait. Trace-drain coverage is only the visible transport/drain portion of profiling overhead, not all instrumentation overhead.

## Guest components, on their own clock

Each guest request body is partitioned by its deepest active **span**. Within a container these request-body intervals do not overlap in these receipts; the analyzer verifies this before summing exclusive coverage. Guest activity can overlap other containers and is never added to host RPC time. Aggregate operation first/last timestamps are envelopes and are never used as contiguous coverage.

| Workload / image | Requests | Guest body CPU | Stored-blob hash excl. | Decode excl. | Filesystem excl. | Snapshot sync excl. | Reservation wait (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|
| shared / postgres | 89 | 9.150 | 0.567 | 2.970 | 4.631 | 0.221 | 0.567 |
| shared / api | 31 | 2.607 | 0.164 | 0.984 | 1.093 | 0.131 | 0.183 |
| shared / worker | 12 | 0.423 | 0.018 | 0.084 | 0.182 | 0.064 | 0.529 |
| shared / web | 60 | 6.142 | 0.319 | 1.744 | 2.610 | 0.365 | 0.399 |
| unique / postgres | 127 | 7.660 | 1.621 | 1.575 | 2.033 | 0.182 | 0.076 |
| unique / api | 56 | 2.847 | 0.618 | 0.612 | 0.789 | 0.493 | 0.110 |
| unique / web | 84 | 5.545 | 1.182 | 0.994 | 1.724 | 0.635 | 0.129 |
| unique / worker | 48 | 2.823 | 0.530 | 0.919 | 0.826 | 0.582 | 0.082 |

Other exclusive guest categories—upload write, blob commit/sync, parent receipt/tree and metadata validation, archive parsing, history application, publication, and uninstrumented request-control time—are retained per container. Nested work totals retain elapsed/CPU/count/byte/item fields separately. Filesystem construction includes copy/hash/write/permissions and snapshot receipt serialization; those nested totals must not be added to their enclosing phase. The root request span ends before profile serialization/drain and is not a complete wire-request latency.

## Compose arrivals and concurrency

| Fixture | Owner envelope (s) | Owner sum (s) | Two active creates (s) | No active owner inside envelope (ms) | CLI create minus envelope (ms) |
|---|---:|---:|---:|---:|---:|
| shared-1 | 20.841 | 21.432 | 0.592 | 1.292 | 141.586 |
| shared-2 | 19.976 | 20.568 | 0.593 | 1.388 | 157.063 |
| shared-3 | 21.720 | 22.325 | 0.606 | 1.406 | 142.892 |
| unique-1 | 23.114 | 28.413 | 5.301 | 1.814 | 97.280 |
| unique-2-retry | 21.642 | 25.709 | 4.069 | 1.828 | 98.565 |
| unique-3 | 23.237 | 28.784 | 5.548 | 1.344 | 105.834 |

In all six fixtures, PostgreSQL’s owner call is followed by API’s, then worker and web overlap (their arrival order varies). The two interior gaps together are only 1.29–1.83 ms. These are observed gaps between server owner spans after parsing, not direct Compose submission timestamps. Actual Compose request-send times and dependency-scheduler decisions are absent. A long entry-to-next-entry interval while a previous create is active must not be called an idle submission gap.

The CLI create duration exceeds the owner envelope by 97–157 ms. This is a difference of durations, not alignment of independent clock origins. The CLI command also performs network/volume/other API work, so this difference cannot be assigned solely to HTTP parsing or response delivery. The overlap shows concurrency, not a causal critical path. No guest clock is aligned with the host or CLI clock.

## Missing material boundaries and validation

The largest unattributed owner segment total is 108.775 ms (shared API, first fixture); all 24 owner spans are otherwise partitioned into measured coverage. The principal multi-second work is already tied to transfer/preparation and guest phases. The remaining API-edge and container-metadata gaps are explicitly unqualified; these receipts do not justify another full live profiling suite merely to relabel them. No new runtime instrumentation or VM fixture was added. Exact API entry/response latency, scheduler/HVF causation, and failure-path component attribution remain unavailable.

Reproduce a file with `python3 -B benchmarks/profile-container-create.py RECEIPT --identities docs/qa/startup-profile/container-create/identities.json --output ANALYSIS.json --svg TIMELINE.svg`. Generate temporary outputs only under ExternalSSD scratch. The analyzer first runs the existing completeness/loss validator, then rejects missing/cyclic parent relationships, ambiguous image identities, overlapping sibling attribution and overlapping per-container guest request bodies.

Six focused tests passed, including replay of all six accepted receipts and identity-loss rejection, within the 15-second deadline with descendant cleanup. Ruff and whitespace checks passed. SVG rendering was checked; these are report diagrams, not changed application UI. The source graph was refreshed after adding the offline analyzer. No full Rust/Swift suite was repeated because no runtime source changed.
