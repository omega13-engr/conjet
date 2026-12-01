# Docker command compatibility work

> Current execution limit is 15 seconds per case per engine, including setup and cleanup. This supersedes earlier duration instructions below. Preserve historical receipts and longer-duration contracts, and mark cases incomplete when the new limit prevents qualification.


The isolated worktree starts at `dea320c`. The target clients are Docker
29.10.1, Compose 5.8.1, and Buildx 0.39.1. The reference lane uses rootful
Linux ARM64 Docker Engine 29.10.1 with API 1.57. The native endpoint
negotiates API 1.44 and admits explicit 1.57 requests on the mapped
volume, image-list, image-history, image-save, image-load and image-delete routes. The broader Engine, CLI, Compose, Buildx, and OCI scope
remains tracked in the frozen inventories. Historical results retain their original
versions and case IDs. The runners require isolated sockets and verify
production state and fixture cleanup.

## Receipt reconciliation

Six older ledgers contain paired matches for every case from DC-001
through DC-110. The current matrix has 88 baseline and 54 expanded
cases. DC-111, DC-112 and DC-113 matched on an optimized app from
`4fbf1db` for same-origin HTTPS Bearer login, live bridge rename
with explicit aliases, and HTTPS Basic login with helper-backed digest pull.
DC-114 matched for a separate HTTPS token service. DC-115 matched on the
refresh bundle for identity-token issuance, storage and scoped exchange.
DC-116 matched on the health-check bundle for startup grace and probe history.
DC-117 matched on the health-event bundle for ordered status transitions.
DC-118 matched on the health-timeout bundle for retained diagnostics and process cleanup.
DC-119 matched image summary labels and dangling selection after a tag replacement.
DC-120 matched image summary creation time and strict `before` and `since` filters.
DC-121 matched record-time `until` selection, including alias and dangling record creation.
DC-122 matched explicit API 1.57 summaries and manifest options for local ARM64 images.
DC-123 matched named digest clocks and positive pull identity for a scoped HTTPS registry.
DC-124 matched post-pull restart and digest removal while a separate local tag retained the image.
DC-125 matched retained pull provenance after digest deletion and restart.
DC-126 matched HTTPS tagged-pull listing, provenance and repeat-pull time selection.
DC-127 matched index and child summaries, platform availability, and shared size.
DC-128 matched indexed image history and OCI and Docker archive export.
DC-129 matched compressed OCI load and index preservation through save and reload.
DC-130 matched explicit API 1.57 platform selection for image history, save and load.
DC-131 matched full and short image IDs for untagged OCI indexes.
DC-132 matched container creation and shared image removal by ID.
DC-133 matched legacy image listing for distinct OCI index targets.
DC-134 matched manifest-based container counts and ambiguous image-time anchors.
DC-135 passed on Conjet for nested OCI archive operations. Docker Engine
returned HTTP 500 on save, leaving the paired result failed.
DC-136 matched container image identity and inspection across restart
after a previously unique short index ID became ambiguous.
DC-137 matched forced tag and unowned index removal, including shared
manifest retention and alias removal for a container-owned image.
DC-138 matched forced deletion of an image held by a stopped container
and verified that the container could still run after restart.
DC-139 matched the hard conflict for force-deleting a running
container's image, including successful exec after the refusal.
DC-140 matched forced deletion of an authenticated repository digest
and the tags in that repository for the exact image target.
DC-141 matched pruning of untagged commit ancestors and the
`noprune` override.
DC-142 matched forced platform deletion, retained index names and
unavailable manifests across restart, and archive reload recovery.
The historical results retain their package hashes,
fixture hashes and original budgets. This includes the DC-110
match under a 150-second case budget and the full-duration DC-033,
DC-056 and DC-105 runs.

The optimized app from `9eec3d3` has 11 recorded pairs under the
15-second policy across harness revisions. These are DC-001 through
DC-003, DC-016, DC-043, DC-044, DC-104, DC-106 and DC-108 through
DC-110. DC-044 retains its passing pair and both later timeouts.
DC-055 has an older match and a newer reference-comparison failure.
The latest host-only LAN-to-LAN control timed out at accept and
independent peer evidence is pending.

`compatibility-receipt-reconciliation-35.json` indexes the source
receipts and budgets for all 142 rows. Ninety-six older matches
have an exact current fixture hash. The other fourteen retain their
older fixture evidence. These hashes include shared support files.
Across package revisions, 43 distinct matrix cases have a recorded
15-second pair. The receipt records each package and fixture separately.

| Review | Recorded disposition |
| --- | --- |
| Confirmed implementation gaps | Overlay endpoint rename remains unsupported. Legacy retained configurations without alias provenance preserve their recorded aliases. Docker Hub account login remains unsupported by the scoped registry path. Explicit API 1.57 routes cover selected volume operations, image list, history, save, load and deletion. Positive managed-plugin lifecycle remains unsupported. |
| Changed volume behavior | DC-043, DC-044 and DC-108 through DC-110 have bounded matches. Recheck only the operation touched by a subsequent volume change. |
| HTTPS registry authentication | DC-113 matched for Basic login and helper-backed digest pull. DC-111 matched for same-origin Bearer login and helper pull with scoped trust and two restarts on each engine. DC-114 matched for a distinct token service with explicit per-registry authorization. DC-115 matched for helper-stored identity tokens and pull-scope refresh. The latest bundle passed the Conjet DC-111 redirect regression. |
| Changed attached non-TTY exec | The expanded DC-016 exposed exit 125 on disconnect. The repaired app matched the Docker reference for concurrent attachment, stdin EOF, intact framing, post-disconnect output and terminal status. DC-089 retains historical client evidence and DC-105 retains its historical 35-second PTY result. |
| Changed rename events | DC-103 matched renamed entity IDs, previous names, filtered historical replay, and rejection of a reversed time window. |
| Changed explicit bridge aliases | DC-112 matched through two live renames. Two declared aliases remained reachable, including one equal to the original container name. Only the generated name followed the second rename. The address and process start time stayed stable. |
| Changed health checks | DC-116 matched API 1.44 timing, grace, retries, recovery and history. DC-117 matched ordered, deduplicated status events. DC-118 matched the timeout diagnostic, verified that the probe PID was reaped, and observed recovery in the same container. |
| Changed image listing | DC-119 through DC-122 cover labels, dangling selection, time filters and API 1.57 local summaries. DC-123 through DC-126 cover HTTPS names, provenance and restart. DC-127 covers separate index and child summaries, partial platform availability, and sharing. |
| Unaffected evidence to retain | Lifecycle, image, network, storage, build/cache, Compose, Swarm and Core observations remain tied to the packages and durations that produced them. The prior ChumMem build, persistence and actual-session-import results remain historical. |
| Untested or unmapped contracts | Docker Hub account and device login, positive managed plugins, and CLI/schema/protocol operations with no mapped assertions. The latest inventories list 1,946 unmapped CLI rows, 1,489 API 1.44, 1,775 API 1.57, 355 Compose schema, and 28 BuildKit/OCI operations. |
| Environment and acceptance blockers | DC-055 needs a verified independent LAN peer. The unchanged ARTEX workflow remains blocked at its offensive-tool initialization. DC-033, DC-056 and DC-105 exceed the current deadline by contract. |

## Image summary labels and dangling selection

DC-119 loaded two labeled local images sharing filesystem layers and
moved an existing tag to the replacement image. The older Conjet app
omitted top-level labels from unfiltered and exact-reference listings.
It also rejected the dangling and negated-label filters. The repaired
app returned both summaries with their labels and aliases and matched
Docker's selection of the dangling and tagged images. A named registry
digest keeps an image discoverable with `dangling=false`.

The full comparison took 4.787 seconds on Conjet and 13.075 seconds on
Docker, including setup and cleanup. Two focused tests verified image
predicates and the shared volume filter. The optimized app passed strict
signing verification. Its SHA256 is
`a127a6cf6d9061b28db1e8aa8abe02ae9d7eb5653af5eb2e1baef0c3426c3b46`.
See `cold-native-dc-119-baseline-26.json`,
`cold-compare-dc-119-image-list-26.json` and `image-list-unit-26.json`.
`image-list-api-v144-coverage-26.json` records the case on five API
rows, with full credit for summary labels and tags. Clippy still reports
the existing PSCI and HVF FFI errors in `image-list-clippy-26.log`.
[Docker 29.10.1 image listing](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_list.go)

## Image listing creation time and bounds

DC-120 reproduced a missing `Created` field and HTTP 400 for both time
filters on the DC-119 app. Summaries now expose the OCI creation time
in Unix seconds and use zero for undated images. The selectors resolve
tags and image IDs, compare strict bounds at subsecond precision and
intersect multiple anchors. An undated anchor contributes no bound.
An active range excludes undated candidates, and a missing anchor
returns HTTP 404. Docker's `until` uses the image record creation
time. DC-121 qualifies that filter below.
[Docker 29.10.1 image listing](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_list.go)

DC-120 matched in 4.936 seconds on Conjet and 13.017 on Docker,
including setup and cleanup. The same Conjet app passed DC-119 in
3.968 seconds with cleanup verified. The app passed strict signing
verification and its executable SHA256 is
`eed3f07f341f14628cf6dcbf4a9d1419a3c62bb9ac8f332a5b441206c7b8cf02`.
See `cold-native-dc-120-baseline-27.json`,
`cold-compare-dc-120-image-time-27.json`, and
`cold-native-dc-119-image-time-regression-27.json`.
Two focused Rust tests passed in `image-time-unit-27.json`.
`image-time-api-v144-coverage-27.json` records full credit for
`ImageSummary.Created` and partial credit for three shared list rows.
Clippy remains blocked by the existing PSCI and HVF FFI errors in
`image-time-clippy-normal-27.log`.

## Image record time cutoff

The older Conjet app rejected `until`. DC-121 passed on Docker 29.10.1
with an OCI image dated 1999 and image records created during the test.
The repaired Conjet app filters the local records before projecting
their aliases. A new alias has its own clock, repeating an existing tag
preserves its clock, and a retained local image gets a dangling record
clock when its last tag moves. An earlier cutoff excludes that record.
The test also covers absolute and relative cutoffs, multiple bounds,
and HTTP 400 for malformed cutoffs.
[Moby image list](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_list.go)
[Moby dangling records](https://github.com/moby/moby/blob/54cd494/daemon/containerd/soft_delete.go)

The tag snapshot persists new tag and dangling timestamps together.
Legacy snapshots supply the time by which their tags were known to
exist. Their original per-tag creation times are unavailable, so an
earlier cutoff can omit those records. DC-123 qualifies the clock on
an authenticated HTTPS digest record.

The expanded DC-121 fixture matched in 4.387 seconds on Conjet and
13.426 on Docker. DC-120 passed in 4.267 seconds and DC-119 in 3.984
on the same Conjet app. Each run verified cleanup. Four focused Rust
tests passed after correcting the out-of-range duration assertion.
The app passed strict signing verification and its executable SHA256 is
`4cb38c1317e4dd5011e8d616191a0746368c533679653ce9e991768d32972a04`.
See `cold-compare-dc-121-image-until-28.json`,
`cold-native-dc-120-image-until-regression-28.json`, and
`cold-native-dc-119-image-until-regression-28.json`.
`image-until-api-v144-coverage-28.json` links the case to three partial
list rows. Clippy reports the existing PSCI and HVF FFI errors in
`image-until-clippy-28.log`.

## Explicit API 1.57 image summaries

DC-122 reproduced HTTP 400 on the previous package. The repaired
endpoint returns newest-first summaries with OCI descriptors and
container counts. The `manifests` option includes the available local
ARM64 manifest, its sizes, and the IDs of running and stopped
containers using it. `shared-size` counts blobs and staged packages
shared among the selected targets. `identity` requires `manifests`, and local imports
without provenance omit identity metadata. DC-123 and DC-126 qualify
positive pull identity for verified HTTPS digest and tag pulls. DC-127
qualifies index summaries with one available and one unavailable child.
Build and signature identity and nested registry index projections remain open.
[Docker 1.57 image list](https://docs.docker.com/reference/api/engine/version/v1.57/)
[Moby option handling](https://github.com/moby/moby/blob/54cd494/daemon/server/router/image/image_routes.go)

DC-122 matched in 4.615 seconds on Conjet and 12.442 on Docker with
verified cleanup. DC-119, DC-120 and DC-121 passed on the same Conjet
app in 3.912, 4.190 and 4.035 seconds respectively. Two focused Rust
tests and strict signing verification passed. The app executable
SHA256 is `8eaf73aefc792575b37fabcc2c050efe8941e831a2b011027a18b99a166fb733`.
The headless API has wire-level evidence in
`cold-compare-dc-122-v157-versioned-29.json`. The schema receipt
`image-v157-versioned-schema-29.json` links the case to 25 API 1.57
rows. An earlier pair passed the wire assertions and lacked the field
the schema auditor uses to identify an explicit version. Both pairs
remain in the reconciliation. Clippy reports the existing PSCI and HVF
FFI errors in `image-v157-clippy-29.log`.

## Registry digest clocks and pull identity

The original Conjet package listed an authenticated HTTPS digest pull
under the internal archive name. Docker listed the registry digest and
reported the repository hostname without its port in `Identity.Pull`.
Conjet now persists the named digest and its first creation time with
the tag snapshot. A repeat pull preserves that clock. Scoped pulls
verify the repository's manifest binding before reusing cached data.
The API exposes the verified repository only when `identity` and
`manifests` are requested. DC-123 checks both API versions, cutoff
selection, the optional identity, and removal of the last named digest.
[Containerd distribution source metadata](https://github.com/moby/moby/blob/54cd494/vendor/github.com/containerd/containerd/v2/core/remotes/docker/handler.go)

The storage unit check reopens the snapshot with two aliases and checks
timestamp preservation, a long valid registry name, and independent
alias removal. DC-124 qualifies that restart and shared-content removal
on the live engines.

DC-123 matched in 5.621 seconds on the final Conjet app and 12.070
seconds on Docker with verified cleanup. The earlier Conjet build
passed the HTTPS Basic and image-list regressions DC-113, DC-121 and
DC-122 in 5.954, 3.923 and 4.422 seconds. Both app builds passed strict
signing verification. The final app executable SHA256 is
`1a2e33ab9983aec14f24cf8f5336071c768dd57424498d5492cea96d9def8972`.
`cold-compare-dc-123-origin-final-30.json` contains wire-level evidence
for this headless API. `registry-record-final-api-v157-30.json` records
three passed and five partially covered API 1.57 rows. Clippy reports
the existing PSCI and HVF FFI errors in
`registry-record-final-clippy-30.log`.

## Registry digest restart and shared-content removal

DC-124 reproduced an inspect response of HTTP 200 for a deleted
registry digest, because content held by a different local tag was
still in the OCI store. Conjet now uses persisted name ownership for
managed digests. When a digest name is deleted, other tags keep their
content and timestamps. The deleted name disappears from inspect and
filtered lists. The remaining tag can still export the image.
[Moby image deletion](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_delete.go)

DC-124 matched in 6.682 seconds on Conjet and 13.943 on Docker,
including trust setup, two verified restarts and cleanup. The restart
after the pull retained the digest clock, pull origin and other tag.
DC-123 and DC-121 passed on the same Conjet app in 5.397 and 4.221
seconds. Three focused Rust tests and strict signing verification passed.
The app executable SHA256 is
`4ec461ea91027fc4091ef1208d0794f141cfdc1838ba337f539350ec8224bd3e`.
The wire-level receipt is `cold-compare-dc-124-registry-alias-31.json`.
The API 1.57 inventory records eight partially covered rows from this
case in `registry-alias-api-v157-31.json`. Clippy reports the existing
PSCI and HVF FFI errors in `registry-alias-clippy-31.log`.

DC-125 qualifies the retained tag and pull origin after deletion and a
subsequent restart.

## Pull provenance for retained content and registry tags

The prior package lost pull identity from a retained tag after its
registry digest was deleted. It also omitted tags attached to HTTPS
pulls when the cached manifest used an internal archive address.
Conjet now records verified pull origins by manifest and groups image
tags by their staged content. Earlier digest records with verified
origins migrate into the new snapshot field. Repeating an unchanged
tag pull preserves its first registration timestamp. Physical removal
of the staged manifest removes the origin metadata from the snapshot.
[Moby cache-backed image identity](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_identity.go)

DC-125 matched in 7.070 seconds on Conjet and 13.794 on Docker with
two verified restarts per engine. The initial Docker attempt hit the
fixture deadline after slower Lima boot and cleaned up. The retry
passed the complete fixture. DC-126 matched in 5.461 seconds on Conjet
and 13.232 on Docker. Both cases verified cleanup. DC-123 and DC-124
passed on the same Conjet app in 5.355 and 6.511 seconds. Four focused
Rust tests and strict signing verification passed. The app executable
SHA256 is `32028a1eb025fe591d02eae68de74dc3e50b44929e9a95c106b55cd471eca0cd`.
The headless API evidence is in `cold-compare-dc-125-provenance-32.json`
and `cold-compare-dc-126-provenance-32.json`. The API 1.57 inventory
records eight partial rows in `registry-provenance-api-v157-32.json`.
Clippy reports the existing PSCI and HVF FFI errors in
`registry-provenance-clippy-32.log`.

## OCI index summaries and shared packages

The prior package reported an indexed image under its staged config ID
and could reject removal because the index name and child receipt had
different digests. Conjet now verifies the index-to-child binding while
loading the staged receipt. On API 1.57 it keeps the index descriptor
separate from a directly pulled child descriptor. The manifest view
reports a staged ARM64 child as available and an unpulled AMD64 child
as unavailable. Shared size includes the unpacked package when both
selected targets point to that same package.
[Moby manifest traversal](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_manifest.go)
[Moby image listing and shared size](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_list.go)

The expanded DC-127 fixture matched in 5.725 seconds on Conjet and
13.145 on Docker with verified cleanup. DC-122 passed in 4.642 seconds
on the same Conjet app. The initial projection build passed DC-126.
Three focused Rust tests verified valid and altered index proofs and
pull rollback. The final app passed strict signing verification. Its
executable SHA256 is
`28ec1103ee137969d28b290945bb07cd9b7cb9dd7e9ea8c8a34bf905920de683`.
The headless API wire receipt is
`cold-compare-dc-127-registry-index-shared-33.json`. The schema receipt
`registry-index-api-v157-33.json` records 15 partial API 1.57 rows.
Clippy reports the existing PSCI and HVF FFI errors in
`registry-index-shared-clippy-33.log`.

Nested indexes, attestations and platform-specific actions need dedicated
verification.

## Indexed image history and export

History previously returned HTTP 500 for an image index. Conjet now reads
the selected ARM64 config for history and preserves the index ID and tag
aliases in the response. API 1.44 save writes the original verified index,
the available manifest and blobs, and a Docker compatibility manifest
under both save routes. The missing platform stays absent from the archive.
Legacy save rows combine aliases for the same selected manifest.
[Moby image history](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_history.go)
[Moby image export](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_exporter.go)

DC-128 matched in 5.682 seconds on Conjet and 13.291 on Docker 29.10.1
with verified cleanup. The same Conjet app passed DC-124's retained-tag
export regression in 6.497 seconds after a restart and digest removal.
Four focused Rust checks passed for persisted proof validation, layer
limits, gzip integrity and file-backed imports. The staged app passed
strict signing verification. Its executable SHA256 is
`684d452fb685e5c1282bb3cbb515659d3b3c74bac0aed9578ea8f23397036f47`.

The headless API evidence is `cold-compare-dc-128-index-archive-34.json`.
The schema inventory `schema-inventory-16.json` records nine passed and
five partial API 1.44 rows for this package. Clippy reports 13 existing
PSCI and HVF FFI errors in `index-archive-clippy-34.log`. History layer-size parity remains open.

## Load and round-trip OCI image archives

The index-export app rejected an OCI-only archive with HTTP 400 when
`manifest.json` was absent. Archive load now reads the OCI layout, validates
the descriptor lengths and digests, stages the selected ARM64 manifest,
and publishes tags against the original index. Save and reload preserve
the available manifest, config and layers with both aliases. An unpulled
platform remains absent. Docker legacy archives continue through the
Docker manifest reader. [Docker Engine API 1.44](https://docs.docker.com/reference/api/engine/version/v1.44/)

DC-129 matched in 4.250 seconds on Conjet and 12.866 on Docker 29.10.1
with verified cleanup. DC-122 passed in 4.640 seconds on the same build
and covers legacy image loads and local image metadata. Four focused
Rust checks passed, including rejection of a mismatched descriptor size
and modified layer bytes. Strict bundle signature verification passed.
The app executable SHA256 is
`6372a7f2b8efa3a52c4cdd1d627946d74e27fc8914b8d298f420400e8500257a`.

See the headless API evidence in `cold-compare-dc-129-index-load-35.json`.
`schema-inventory-17.json` records three passed and one partial API 1.44
rows for this package. Clippy reports the 13 existing PSCI and HVF FFI
errors in `index-load-clippy-35.log`. Nested platform indexes remain open.

## Platform selection for image history, save and load

The prior app rejected the API 1.57 history and archive routes. Conjet
now accepts OCI platform objects on those routes. History keeps the
index ID and reads the available Linux ARM64 platform. A save with one
platform exports the selected manifest as the archive target. Repeated
platforms preserve the index in the tested partial-availability case.
Load validates the selected platform before publishing tags. An
unavailable selected platform returns a streamed load error or a 404
from history or single-platform save. A malformed selector returns 400.
[Moby image route handling](https://github.com/moby/moby/blob/54cd494/daemon/server/router/image/image_routes.go)

DC-130 matched in 4.339 seconds on Conjet and 12.900 on Docker 29.10.1.
The same app passed DC-129 in 4.034 seconds, confirming API 1.44 OCI
load, save and reload. Both runtime checks verified cleanup. Three
focused Rust HTTP checks and strict bundle signature verification passed.
The app executable SHA256 is
`9f9930c36501280669d24e6a4ede4713da64d152d27a4da0eb44ef91d19e29a9`.

See `cold-compare-dc-130-platform-36.json` for the headless API evidence.
`schema-inventory-18.json` records 16 passed and three partial API 1.57
rows on this package. Clippy reports the 13 existing PSCI and HVF FFI
errors in `image-platform-clippy-36.log`. Archive selection across several
locally materialized architectures and nested platform selection still need coverage.

## Image IDs and untagged indexes

The earlier app loaded an untagged OCI index and returned 404 for
inspect by the index digest. Conjet now records the untagged target and
resolves its full digest and unique short forms for inspect, history,
tag and save. API 1.57 image listing shows the index. Its available
child remains an archive object until separately published as an image.
Saving by ID omits repository tag annotations, and saving by tag names
the same index. [Moby image resolution](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image.go)

DC-131 matched in 4.317 seconds on Conjet and 12.830 on Docker 29.10.1
with verified cleanup. The same app passed the DC-128 named image
history and export regression in 5.437 seconds. Three focused Rust
checks and strict bundle signature verification passed. The executable
SHA256 is
`a14b85f0290a393a02a7ea94a323dc1b9b1055515f52b7cd386b94d337b3bc8d`.

See `cold-compare-dc-131-image-id-37.json` for the headless API evidence.
`schema-inventory-19.json` records seven passed and 16 partial API 1.44
rows on this package. Clippy reports the 13 existing PSCI and HVF FFI
errors in `image-id-clippy-37.log`. Inspect and lifecycle operations
with colliding short IDs still need paired verification.

## Container creation and shared image removal by ID

The previous app treated a short image ID in container create as a
registry reference. Container create now resolves the same local image
targets as inspect. Container records retain the immutable reference,
container inspect reports the OCI index ID, and the guest uses its staged
ARM64 content. Removing one index by ID preserves the child while
another published index or container still uses it. Removing the
container's own index reports a conflict until that container is removed.
[Moby image deletion](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_delete.go)

DC-132 matched in 4.483 seconds on Conjet and 12.903 on Docker 29.10.1
with verified cleanup. DC-109 passed the existing restart regression
in 5.282 seconds on the same app. Three focused Rust checks and strict
bundle signature verification passed. The executable SHA256 is
`a9e0f92e63b2638183384fe1bd8abe1ee583c2399dd2db5f1df30beb1c9ea3a5`.

See `cold-compare-dc-132-image-id-lifecycle-38.json` for headless API evidence.
`schema-inventory-20.json` records six passed and seven partial API 1.44
rows for this package. Clippy reports the 13 existing PSCI and HVF FFI
errors in `image-id-lifecycle-clippy-38.log`. Forced image deletion
remains unsupported. Restoring a container created by short image ID
after daemon restart still needs dedicated runtime verification.

## Legacy listing of OCI indexes

The prior API 1.44 list collapsed two index targets into a row for the
staged config. The list now groups indexes by target before applying
exact, wildcard and dangling filters. Both indexes retain their IDs
when they share one staged ARM64 image. The legacy summary includes
tag and digest names, shared size, and the `Containers` sentinel.
The index descriptor and child manifest details remain available
through the newer list API. [Moby image list route](https://github.com/moby/moby/blob/54cd494/daemon/server/router/image/image_routes.go)

DC-133 matched in 4.324 seconds on Conjet and 13.894 on Docker 29.10.1
with verified cleanup. The same app passed DC-119 in 3.981 seconds
for legacy labels and reference filters and DC-127 in 5.401 seconds
for API 1.57 index summaries. Two focused Rust checks and strict bundle
signature verification passed. The executable SHA256 is
`72178f19447938462fb4d584aa891ea47e8146639e5c16fac0378516240a0334`.

See `cold-compare-dc-133-legacy-index-list-39.json` for the API evidence.
`schema-inventory-21.json` records seven passed and four partial API 1.44
rows for this package. Clippy reports the 13 existing PSCI and HVF FFI
errors in `legacy-index-list-clippy-39.log`. DC-134 covers manifest-based
container counts and ambiguous time-filter anchors.

## Manifest container counts and ambiguous image-time filters

The prior app counted containers by config digest. It also resolved a
colliding prefix in `before` and `since` when both index IDs pointed to
the same config. Container metadata now retains the selected manifest.
The list counts containers by that manifest, so sibling indexes share
its count and another manifest with the same config has its own count.
Time filters use the same local ID resolver as inspect and return 404
for an ambiguous prefix. [Moby image list](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_list.go)
[Moby image resolution](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image.go)

DC-134 matched in 4.600 seconds on Conjet and 12.777 on Docker 29.10.1
with verified cleanup. The same app passed DC-120 in 4.189 seconds
for legacy time filters and DC-122 in 4.445 seconds for API 1.57
container counts. Three Rust checks and strict bundle signature
verification passed. The executable SHA256 is
`c45b3e6b7d28e8e8e93c2fa3f74c52e2ddb5333011396176b2d52a4e1ec0ae65`.

See `cold-compare-dc-134-index-identity-40.json` for both API versions.
`schema-inventory-22.json` records eight partial API 1.57 rows for this
package. The comparison also records the API 1.44 time-filter subcases.
Clippy reports the 13 existing PSCI and HVF FFI errors in
`image-index-identity-clippy-40.log`.

## Nested OCI archive indexes

The previous app rejected a nested archive whose root index had no
direct ARM64 manifest. Conjet now follows the selected Linux ARM64
descriptor chain, verifies the intervening index digests and sizes, and
writes that chain as one store entry. Inspect and history keep the root
ID. API 1.57 summaries show descendant manifests, and save copies the
original index bytes into the OCI archive. [OCI image index specification](https://github.com/opencontainers/image-spec/blob/v1.1.1/image-index.md)

DC-135 passed on the signed Conjet app in 4.655 seconds. The previous
app returned HTTP 400 during load in 3.763 seconds. Docker Engine 29.10.1
passed the load, inspect, history and list assertions, then returned
HTTP 500 with `invalid checksum digest format` on save in 12.674 seconds.
Both lanes verified cleanup. The comparison stays failed.

The same app passed the flat archive case DC-129 in 3.825 seconds.
DC-130 exposed an image-load response race on the same app. Four focused
Rust checks covered digest and size verification, flat proof recovery,
nested proof recovery and existing archive validation.

The executable SHA256 is
`8a1e8f68e3a86c4a4a94ad5e1831c5a82cc8e76c58cfad53fb4e76df023f6938`.
See `cold-compare-dc-135-nested-index-41.json` and
`nested-index-unit-final-41.json`. Nested registry pulls and staging
more than one manifest per index remain open.

## Rejected image load uploads

DC-130 hit a broken pipe while writing a fixed-length upload with an
invalid platform query. The parser had returned before reading the
body. The fix discards an already-sent fixed-length body up to 256 KiB
within the existing request deadline and then returns HTTP 400.
Requests with `Expect: 100-continue`, larger bodies or unknown lengths
still receive the early rejection. [Go HTTP server body handling](https://go.dev/src/net/http/server.go)

The rerun completed in 3.915 seconds on the signed Conjet app with the
same fixture and verified cleanup. Three focused Rust checks passed.
The previous reference receipt applies to its original artifact
and harness.
See `cold-native-dc-130-image-load-rejection-42.json` and
`image-load-rejection-unit-final-42.json`.

## Container creation time and short index IDs across restart

The prior app omitted `Created` from API 1.44 container inspect.
Inspect now formats the stored creation instant as a UTC timestamp.
New records retain fractional seconds, and older records reopen with
their original whole-second time. List responses still use Unix seconds.
[Pinned Docker Engine API](https://github.com/moby/moby/blob/v25.0.0/api/swagger.yaml)

DC-136 creates a container by a unique short index ID, then loads
another index with the same prefix and ARM64 manifest. After one
restart, both engines retained the original full image ID, the requested
short ID and the creation timestamp. The prefix still returned an
ambiguity error, and deleting the container's pinned index returned 409.
The prior Conjet app stopped at the first inspect assertion in 4.257
seconds. The repaired app passed in 5.508 seconds and Docker Engine
29.10.1 passed in 12.138 seconds, both with verified cleanup.

Two focused Rust tests passed for current and legacy saved records.
The staged bundle passed signature verification. Its executable SHA256 is
`745815bfc1101d55625c9db509c63fffd857821034e281d76d65520ef0586a1c`.
See `cold-compare-dc-136-short-id-restart-43.json`,
`short-id-restart-unit-43.json` and `schema-inventory-23.json`.
The inventory records three passed and nine partially exercised
API 1.44 entries for this app. It still has 1,494 unmapped API 1.44
entries and 1,782 unmapped API 1.57 entries.

## Forced tag and unowned index removal

The previous app rejected `force=true` with HTTP 400. Forced removal
by short or full ID now removes all tags and digest names for an unused
index. Deleting a named alias preserves other aliases and container
ownership. Deleting the last unused alias removes the index. Sibling
indexes keep access to the shared manifest and layers.
[Pinned Docker Engine deletion logic](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_delete.go)

DC-137 matched in 4.503 seconds on Conjet and 12.790 on Docker Engine
29.10.1, with verified cleanup. DC-132 passed in 3.686 seconds on
the same Conjet app with the default deletion mode. Two image-tag
tests and strict bundle signature verification passed. The executable
SHA256 is `632fab60baa5ef0f227e3dc5e260eff400d6e2fa132a74bcc5f75d85adde6e75`.

See
`cold-compare-dc-137-force-image-44.json`,
`cold-native-dc-132-force-image-regression-44.json` and
`force-image-unit-44.json`.

## Force deletion of an image held by a stopped container

The previous app returned HTTP 409 when asked to force-delete an index
held by an exited container. Conjet now removes the public image
references and saves the index and selected manifest identities for the
existing container. Recovery reopens its verified image by that saved
identity. Collection runs when the last container releases the image
and checks for other owners of the same content.

DC-138 exercised the default conflict, forced deletion, public
lookup and list after deletion, one verified restart, and successful
execution of the existing container after restart. The repaired app
passed in 5.436 seconds and Docker Engine 29.10.1 passed in 13.916,
both with verified cleanup. DC-137 passed in 3.995 seconds on the
same app. Two Rust tests and strict bundle signature verification
passed. The executable SHA256 is
`b8f9af530890670445133e9cb588d2d35e2949ac20408359e1a69765c859326e`.

See `cold-compare-dc-138-retained-image-45.json`,
`retained-image-unit-45.json` and `schema-inventory-25.json`.

## Forced deletion conflict for a running container

Conjet now identifies the running container in the HTTP 409 response
before changing its image references. DC-139 confirmed that the tag
and index stayed available and that exec still worked in the running
container. Deletion succeeded after the container was removed.

DC-139 matched in 4.931 seconds on Conjet and 12.164 on Docker Engine
29.10.1 with verified cleanup. The initial Docker fixture timed out
during live-container removal. The final probe exits cooperatively
after the liveness assertion. DC-138 passed in 5.363 seconds on the
same app and verified stopped-container recovery after one restart.
The app passed strict signature verification. Its executable SHA256 is
`20375927d9a2d60b52237299eea85e20ea145b52a9a78b89fef612ada1b697cb`.
See `cold-compare-dc-139-running-image-46.json`,
`cold-native-dc-138-running-image-regression-46.json` and
`schema-inventory-26.json`.

## Forced deletion by qualified registry digest

Conjet now scopes forced `repository@digest` removal to tags in that
repository for the exact immutable target. A tag in another repository
continues to own the image, and a tag at another target in the same
repository stays available. Removing the final reference to an unused
image reports the deleted target digest. Rebased aliases retain their
index ID when the digest resolves through an index.
[Pinned Docker Engine deletion logic](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_delete.go)

DC-140 matched in 6.075 seconds on Conjet and 12.437 on Docker Engine
29.10.1, with the HTTPS trust restart and cleanup verified on both.
The same app passed the non-forced DC-124 regression in 6.194 seconds
with two verified restarts. Two image-tag tests and strict bundle
signature verification passed. The executable SHA256 is
`a20805c1f423c7c461a52d6db8d2a53ced436979626d2e87dcd4a3ec621290ad`.
See `cold-compare-dc-140-force-qualified-digest-47.json`,
`force-qualified-digest-unit-47.json` and `schema-inventory-27.json`.

## Commit ancestry and image deletion

Commits now record the exact parent target and return the committed
manifest digest. Image inspect exposes the saved parent. Default deletion
walks the untagged parent chain and stops at named or container-owned
images. `noprune=true` preserves the ancestors. Archive operations
wait for the guest to report readiness, which fixes the immediate
start-then-commit race in the baseline case.
[Pinned Docker Engine image builder](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_builder.go)

DC-141 matched in 5.457 seconds on Conjet and 12.797 on Docker Engine
29.10.1 with verified cleanup. DC-140 passed in 5.502 seconds on the
same app. Two metadata tests and strict bundle signature verification
passed. The executable SHA256 is
`97c5a27f69f60db817db7ff47e5870799ba5b0977be0d4e7d7c606ba9676a6d2`.
See `cold-compare-dc-141-ancestor-prune-48.json`,
`ancestor-prune-unit-48.json` and `schema-inventory-28.json`.

## Platform-qualified image deletion

API 1.57 image deletion accepts repeated JSON `platforms` parameters and
requires `force` to withdraw a staged manifest. Conjet persists the change
before reclaiming image content. Two indexes that share the manifest keep
their tags and show the platform as unavailable, including after restart.
Reloading the archive restores the manifest and both listings.
[Pinned Docker Engine image deletion](https://github.com/moby/moby/blob/54cd494/daemon/containerd/image_delete.go)

DC-142 matched in 5.521 seconds on Conjet and 12.103 on Docker Engine
29.10.1. Both lanes verified one restart and cleanup. DC-130 passed in
3.618 seconds and DC-132 passed in 4.051 seconds on the same Conjet app.
Two tag metadata tests and strict
bundle signature verification passed. The executable SHA256 is
`db471d851106eb1bba13b4ae05068450c23695d7a61c168c3551db84463a8365`.
See `cold-compare-dc-142-platform-delete-49.json`,
`platform-delete-unit-49.json` and `schema-inventory-29.json`.

The paired case has one staged Linux ARM64 manifest and one advertised
unstaged platform. Deletion with several staged platforms and retention
for a container that pins the withdrawn platform need separate runtime evidence.

## Health-check startup and history

The optimized app from `2572ce9` returned HTTP 400 for `StartInterval`
in DC-116. The repaired app schedules the first probe from guest
startup, counts failures according to the startup window and current
health, and uses the regular interval after startup. Inspect retains five
probe results with timestamps, exit codes and bounded output.
DC-116 matched in 5.880 seconds on Conjet and 13.350 on Docker with
verified cleanup. Three focused health tests passed. The optimized app
passed strict signing verification. Its SHA256 is
`600be2b4a2d9d0b3d9bf4071583b2fe46f12814e04692c6fdf84188f6e7c327e`.
See `cold-native-dc-116-baseline-23.json`,
`cold-compare-dc-116-health-23.json` and `health-check-unit-23.json`.

The same app ran the complete DC-068 Compose readiness fixture in
9.883 seconds with pinned Compose 5.8.1 and verified cleanup. It checked
started, healthy and completed dependencies, `up --wait`, and failure
of unhealthy and failed-job dependencies. See
`cold-native-dc-068-health-regression-23.json`. The reference evidence
for DC-068 retains its original package and case budget. The complete
reference fixture previously took 5.709 seconds after setup, and the
bounded Docker launcher takes about ten seconds to provision and load
Alpine before running this family.

`health-check-api-v144-coverage-23.json` records DC-116 evidence on
20 API 1.44 routes, responses and health fields. Seventeen rows have
full credit on this app and three shared routes have partial credit.
The comparison and schema receipts use the runner from `b2a5041`.
Clippy still reports the 13 existing PSCI and HVF FFI errors. See
`health-check-clippy-23.log`.
[Docker health monitoring source](https://github.com/moby/moby/blob/54cd494/daemon/health.go)

DC-117 reproduced missing health events on app `600be2b4…` despite
three observed inspect transitions. The repair publishes each status
change in the container event log with the current container actor.
Repeated probes in the same state emit no event. The case matched in
5.154 seconds on Conjet and 13.774 on Docker, including cleanup.
The optimized app SHA256 is
`f694cd7bdde7277b11c2b7d088701f60e83fd677d9b1ee07fdcb959efb15246a`.
It passed strict signing verification and the DC-116 Conjet regression
in 5.266 seconds. See `cold-compare-dc-117-health-events-24.json`,
`cold-native-dc-116-health-events-regression-24.json`, and
`health-events-api-v144-coverage-24.json`. The audit retains both
initial fixture rejections for their RFC 3339 event query. The qualified
fixture uses Unix seconds with a fractional part.

DC-118 reproduced discarded probe output on app `f694cd7…`. The
guest now advertises a capability for retaining buffered health-probe
output when a running probe times out. The host requests that response
only from a supporting guest. Ordinary exec deadlines use the existing
error response. The matched fixture verified the 200 ms diagnostic,
captured output, the reaped probe PID, and health recovery without
restarting the container. Conjet took 5.436 seconds and Docker 14.173,
including setup and cleanup.

The optimized app SHA256 is
`4f45c4b156067fad0bafb94b83d987f59f86bba49cf2c982cfbaf7fbc2318e92`.
The rebuilt Linux ARM64 guest SHA256 is
`36d0398873059652f2d9d482ebeab709ad6816a18ad8d1abd460f1f373262f5e`.
Both app variants passed strict signing verification. DC-117 passed in
5.335 seconds with the new host and the earlier guest. See
`cold-compare-dc-118-health-timeout-25.json`,
`cold-native-dc-117-older-guest-regression-25.json`, and
`health-timeout-api-v144-coverage-25.json`. The API receipt credits
`HealthConfig.Timeout` and records this case on the shared result
code and output fields. Clippy still reports the 13 existing PSCI
and HVF FFI errors in `health-timeout-clippy-25.log`. The fixture covers timeout
reporting and termination of the running probe. Docker's separate exec
startup allowance remains open for qualification.

## HTTPS registry qualification

DC-113 ran on the optimized app from `4fbf1db` and pinned Docker
29.10.1. It used a dedicated TLS registry that issued a Basic
challenge, one verified restart to activate scoped trust on each
engine, and a credential helper under an isolated Docker config.
Both engines rejected invalid credentials, pulled by digest after
login, erased the helper entry on logout, and denied a later pull.
The fixture also checked helper write failure and credential
redaction. Its scoped trust and servers were removed during
teardown. The full cases took 6.416 seconds on Conjet and 13.561 on
Docker. See `cold-compare-dc-113-https-basic-19.json`. This
comparison used the fixture from `56b867a`.

DC-111 matched on the same app in 7.859 seconds and Docker in
13.432 seconds. The reference prepares the temporary certificate
chain while the disposable VM boots. Both engines performed the
two verified replacements, removed scoped trust, and passed
fixture and runtime cleanup. The Conjet lane also verified that
the offered token redirect never reached its destination. See
`cold-compare-dc-111-bearer-boot-trust-20.json`. The earlier
Docker timeout remains in the reconciliation.

DC-114 used two distinct HTTPS listeners. Conjet requires a per-registry
issuer mapping between two authorities in the private trust profile. The
fixture verified that the issuer received credentials and the registry
received the resulting Bearer token. It checked helper storage,
digest pull, logout, denied pull, and both authorities' cleanup.
The comparison took 6.663 seconds on Conjet and 13.915 seconds on Docker.
See `cold-compare-dc-114-https-issuer-21.json`. The optimized Conjet app
SHA256 is `e8916f35ebc21b7cc2a969dd8e7bd86a3cb72c74541a5e32c44b19e93bcb356c`.
It passed strict signing verification and the DC-111 candidate regression
in 6.868 seconds. Nine registry unit cases passed independently, with the
slowest taking 0.014 seconds. See `registry-token-authority-unit-21.json`
and `cold-native-dc-111-https-issuer-regression-21.json`.
Clippy reported the existing 13 PSCI and HVF FFI errors. See
`registry-token-authority-clippy-21.log`.
[Docker Registry authentication](https://docs.docker.com/reference/api/registry/auth/)

DC-115 verified that Engine login returned the issuer's offline token,
the CLI stored it in its credential helper, and a private digest pull
used a pull-scoped refresh grant at the approved issuer. Both engines
rejected an invalid token and denied pull after logout. The full cases
took 6.161 seconds on Conjet and 14.273 on Docker, including verified
runtime and fixture cleanup. The optimized Conjet app SHA256 is
`5d8fc43e329a9522fe3689733223f126ac9f188fb9e1a1c5faeba6cd6d687e82`.
The app passed strict signing verification and the two-restart
DC-111 candidate regression in 6.967 seconds. Ten focused registry
unit tests passed. See `cold-compare-dc-115-identity-refresh-22.json`,
`cold-native-dc-111-identity-refresh-regression-22.json` and
`registry-identity-refresh-unit-22.json`.
The existing PSCI and HVF FFI Clippy errors remain recorded in
`registry-identity-refresh-clippy-22.log`.
[Docker 29.10.1 registry login](https://github.com/moby/moby/blob/54cd494/daemon/pkg/registry/auth.go)

## Cold restart and process compatibility

The cold launchers now run DC-109 against the same storage across a
verified runtime restart. Conjet stops and starts its private VM through
the daemon control socket and checks that the replacement Core process
belongs to that daemon's session. The Docker lane stops the original
dockerd gracefully, then checks the replacement guest PID, unchanged
guest boot ID, read-only seed device, and a new SSH socket peer.

| Case | Conjet seconds | Docker seconds | Outcome |
| --- | ---: | ---: | --- |
| DC-104 container PID, top and inspect aliases | 4.849 | 13.823 | Matched |
| DC-106 guest CPU count and live affinity update | 5.853 | 13.403 | Matched |
| DC-109 anonymous volume restart and persistence | 6.757 | 13.924 | Matched |

Conjet restarted Core and Docker restarted dockerd for DC-109. The
Docker lane ran the pinned containerd as a separately supervised process
in the same private VM, following the upstream service configuration.
The original dockerd stopped at 11.470 seconds and the replacement
verified the API at 12.405 seconds. Both engines confirmed the original
volume data and labels after restart. The reference shut down both
services, reaped its host processes, and removed the private runtime.
Both lanes verified the production fingerprint. The paired receipt is
`cold-compare-dc-109-service-06.json`.
[Upstream Docker service](https://github.com/moby/moby/blob/master/contrib/init/systemd/docker.service)

Earlier Docker attempts timed out before verifying the replacement. The
evidence directory contains `cold-*-dc-104-paired-03.json`,
`cold-*-dc-106-paired-03.json`, `cold-*-dc-109-paired-03.json`, and
`cold-reference-dc109-direct-01.json`. The latest consolidated
`cold-paired-ledger-03.json` accepts eight matched cases, records 102
incomplete cases, and records DC-055 as blocked on an independent LAN
peer under its harness revision. It predates the focused DC-016 and
DC-109 comparisons. No receipts were rejected. DC-043 matched on the focused reference
replay after an earlier timeout. Both DC-044 reference replays timed out
while cleaning up fixture resources. Its earlier match remains recorded
in `cold-paired-ledger-02.json`. Started timeouts retain elapsed time,
phase and runtime cleanup evidence alongside the unstarted cases.

The next focused run matched DC-016 in 4.112 seconds on Conjet and
12.350 seconds on Docker. Both returned identical PTY dimensions,
merged PTY output, separated non-TTY streams and the expected exit
codes. The fixture uses two bounded API connections within one
thread so teardown can close the attach stream directly.
The paired receipt is `cold-compare-dc-016-exec-auth-04.json`.

Two concurrent non-TTY execs then verified independent stdin EOF,
stdout, stderr, and exit statuses. Closing a third client's socket
made the original app report exit 125, while Docker continued the
guest command and returned 23. The fix keeps draining guest output
after client close, allowing the command to finish and report its
own status. The repaired app passed in 5.621 seconds and Docker
passed in 13.626 seconds, including cleanup. The package app SHA256 is
`afd857c490917965b897927fac2e56d71f24ef5ba578de97b72682c8c81b6e18`.
The reproduction and fixed comparison are
`cold-compare-dc-016-disconnect-11.json` and
`cold-compare-dc-016-disconnect-fixed-12.json`.
[Docker 29.10.1 exec router](https://github.com/moby/moby/blob/54cd494/daemon/server/router/container/exec.go)

The same optimized Conjet app passed DC-111 in 6.944 seconds,
including two verified Core restarts, HTTPS token exchange, invalid
credential rejection, credential-helper pull, logout, denial after
logout and helper write failure. The fixture removed the private
trust policy and credentials and reaped its server. The launcher
verified runtime and scratch cleanup and the production fingerprint.
The receipt is `cold-native-dc-111-exec-auth-04.json`. A subsequent
focused case supplied the same deterministic OCI image with a real
gzip layer to both engines. The packaged native case passed in
8.638 seconds. The Docker lane authenticated the scoped TLS relay
and verified CA removal. It timed out during the second restart and
stopped both dockerd and containerd during cleanup in 14.287 seconds
overall. Receipts are `cold-native-dc-111-service-09.json` and
`cold-reference-dc-111-service-09.json`.

`cold-native-dc-111-redirect-10.json` adds the negative case on the
same packaged Conjet binary. The registry offered an HTTP 307 HTTPS
redirect during the authenticated token exchange. The Engine rejected
it, the destination saw no request, and the response leaked no
fixture credentials. The remaining DC-111 checks and both restarts
passed in the same 8.002-second case with verified cleanup.

## Initial bounded cold paired qualification

The new reference launcher starts a private Lima 2.3.0 VZ VM from a
sparse disk verified against the pinned Debian 12 image. It starts
rootful Docker Engine 29.10.1 from a separately prepared, read-only
seed. The case verifies the running kernel and Docker hashes, then
authenticates the private Docker socket before the fixture.

| Case | Conjet seconds | Docker seconds | Pair |
| --- | ---: | ---: | --- |
| DC-001 | 4.367 | 12.760 | Pass |
| DC-002 | 3.963 | 12.765 | Pass |
| DC-003 | 3.883 | 12.652 | Pass |
| DC-043 | 5.754 | 13.674 | Pass |
| DC-044 | 5.601 | 13.579 | Pass |
| DC-108 | 4.822 | 13.370 | Pass |
| DC-110 | 5.460 | 13.827 | Pass |

All durations include setup and teardown. Both launchers verified
production fingerprints and removed their scratch directories. The
reference verified dockerd shutdown and host process reaping for
all seven runs. For the four volume cases, it loaded the same Alpine
manifest used by the candidate from the app's BootOCI content.
It checked every blob against its descriptor and confirmed the
loaded digest through the Docker API before the fixture. The
manifest, config and layers kept their original content bytes.

`cold-paired-ledger-02.json` accepts seven matching comparisons and
records 104 incomplete cases across the 111-row matrix.
`cold-native-dc*-paired-02.json` and
`cold-reference-dc*-paired-02.json` preserve the separate runtime
receipts. The `paired-01` receipts retain the earlier volume timeouts.
The prepared boot disk logical digest is
`9dae321a76e058452c7f96e4b24c8fa3ce08a20ba1e6150ea8e93aefa2c97a32`.
The Docker and kernel identities are unchanged from the historical
reference lane.

## Bounded cold candidate qualification

The optimized app from `9eec3d3` passed these individual cold
candidate runs. Timings include a private app copy, daemon and VM
startup, fixture setup and execution, clean guest shutdown, host
process reaping, scratch removal and the production fingerprint check.
Every case used one 15-second monotonic deadline with four seconds
reserved for teardown.

| Case | Contract | Total seconds |
| --- | --- | ---: |
| DC-001 | API negotiation | 3.973 |
| DC-002 | API responses and volume filters | 3.765 |
| DC-003 | HTTP framing | 3.795 |
| DC-043 | In-use volume protection | 5.609 |
| DC-044 | Volume copy-up | 5.326 |
| DC-108 | Local volume lifecycle and filters on API 1.57 | 4.240 |
| DC-110 | Scoped local volume prune | 4.170 |

The ExternalSSD evidence directory contains `cold-native-dc*-02.json`,
`cold-native-differential.log` and `cold-native-session-cleanup.log`.
All 26 differential harness unit tests passed. A separate process test
verified reaping across process groups within one private session.
The seven candidate passes leave the paired ledger incomplete until
matching reference receipts exist.

The pinned reference lane's historical lifecycle trace took about
14 seconds to reach dockerd startup, before fixture execution and
teardown. These initial candidate-only runs preceded the prepared
reference disk and offline Alpine work recorded above.

## Resumed implementation and qualification

The optimized Conjet 3.1.3 app contains `6e8ff92` for local volume
prune and list filters, `d4784d3` for same-origin HTTPS Bearer auth,
and `9eec3d3` for attached non-TTY exec streams. `b817dd5` adds
DC-111 for trusted HTTPS login, helper storage, authenticated pull,
logout, and denial of a subsequent private pull. It changes the
fixture only. The historical sections below retain their original
artifact identities and budgets.

- All 121 native Rust tests and 45 compatibility harness unit tests
  passed individually with confirmed cleanup. The slowest took 0.669
  seconds. The optimized Linux ARM64 guest compiled, and the staged app
  passed strict signature verification. Rust formatting passed. Clippy
  still reports 13 pre-existing errors in PSCI and HVF FFI. The packaged version command took 1.81 seconds.
  The read-only DMG mount passed signature verification and matched
  six package-file hashes. It detached within the 1.12-second case.
- The host TLS fixture verified the trusted chain, rejected an
  unrelated CA, denied an anonymous token request and served an
  authenticated manifest in 0.483 seconds including cleanup.
  This check exercised the fixture server. Conjet and Docker
  registry interoperability on the packaged engines is pending.
- The DC-055 host-only check confirmed that loopback and both
  mixed-address paths worked with their applicable listener
  bindings. LAN-to-LAN connected but timed out at accept with either
  a LAN-specific or wildcard bind. The check took 2.05 seconds and
  closed all sockets. An authorized independent LAN peer is needed
  to distinguish host self-traffic from ingress from another machine.
- The actual ChumMem source importer submitted one synthetic Codex
  session and one prompt event to a dynamically allocated loopback
  mock in 0.302 seconds, including cleanup. The mock verified the
  project and session IDs through start, bulk events and end.
  Cold builds, the real services, database persistence and the
  dashboard remain incomplete on this package.
- DC-033 and DC-056 retain 150-second duration contracts. DC-105
  retains its 35-second idle period. The longer attached non-TTY
  contract also needs a qualifying observation window. The current
  cap precludes these full-duration checks. The cold launchers
  deferred all 88 baseline and 23 expanded cases before provisioning.
  The current package ledger has zero passes, failures, partial
  results, blocked rows or untested rows, and 111 incomplete cases.
  DC-055's host failure remains separately recorded.
- ARTEX remains blocked for the unchanged workload. The Dockerfile
  initializes automated reconnaissance and fuzzing modules.
  The prior Core dynamic-memory and persistence receipts retain
  their original artifact identities. Both remain incomplete on
  this package.

The `resume-9eec3d3-*` receipts in the ExternalSSD evidence directory
contain the package hashes, focused checks and deferrals. Static
inventory results leave 1,946 of 2,270 CLI rows unmapped, 208 blocked
by plugin or service prerequisites, and 116 mapped and untested on
this package. The pinned schemas have 1,562 of 1,774 Engine API 1.44
rows, 1,823 of 2,003 Engine API 1.57 rows and 355 of 402 Compose rows
unmapped. The BuildKit and OCI inventories still have 28 of 37
operations unmapped. These operation-level records distinguish
missing mappings from established implementation bugs.

## Inventory

| Surface | Status |
| --- | --- |
| CLI commands and flags | Frozen help verified for 493 paths. The latest mapping receipt lists 112 mapped rows, 1,950 unmapped rows and 208 blocked rows. The package coverage receipts identify the exact tested invocations. |
| Engine API 1.44 and 1.57 | Pinned specifications verified. API 1.44 has 1,562 of 1,774 rows unmapped. API 1.57 has 1,828 of 2,003 rows unmapped. |
| Compose schema | Compose 5.8.1 pins compose-go 2.17.0. The schema has 355 of 402 rows unmapped. |
| BuildKit session and OCI registry | Pinned declarations cover 19 BuildKit session RPC or transport entries and 18 OCI registry method and endpoint entries. Six OCI method and path contracts have matched package receipts. Three BuildKit session declarations have mapped fixtures and still need versioned operation traces. The other 28 declarations are unmapped. |
| Optional CLI plugins | Documented help paths recorded. Missing executables and their operations remain blocked. |

`command-inventory-09.json` maps the observed Buildx named contexts,
local cache import and export, Bake group execution, build arguments,
and Compose's explicit rebuild. `schema-inventory-12.json` maps tested
Compose model fields including health dependencies, deployment limits,
file and environment sources, and Watch hooks. It leaves fields open
when the prior mapping exercised only a Buildx flag or an Engine API
setting.

`command-inventory-10.json` adds nine CLI mappings from existing cases,
including explicit socket selection, formatted version output,
registry-qualified tagging and inspection, and Compose stop hooks.
`schema-inventory-15.json` adds 49 Engine API 1.44 mappings from the
container, image, and Swarm fixtures. It leaves the positive managed
plugin operations open.

## Audited gaps

| Order | Contract | Status |
| --- | --- | --- |
| 01 | Interactive Docker and Compose exec | Reference matched for the bounded DC-089 fixture. Docker and Compose passed input, initial dimensions, resize, Ctrl-C, exit status, and disconnect. Compose also passed non-TTY stdin EOF and split output. DC-016 wire TTY and split output passed. DC-105 matched both stock clients after 35 seconds of silence. Longer non-TTY exec remains open. |
| 02 | Pull a previously absent image while PostgreSQL remains active | Reference matched. DC-090 held the same PostgreSQL backend and ran the newly pulled image. DC-091 canceled at a held registry response, verified no tag and retried while a sibling service ran. |
| 03 | Compose watch sync to a missing destination | Reference matched. DC-092 synced and edited files in absent and existing destinations, preserved mode and ownership, and kept ordinary copying to a missing parent rejected. |
| 04 | Docker and Compose container top | Reference matched for Docker top with named columns and default Compose top. DC-093 distinguished each sibling and removed the exited process from the listing. |
| 05 | Write and cancel a container filesystem export | Reference matched for a running container. DC-094 read Docker and Compose tar streams, verified changed bytes, mode and symlink, excluded the mounted data, and canceled midstream without stopping the service. |
| 06 | Commit a running container and run the new image | Reference matched. DC-095 retained the parent layers, applied a writable diff with a file deletion, preserved configuration and excluded volume data. Both commit clients preserved the source lifecycle and pre-paused state. |
| 07 | Registry push with opaque upload IDs | Reference matched for the real Distribution registry (DC-038) and opaque-session registry (DC-096 and DC-097). The cases verified digest retrieval, authorization rejection, connection loss, and a successful retry. |
| 08 | Compose publish over trusted HTTPS | Reference matched in DC-098 on the optimized bundle with distribution inspect. Both pinned Compose clients rejected an unrelated CA, published and reloaded the model, and verified that the separate application index includes the resolved service image. |
| 09 | Bridge transformation listing | Reference matched. DC-099 verified an empty listing, one labeled transformation beside an ordinary image, the list alias, reference glob and their intersection. |
| 10 | Bridge transformation creation from a mutable tag | Reference matched. Both cold creates required the image to be pulled first. DC-100 resolved the mutable tag to the checked index, used the Linux ARM64 child, and extracted identical templates without starting the container. |
| 11 | Bridge convert with a service, volume and active sibling | Reference matched. DC-101 ran the official transformer after two cold pulls, resolved the service port names to container ports, linked the volume claim, and confirmed the live sibling remained usable. |

## Optimized package qualification

| Contract | Status |
| --- | --- |
| All 88 baseline cases | 87 of 88 reference matched on the optimized app from `af48682`. DC-055 remains failed. All 88 matched on both `880de9b` and `afdb55c`. Each ledger preserves its own failed attempts and focused replays. |
| Expanded CLI, API, Compose and Buildx cases | All 18 registered cases matched on the optimized bundle from `af48682`, including DC-098. The full operation inventories remain open. |
| ChumMem from an empty store | Cold source builds and stack checks passed as separate bounded cases on optimized apps from `880de9b` and `af48682` at four vCPUs and 4 GiB. The runtime loaded the verified build outputs, pulled PostgreSQL, and exercised ports, worker completion, interactive exec, Codex JSONL import, and persistence across a native VM restart and Compose recreation. The single-window cold build-through-startup attempt remains failed. |
| ARTEX Compose build | Blocked. The unchanged Dockerfile installs and initializes automated reconnaissance and fuzzing modules. |
| Core dynamic-memory growth, reclaim and data integrity | Reference matched on the optimized package. DC-033 and DC-034 covered 150-second stability and mixed PostgreSQL and BuildKit pressure. DC-032 matched at 4 GiB. Its earlier 2 GiB failure remains recorded at the live-service floor. |
| Optimized app and DMG structure | Staged locally with ad-hoc signatures and verified. The read-only mounted app passed strict signature verification and the test image was detached. |
| Existing performance baselines | The frozen native-versus-Kiri lifecycle row completed five pairs and 40,000 measured operations. Other changed hot-path workloads, equivalent Kiri guest teardown, energy, and second-host qualification remain open. |

Local receipts for this work are under
`/Volumes/ExternalSSD/dev_workspace/tmp/conjet-command-compat-receipts`.
A fixture, help response, or historical receipt alone does not qualify a row.

## Recorded receipts

- `dc089-candidate-baseline.json` reproduced Conjet rejecting the clients’
  nonzero console size before entering the guest.
- `dc089-comparison.json` passed on the patched optimized app and the reference.
  The measured fixture times were 9.22 and 9.32 seconds. The candidate and
  reference negotiated API 1.44 and 1.57, respectively.
- `dc016-comparison.json` passed on the same optimized app and reference.
- Both launchers verified isolated runtime teardown and unchanged production
  fingerprints. Earlier failed attempts remain in the receipt directory.

- `dc090-candidate-baseline.json` reproduced the idle-guest rejection with
  PostgreSQL running and an open database connection.
- `dc090-comparison-01.json` passed. Candidate and reference fixture times were
  37.05 and 22.71 seconds. The database backend and container identity held
  and the previously absent image ran.
- `dc091-comparison-01.json` passed on the same app. Both engines left the
  tag absent after cancellation and ran the image after retry.

- `dc092-candidate-baseline.json` reproduced Compose Watch failing when the
  archive contained a file in a missing subdirectory.
- `dc092-comparison-01.json` passed against the optimized app. Both clients
  synchronized both edits with mode 0640 and ownership 1234:2345. The tar
  member parents stayed scoped to the existing destination.

- `dc093-comparison-02.json` passed on the optimized app and reference.
  Docker top reported the requested PID, PPID, command and argument
  columns. Compose top reported the two live markers, excluded the
  sibling and stopped reporting the terminated process.

- `dc094-comparison-01.json` passed for Docker export and Compose export,
  including a client canceled after reading half the archive. Export
  from stopped containers and full large-root compatibility are open.

- `dc095-comparison-02.json` passed for both official commit clients. The
  first candidate attempt passed the workload assertions but retained
  untagged layers. The fixture now removes its exact immutable image records
  and the launcher verifies the starting resource inventory was restored.

- `dc096-candidate-baseline.json` reproduced rejection of a non-UUID upload
  handle. `dc096-comparison-02.json` passed with the same handle format and
  both query fields. The candidate reused its resident boot root when the
  pulled registry alias had the same verified image configuration.
- `dc097-comparison-02.json` passed after dropping an in-progress blob
  connection. The candidate abandoned zero registry sessions and the
  reference abandoned two in this fixture. The disposable registry cleared
  any residual sessions before retry.
- `dc038-comparison-01.json` passed against a separate pinned Distribution
  registry on the same optimized candidate.

- `dc098-comparison-01.json` records the common Compose certificate failure.
  The fixture verified the certificate with its private CA and supplied the
  same CA file to both Compose invocations. Host trust settings stayed
  untouched. Neither run published an artifact.

- `dc099-candidate-01.json` shows the image-label query reached the new
  handler but did not match the seeded transformation.

- `dc099-comparison-02.json` passed after image summaries began reading
  labels from the verified stored image configuration. The earlier candidate
  receipt that returned an empty list remains available.

- `dc100-comparison-02.json` passed. The recorded tag, index, and ARM64
  child digest are in the fixture. The client-generated Dockerfile and
  all template file hashes matched the reference.

- `dc034-comparison-01.json` passed on the Bridge-create optimized package.
  The PostgreSQL and BuildKit output checksums matched. Conjet recorded
  guest pressure, a single prepared-snapshot eviction, and removal of the
  prepared slot after recovery. The candidate fixture took 80.23 seconds.

- `final-core-01-comparison.json` records all three cases on the Bridge-convert
  optimized package. DC-033 and DC-034 matched. DC-032 recorded a populated
  PostgreSQL cgroup for 90 idle seconds and zero service shrinks at its
  2,048 MiB configured capacity. The reference passed.
- `final-core-032-4096-01-comparison.json` passed with the same assertions.
  The candidate target fell from 4,096 to 2,816 MiB across five live-service
  shrinks, rose to 4,096 MiB for the burst, and matched both data checksums.
  Candidate and reference times were 131.34 and 115.45 seconds.

- `dc101-candidate-baseline.json` reproduced a permission error reading
  Bridge's host-owned input directory from the transformer. The reference
  fixture uses the disposable Lima VirtioFS mount with a verified witness.
  `dc101-comparison-02.json` passed after the scoped bind lease exposed
  host-owned inputs to the matching workload UID and supported nested output
  directories. The candidate and reference took 13.52 and 9.78 seconds.

- `command-inventory-05.json`, `schema-inventory-06.json` and
  `protocol-inventory-01.json` list the frozen operation mappings and
  uncovered rows.
- `chum-mem-cold-01.json` records the source snapshot, four absent images,
  the API build at its 220-second command limit, and verified runtime cleanup.
  The worker, web, and integration checks were never reached.
- `stage-dmg-01.log` records the HFS+ image checksum and the failure to
  mount at an explicit ExternalSSD mountpoint. `dmg-attachment-02.log`
  records successful verification at the macOS-managed read-only mount
  and confirms that no device for the image remained attached.

## Optimized package from `880de9b`

The second sweep uses the same optimized Conjet 3.1.3 bundle as the
ChumMem source and VM restart checks. The candidate uses two vCPUs and
2 GiB for the standard fixtures, two vCPUs and 4 GiB for DC-032 through
DC-034, and four vCPUs and 4 GiB for DC-106. Core dynamic memory stays
enabled. The rootful Linux ARM64 reference uses Docker Engine 29.10.1.
Both lanes use the pinned Docker, Compose, and Buildx clients.

The paired results are under `package-880de9b-sweep/`.
`qualification-ledger.json` records 88 baseline passes and 17 expanded
passes. DC-098 is blocked. The remaining matrix counts for failed,
partial, and untested are zero after replay. Earlier attempts are
retained with both engine results and their fixture hashes.
`command-coverage.json` has 100 passing mappings. The three publish
mappings remain failed in the command gate because their shared
fixture stopped at TLS trust. Another 1,959 commands and flags remain
unmapped, with 208 optional command rows blocked.

The first lifecycle pass omitted the pinned SDK environment on both lanes.
`sdk-replay-comparison.json` records the successful Java SDK and
Testcontainers cases. The original failures remain in the ledger.
`capacity-comparison.json` reports all four online CPUs and checks
affinity at creation and after an update.

The first registry pass did not witness the drop on Docker in DC-097.
`registry-replay-comparison.json` records the interrupted upload, absent
partial tag, and successful retry on both engines. The first Compose
Watch pass did not find the failed hook in Docker's exited-container
listing. `compose-watch-replay-comparison.json` confirms the failed hook,
its cleanup, and the full Watch sequence on both engines. The first
Swarm quorum pass lost Conjet’s isolated manager connection at restart.
`quorum-replay-comparison.json` verifies majority writes during the
partition, minority write rejection, and identical recovered manager
state. The sweep script reported a parse error after it wrote the Core
comparison. The separate replay invocation exited successfully.

`core-comparison.json` matches all three Core cases. DC-032 kept
PostgreSQL healthy through reclaim and a query burst. DC-033 observed
PostgreSQL and Redis for 150 idle seconds and compared the persisted
data digest, guest pressure, faults, I/O, and host memory. DC-034
overlapped PostgreSQL transactions and a BuildKit build, then checked
reclaim. The longest case was DC-033 at 193.79 seconds on Conjet and
176.96 seconds on Docker. `network-comparison.json` records 150
seconds of silence on the same published TCP connection before both
engines transferred bidirectional payloads and closed on stop.

`dmg-structure.json` verifies the read-only mounted app signature and
matches the app executable, CLI, daemon, VMM, guest launcher, and
kernel digests against the qualified bundle. The image was detached
after inspection. Its SHA256 is
`ca3d6f2bd408e3dda23d9ed155d8e144cefca69e4571e40749a290c44464779b`.

## Compose publish over HTTPS

`publish-trust-01-comparison.json` records what happened after the
pinned Go 1.27.4 Compose executable was given the fixture CA through
its process environment. Both lanes reached service digest resolution
in `publish --app`. The reference engine could not reach the registry
on the host loopback. Conjet returned an unsupported-operation error
for `GET /distribution/{name}/json`.

The fixture now supplies its CA only to the Compose processes and the
isolated engine profiles. It forwards the registry port into the
reference VM and removes the relay and trust files during teardown.
The native distribution route reads metadata from the configured
registry origin using the existing bounded transport and credential
scope. It computes the manifest descriptor without staging an image.

`package-880de9b-sweep/publish-trust-04-comparison.json` passed on the
new optimized bundle and Docker Engine 29.10.1. It verifies a rejected
unrelated CA, trusted model publication and reload, tag and digest
resolution, Docker manifest platform metadata, missing-tag behavior,
and the separately published OCI application index. Compose reloaded
the application model with the original service tag pinned to the
exact image digest. Conjet took 2.98 seconds and Docker took 7.64
seconds for the case, with two verified engine restarts in each lane.
The host trust store was not changed. The earlier trust and fixture
failures remain in their attempt receipts.

`distribution-regressions-comparison.json` matched all seven nearby
registry and Bridge cases on the newer bundle. The package ledger
`distribution-qualification-ledger.json` records two baseline and six
expanded matches. `schema-inventory-13.json` adds five tested Engine
API 1.44 mappings. The earlier 88-case sweep and ChumMem receipts
belong to `880de9b`. The newer app's matrix is recorded below.

`distribution-dmg-structure.json` records strict signature verification
of the read-only mounted app, six matching binary and kernel digests,
and detachment. The DMG SHA256 is
`c27341339f3fca9fbb689f2b382cae22a58a4e9b4b2854b5e0d93203cdfa693d`.

## Parallel functional qualification

`package-af48682-sweep/parallel-overlap.json` records overlapping Docker
reference intervals and two simultaneous Conjet runtimes. Buildx and
Compose used one two-worker batch. The SDK ecosystem and advanced cases
used a second batch. Each worker kept its own home, Docker configuration,
socket, app, and guest disk. Both workers took the full production
fingerprint before entering runtime setup and after both had verified
their own teardown. Core memory, upgrade, CPU capacity, multi-node
Swarm, and the published-port replay used solo sessions.

The first network sweep and its solo replay both timed out during the
TCP echo in DC-055 while Docker passed. The reference Compose Watch
attempt missed an exited hook on the first read. The solo replay
matched, including the failed hook's exit status and cleanup.

Two further DC-055 candidate attempts retained all original assertions.
Both loopback echoes passed. The LAN client connected to the host's own
LAN address but received no echo. During that timeout the Conjet
listener was present, the caller was established, and the guest had
no established TCP socket for the probe. A standalone host TCP echo
with no Conjet VM independently timed out at the LAN address while
loopback accepted and echoed the payload. These results leave the
failure's cause unresolved and DC-055 failed.
`diagnostic-DC-055-02-candidate.json` and
`host-lan-echo-control.json` retain the observations.

`package-af48682-sweep/qualification-ledger.json` verified 21 paired
receipts and records 87 baseline and 18 expanded matches. All three
Core memory cases matched, including the fixed 150-second stability
observation. The ledger retains the single baseline failure.
`command-coverage.json` credits 112 exact CLI rows, with 1,950
unmapped and 208 optional rows blocked. `schema-runtime-coverage.json`
credits 203 Engine API 1.44 rows and records three DC-055 failures for
that version. It credits 46 Compose schema rows. That bundle has no qualifying
Conjet runtime receipt for Engine API 1.57.

`protocol-runtime-coverage.json` verifies six OCI method and endpoint
mappings on the same package, including the published registry's
`GET /v2/` response. DC-097 remains an interruption and retry pass.
Its transport fixture can disconnect during either PATCH or PUT, so
its receipt leaves the exact PATCH operation open. The three mapped
BuildKit declarations need operation traces and version evidence
from both lanes. The protocol coverage gate remains open.

## Private registry login and logout

DC-107 matched on the optimized registry-login bundle and Docker Engine
29.10.1. Both clients used API 1.44 and the pinned Docker CLI. The
fixture called `POST /auth`, rejected an invalid password, stored a
valid login through an owned credential helper, pulled the private
image, erased the credential on logout, and confirmed that a subsequent
pull failed. It also verified that a helper write failure reached the
caller and that no credential appeared in the CLI output or config file.

`dc107-baseline-candidate-02.json` reproduces the missing Engine operation
before the patch. `dc107-comparison.json` verifies the new app, both Engine
identities, the exact fixture, 0.71 and 1.04 seconds of measured fixture
time, and cleanup and production invariants on both sides.
`dc107-command-coverage.json` credits four CLI rows and
`dc107-schema-runtime.json` credits the API 1.44 request and response.
The versioned receipt carries no API 1.57 runtime credit.

The registry-login bundle accepts origins already approved by the
existing registry policy. The paired fixture uses an approved loopback
registry with a Bearer challenge. This older bundle predates the
HTTPS Basic qualification in DC-113 and the same-origin HTTPS Bearer
implementation in `d4784d3`. Docker Hub sign-in and identity-token refresh
were unsupported by this route. The default Swift build system
failed the stage at SwiftTerm's Metal compilation. Staging succeeded
with the repository script's native Swift build option, and the
completed app passed strict signature verification.

`dc107-registry-neighbors-comparison.json` matched the authenticated
SDK pull, private registry TLS pull, and canceled pull and retry.
`dc107-package-ledger.json` records the four matched cases on this
new bundle. The broader 87/88 baseline and 18/18 expanded sweep
belongs to `af48682`. The new bundle still needs a full sweep.

## Explicit Engine API 1.57 named volumes

DC-108 reproduces the prior bundle's rejection and matches Docker
Engine 29.10.1 on the optimized volume API bundle. The fixture uses
literal 1.57 requests to create a labeled local volume, inspect it,
filter the list, and check the missing and conflict responses.
An API 1.44 container writes data to the same volume. A forced
1.57 removal is refused while the volume is referenced, and the
data remains readable. Both lanes remove the volume and verify
the missing-volume and forced-removal responses.

`dc108-comparison.json` records 0.22 and 0.55 seconds for the checked
fixture and verified cleanup. `dc108-schema-runtime.json` credits 28
exact 1.57 rows. This focused receipt credits zero 1.44 rows. Of the
2,003 rows in the pinned 1.57 schema, 143 remain mapped and untested,
1,828 remain unmapped, and four retain their Windows-only exclusions.

The endpoint negotiates API 1.44. The explicit 1.57 route scope covers
the named local volume operations above. Local driver options,
anonymous volumes, volume pruning and Swarm volume operations still
require their own implementation or evidence. The router validates
the version before parsing bodies and upgrade headers.

`dc108-legacy-comparison.json` matches six 1.44 neighbors on the
same bundle, covering negotiation, HTTP framing, in-use volumes,
Dockerfile builds, Swarm configs and secrets, and private registry
login. The package ledger records five baseline and two expanded
matches. The full sweep on this bundle remains open.

The DMG build verified its checksum and the staged code signatures.
The host denied the first mount. The alternate command attached
the device without mounting its filesystem. That attempt was canceled
and the device was ejected. `dc108-dmg-validation.json` retains the
artifact's checksum and leaves the mounted-content gate pending.

## Anonymous volume creation and persistence

DC-109 matched Docker Engine 29.10.1 on the optimized anonymous-volume
bundle. API 1.57 accepted an omitted name, API 1.44 accepted an empty
name, and a container created its own anonymous mount. Each new volume
received a distinct name and Docker's anonymous label. A named control
kept its custom label and stayed outside the anonymous filter. After
each engine restarted, the labels remained visible and the previously
written bytes were readable from a new container. [Pinned Moby volume service](https://raw.githubusercontent.com/moby/moby/docker-v29.10.1/daemon/volume/service/service.go)

`dc109-comparison.json` records both restart transitions and fixture
cleanup. `dc109-volume-neighbors-comparison.json` matches in-use volume
protection, copy-up, and the explicit API 1.57 named-volume lifecycle
on the same bundle. The package ledger records two baseline and two
expanded matches. Pruning and classification of historical volumes
without the anonymous label remain open.

## Scoped volume pruning

DC-110 exercises explicit API 1.57 and common API 1.44 on a
disposable engine. Default pruning selects anonymous volumes.
The `all` filter includes named volumes, while label inclusion
and exclusion preserve unrelated volumes. An owned stopped
container protects its volume until it is removed. Empty and
duplicate `all` values and conflicting values are checked.
The fixture verifies nine logical bytes reclaimed for a file,
its hard link, and a symlink. A repeated prune returns an empty
deletion list and zero bytes. [Pinned Moby prune implementation](https://raw.githubusercontent.com/moby/moby/docker-v29.10.1/daemon/volume/service/service.go)

The host serializes prune selection with creation and mount operations.
The guest measures file lengths without following symlinks, checks
the workload reference guard and syncs confirmed removals. Older
volumes without an anonymous label require `all` to enter prune
selection. Swarm volumes and custom volume drivers remain open.

The first reference attempt timed out during container start.
An isolated replay passed. The default host Rust compiler lacked
the Linux target, so the guest build used the existing Rustup
toolchain with its ARM64 Linux sysroot.

## Qualification under the 15-second deadline

`dc110-final-comparison.json` is a historical DC-110 match from the
150-second fixture budget. The final neighboring candidate cleaned up
its isolated runtime and detected a production fingerprint change.
Its rows remain unqualified.

`dc110-15s-candidate-deferral.json` and
`dc110-15s-reference-deferral.json` account for DC-043, DC-044 and
DC-108 through DC-110. Both cold launchers stopped before provisioning
because VM setup, the test and verified teardown do not share a single
enforced deadline. The five cases remain incomplete under current
policy. The original deferral preceded the volume-prune commit.

`dc110-15s-ledger.json` reconciles both deferrals with the historical
DC-110 comparison without assigning current runtime credit. It records
two incomplete baseline cases and three incomplete expanded cases
within the unchanged denominators of 88 and 22.

`dc055-host-echo-production-stopped.json` revisits the host-only echo
with production stopped. It completed in 3.02 seconds and closed all
fixture sockets. Loopback accepted and echoed the payload. The LAN
caller connected, and the listener timed out in accept. The first
failing step is reproduced without a Conjet VM. The kernel routes the
host's own LAN address through lo0. The application firewall is enabled
and its block-all setting is disabled. These observations leave the
root cause and the original DC-055 contract open.

A source-bound host control then tested all four combinations of
loopback and LAN addresses. Both mixed-address paths and loopback
echoed. Only LAN-to-LAN timed out in accept after connecting.
`dc055-source-bound-host-control.json` records the 1.26-second check
and socket cleanup. Keep the original two-address engine assertion.

`dc055-owned-kernel-route-control-12.json` repeated the host-only
check in 1.279 seconds. The default interface was `en0` and the host's
route to its own LAN address used `lo0`. The three loopback or
mixed-address cases echoed the payload. The LAN-to-LAN caller
connected with LAN-specific and wildcard listeners and neither
listener accepted. An owned-port TCP table snapshot did not show
the connected pair. All fixture sockets closed. An authorized
independent LAN peer is still required for ingress testing.

The focused Rust prune regression covers anonymous defaults, positive
and negative label filters, repeated boolean values and conflicting
values. Four volume tests passed in the deadline wrapper. The current
package qualification still needs both launchers.

The attached non-TTY exec path used either a two-second buffered
operation or a 30-second stream. The worktree routes non-TTY attached
exec through the existing stream transport, sends guest stdin EOF for
output-only clients and separates stdin EOF from client disconnect.
The guest admits a continuous stream within its existing slot limit.
Three host exec tests passed and the ARM64 guest cross-check compiled.
The declared long non-TTY contract still needs a matching runtime
receipt with its full observation duration.

The worktree now handles a Bearer challenge on an approved HTTPS
registry using a same-origin token exchange. It requests only the
repository pull scope where applicable and never follows token
redirects. Thirteen Rust registry tests passed, including origin,
scheme, port and traversal rejection. A paired HTTPS runtime fixture,
external token authorities and identity-token refresh remain open.
[Docker Registry authentication](https://docs.docker.com/reference/api/registry/auth/)

The volume list worktree supports `driver`, `dangling`, and exact and
regular-expression `name` filters on API 1.44 and its explicit 1.57
route. It uses the same container-reference rule as volume removal,
including stopped containers. Five discovery unit tests passed under
the 15-second deadline. DC-108 now asserts those filters on both API
versions, including malformed name patterns and conflicting booleans.
The expanded fixture still needs fresh paired runtime evidence.
[Pinned Moby volume filter conversion](https://raw.githubusercontent.com/moby/moby/docker-v29.10.1/daemon/volume/service/convert.go)

The matrix has 88 baseline and 22 expanded cases. DC-033 and DC-056
retain the historical 150-second observations. The 15-second policy
leaves those full contracts incomplete.

## Remaining qualification

| Work item | Evidence or dependency |
| --- | --- |
| DC-055 interfaces and published TCP | The host-only LAN control also fails. Keep the baseline row and its three API mappings failed until a rerun verifies both address paths. |
| Unmapped CLI, API 1.44, and Compose schema rows | Match additional fixtures to exact inventory rows. The current receipts retain 1,950 CLI, 1,564 API 1.44, and 355 Compose schema rows without mappings. |
| Engine API 1.57 | Extend beyond the explicit named local volume routes. The focused ledger records 28 passed, 143 mapped and untested, 1,828 unmapped, and four Windows-only exclusions. |
| BuildKit session and OCI distribution | Add exact operation fixtures for the 28 unmapped declarations. |
| Positive managed-plugin lifecycle | The Engine reports managed plugins unsupported. The current suite covers the empty list and missing plugin behavior. A disposable plugin and volume fixture is required for positive lifecycle evidence. |
| Optional CLI plugins | The 208 blocked CLI rows require the exact plugin executable and any associated service credentials or entitlements. |
| ARTEX | Blocked under the unchanged workload requirement. |
| Additional hot paths | Complete image, build/cache, and service timing rows and the performance evidence gates. |

## Matched native lifecycle timing

`package-af48682-sweep/matched-lifecycle-full/summary.json` records five
independent pairs with alternating engine order and the same pinned
Docker CLI and ARM64 Alpine image. Each engine ran 2,000 API and 2,000
CLI measurements per pair, plus ten warmups per lane. There were zero
operation and warmup failures. All ten sessions took 52–57 seconds
including setup and teardown, checked cleanup, and verified unchanged
production fingerprints.

| Lane | Percentile | Conjet/Kiri ratio | Paired 95% interval |
| --- | --- | ---: | ---: |
| API | p50 | 0.889 | 0.866–0.909 |
| API | p99 | 0.822 | 0.734–0.922 |
| CLI | p50 | 1.062 | 1.057–1.066 |
| CLI | p99 | 1.099 | 1.074–1.125 |

The receipt retains per-session p50, p95, p99, operation counts, elapsed
windows, and the 10,000-resample paired bootstrap. Native verifies guest
teardown after each operation. The Kiri lane verifies socket and runtime
cleanup at session end. A comparative performance verdict requires
equivalent guest teardown, energy, and second-host evidence.

The pilot receipts retain three setup failures. The first used a
disk-v2 package for the benchmark's JSON package argument. The second
encountered the boot audit's stale device list. The third passed Conjet
and showed that Kiri's readiness check ignored the supplied bundle path.
The isolated Kiri replay passed after the launcher used that path.

## Native Docker CPU configuration

The prior optimized app rejected a four-vCPU configuration at VM start
(`dc106-candidate-baseline.json`). Native Docker now passes the profile's
CPU count into the VMM and reports that count in Docker info. New profiles
and older session manifests default to two vCPUs. CPU affinity validation
and the Swarm gateway use the same capacity. The supported VMM range is
one to four vCPUs.

`schema-inventory-10.json` maps the Engine API's `NCPU` field to DC-106.
The case compares Docker info with the online Linux CPUs, creates a
container on the highest CPU, and verifies a live move to CPU 0.
Lowering the CPU count across a restart with retained containers pinned
to a now-unavailable CPU remains open.

`dc106-comparison-02.json` records matching DC-106, DC-027, and DC-032
results on the optimized app from `880de9b` using four vCPUs and 4 GiB
with Core dynamic memory. Linux exposed all four CPUs and enforced both
the initial and updated affinities. The PostgreSQL fixture maintained
health and data integrity through idle reclaim and the verified burst.
Both launchers restored the starting resources and preserved production
process identities.

## Four-vCPU cold ChumMem run

`chum-mem-cold-cpu4-01.json` records the same 145-file source snapshot
as the two-vCPU attempts. All four service images were absent. The API,
worker, and web image builds succeeded in 221.20, 7.54, and 51.03 seconds,
respectively, and recorded their content digests. The worker reused the
shared Rust build stage. The subsequent dependency pull hit the deadline,
and a diagnostic interrupted the runner before it could verify cleanup.
The case failed at 300.28 seconds. A follow-up host check found only the
four existing production Conjet processes and no test directory or mount.

The runner now gives commands an explicit work cutoff, switches to the
cleanup deadline before shutdown, and visits shutdown even if diagnostics
fail. A shortened cancellation rehearsal recorded a clean drain with
the staged package. The full cold path now asks Compose for one build
graph so the common Rust stage and independent web work can overlap.

`chum-mem-cold-cpu4-batch-01.json` confirms the retry timed out while
Compose was completing the image exports. The runner did not reach image
inspection or start the stack. It canceled the command, recorded complete
guest cleanup with zero reclaim failures, and verified production
fingerprints. The entire case took 263.30 seconds including teardown.

## ChumMem source-image handoff

`chum-mem-source-rust-01.json` and `chum-mem-source-web-01.json` verify
fresh stores, the same 145-file ChumMem snapshot, all three source-built
image IDs, archive digests, and clean shutdown on the optimized app from
`880de9b`. The Rust and web cases took 239.97 and 68.50 seconds including
teardown.

`chum-mem-source-runtime-01.json` verified both archives and pulled
PostgreSQL, then failed at the migrations bind. The fixture had applied
its private staging umask to the bind root. The runtime now restores the
source directory's traversal permissions inside the private checkout.
On replay, PostgreSQL started with the original read-only mount and the
1 GiB shared memory allocation. `chum-mem-source-runtime-02.json` passed
at 101.93 seconds. The three published ports, worker results, MCP
retrieval, repository graph, interactive exec, and both ingested and
imported Codex sessions survived the checks. The browser image from
that case caught the dashboard before its data rendered.

`chum-mem-source-runtime-03.json` retained the same passing runtime
assertions, but the browser CLI did not emit the rendered HTML needed to
verify the screenshot. `chum-mem-source-runtime-vm-restart-01.json` passed
the stronger replay in 136.22 seconds, including a verified replacement
Docker peer, Compose recreation, persisted session data, and a populated
Sessions screenshot. Obscura verified two rendered session cards before
capture. All three passing cases verified runtime cleanup and unchanged
production fingerprints.

## Idle attached exec terminals

DC-105 starts two real PTYs through the pinned Docker and Compose
clients. It observes 35 seconds without input, output, or resize, then
resizes both terminals, sends input, and checks exit status 19. The
older optimized app from `4503b5b` lost its Docker CLI session with exit
status 125. The same input passed on Docker Engine 29.10.1.

Attached PTYs now use process completion and transport shutdown as their
lifetime boundaries. Guest stream slots and per-write deadlines still
apply. Longer non-TTY sessions and the other exec start transports remain
open. `schema-inventory-09.json` links the new fixture to the relevant
exec operations.

`dc105-build-regression-comparison.json` records four reference matches
on the optimized app from `62c3e45`. DC-105 took 36.41 seconds on
Conjet and 35.97 seconds on reference. DC-016, DC-089, and both Buildx
drivers in DC-063 passed on the same app. Both launchers verified
resource cleanup and unchanged production identities. The package
command coverage receipt keeps the untested rows visible.

## Container rename

The focused DC-103 extension found a second conflict-status defect.
Renaming a container to its own current name returned 409 on Conjet
and 400 on Docker. The handler now normalizes surrounding whitespace
and a single leading slash, rejects the current name as invalid, and
continues to return 409 when another container owns the destination.
The response and original identity assertions matched in 4.734
seconds on the repaired app and 13.363 seconds on Docker, including
cleanup. The test reused the exact passing reference receipt from
before the product fix. Evidence is
`cold-compare-dc-103-name-validation-fixed-13.json` and the app
SHA256 is `4c6bfe5de66c2293bd7187fc0d2568a2ec6a700dc5a0c4c83545d3c8c7c9758c`.
[Docker 29.10.1 rename implementation](https://github.com/moby/moby/blob/54cd494/daemon/rename.go)

A separate DC-103 extension reproduced HTTP 400 for a running
container on an internal bridge. The repaired app updates generated
DNS aliases in place, verifies ownership and conflicts before
writing any DNS table, and persists the new name with its implicit
alias. It compensates a failed record write by restoring the previous
guest aliases and record. The live comparison kept the same
container ID, start time, and address. The new name resolved and
the old name stopped resolving. The case took 5.683 seconds on
Conjet and 13.238 seconds on Docker, including verified cleanup.
Four focused bridge configuration tests passed, including the
implicit and explicit saved-name round trip. The ARM64 guest and
the optimized app built, and the app passed strict signature checks.
The optimized app SHA256 is
`4c04cb73af1fa26435fb5d375e9a0ee885842b1d3db539ca3fc75aa23c536c23`.
See `cold-native-dc-103-bridge-dns-14.json` and
`cold-compare-dc-103-bridge-dns-fixed-15.json`. The current fix
covers implicit names on ordinary bridges.

DC-112 extends live rename to user-defined bridge attachments with
explicit aliases. The host derives the generated name from the
container record, preserves the configured aliases across restarts,
and sends each bridge's expected and replacement DNS records to the
guest. The guest validates every affected bridge before publishing
the replacement. Conjet matched Docker in 4.841 and 13.718 seconds
respectively, including verified setup and cleanup. The same package
passed the existing DC-103 candidate regression in 5.041 seconds.
Four bridge configuration unit tests passed, including the persisted
name round trip. The optimized app SHA256 is
`a285a834bed761215516a5325abde0ccf518b641471551d3759b1110335a8b80`.
See `cold-compare-dc-112-explicit-alias-18.json` and
`cold-native-dc-103-alias-regression-18.json`.
[Docker endpoint rename implementation](https://github.com/moby/moby/blob/54cd494/daemon/rename.go)

The rename event probe found that Conjet omitted `oldName`, returned
an empty stream for past windows, and accepted a reversed time
range. The repaired Engine provides the previous name, replays
stored events within both timestamp bounds, and returns 400 for
a reversed window. The exact DC-103 pair took 5.202 seconds on
Conjet and 14.228 seconds on Docker, including setup and teardown.
See `cold-compare-dc-103-rename-events-fixed-17.json`. The app SHA256 is
`fe3a05bbbe0dc1195a38e9e7fb37e72ad4a016de7ac773b81803797d60410954`.
[Docker 29.10.1 event history](https://github.com/moby/moby/blob/54cd494/daemon/events/events.go)

`cold-rename-api-v144-coverage-17.json` credits 16 explicit API 1.44
route, parameter, response and event field rows to this exact pair.
The API 1.57 and Compose results remain open on this package.

DC-103 exercises both official CLI entry points with `--network none`.
The original candidate returned HTTP 400 for an occupied destination.
The same request returned HTTP 409 on the reference. The earlier API
mapping for rename named DC-012, which tests concurrent container creation.

The rename handler now updates the existing container record under the
lifecycle and name locks. Private BuildKit workers and Compose replacement
names keep their existing ownership constraints. Ordinary rename for
containers with bridge attachments remains open. That package also
omitted `.State.Pid`, as recorded in `dc103-regression-candidate.json`.

`dc103-process-comparison-02.json` matched DC-103, concurrent name
ownership (DC-012), and Compose recreation (DC-071) on the optimized
app from `0d2bc3c`. DC-103 verified the same PID 1 start ticks across
rename, inspected the unchanged container ID, reused the old name, and
renamed the stopped container through the grouped command. It took 0.75
seconds on Conjet and 0.79 seconds on reference. Both launchers verified
cleanup and unchanged production identities. The terminal and API
receipts capture the changed behavior directly.

`dc103-package-command-coverage.json` ties 14 command rows to the new
package and these three cases. The prior package's full baseline and
expanded results remain in its own ledger.

`command-inventory-06.json` and `schema-inventory-07.json` record the
updated mappings and their incomplete coverage gates.

## Container inspect PID

The rename package omitted `.State.Pid`. DC-104 independently reproduced
the missing field in `dc104-candidate-baseline.json`. The guest now reads
the Linux PID from the existing init pidfd at exec confirmation. The
daemon publishes it for that generation, clears it at exit, and requests
a startup observation when an inspect arrives before confirmation.
Containers created or stopped report zero. The test compares the live
PID from the API with both official CLI entry points and the engine PID
from container top.

On the optimized app from `4503b5b`, `dc104-regression-comparison.json`
matched DC-104, PID 1 signaling (DC-010), container top (DC-093), and
rename (DC-103). Both engines verified the PID at the first inspect after
start, held it across pause and unpause, returned zero after stop, and
reported the new process on restart. DC-104 took 0.48 seconds on Conjet and
0.96 seconds on reference. All fixtures restored their starting resources,
and both launchers verified production identities and runtime cleanup.
`dc104-package-command-coverage.json` ties nine command rows to this
package and these receipts.

`command-inventory-07.json` and `schema-inventory-08.json` record the
updated command and Engine API field mappings. Both inventories retain
unmapped rows and fail their completeness gates.

## Package sweep findings

- `final-registry-01-comparison.json` retains the candidate failures in
  DC-036, DC-096, and DC-097. The earlier case in the same shard closed
  the reserved listener. The launcher now isolates each registry handler
  lifetime while retaining the daemon's one authorized port.
- `final-build-01-candidate.json` records DC-061 rejecting a valid Buildx
  builder name and DC-063 finding the default builder cache in the volume
  inventory after its worker exited. DC-063 stopped the shard and the
  launcher verified isolated teardown. DC-064 through DC-066 were reached
  only on the reference.
- The BuildKit fix limits private names to the generated worker and cache
  formats and keeps the persistent default cache out of volume listings.
  All seven Buildx cases matched on that package in
  `final-v2-build-01-comparison.json`.
- `final-v2-registry-01-comparison.json` passed DC-036 and DC-096 after the
  harness fix. DC-097 then failed before the interruption witness, and
  DC-039 through DC-042 could no longer export the boot image. Removing a
  same-manifest registry alias had deleted the boot image's stored record.
  The next package preserves the stored manifest while the boot image or
  another alias owns it.
- `final-v3-registry-01-comparison.json` matched all 12 cases on that package.
  The interruption witness, retry, and later boot-image archive checks passed.
  `final-v3-build-01-comparison.json` matched all seven Buildx cases on the
  same package.
- `final-v3-core-01-comparison.json` matched all three Core memory cases on
  that package using a 4 GiB configured ceiling. The 150-second observation
  completed with verified cleanup.
- `image-ownership-dmg-mount.log` records strict verification of the newest
  read-only mounted app, compares executable digests with the tested bundle,
  and confirms the image was detached.
- `final-v3-quorum-02-comparison.json` and
  `final-v3-published-ports-02-comparison.json` matched on focused replay.
  The published-port replay ran after the user allowed the network prompt.
- `image-ownership-default-build-cache.json` verifies that the optimized
  package reused its default BuildKit cache after worker expiry and VM
  restart, and that a forced uncached build generated fresh output.
- `image-ownership-ledger-02.json` records all 88 baseline and 14 expanded
  case outcomes, including failed attempts. DC-102 extended the matrix after
  the main sweep. Its paired context-transfer receipt verified export and
  import metadata, the private endpoint, malformed archive rejection, and
  cleanup. `image-ownership-command-coverage.json` and
  `image-ownership-context-coverage.json` record the command evidence and
  inventory hashes used for each phase.
- `chum-mem-cold-web-01.json` records the standalone cold web build at
  130.80 seconds including cleanup, and records its built image digest.
- `chum-mem-cold-api-02.json` and `chum-mem-cold-worker-02.json` record
  independent timeouts during release Rust compilation. Their total times
  were 271.12 and 271.20 seconds including cleanup. Both verified the
  four service images were absent, cleaned up the runtime, and preserved
  production state.
- `final-swarm-01-comparison.json` records four matching Swarm cases.
  In DC-084, the candidate passed and the reference timed out on a
  recovery membership read while one manager was still reported down.
  Setup and cleanup remained bounded. Quorum recovery remains open.
- `bridge-convert-ledger-03.json` lists every baseline and expanded case
  on that package and retains the earlier DC-032 result at 2 GiB.
- `final-jetstream-clippy.log` records 13 errors in unchanged PSCI and HVF
  FFI files. Rust formatting passed using the edition configured for each
  crate.

The optimized `af48682` bundle repeated all three separate cases with
the same source snapshot. `package-af48682-sweep/chum-mem-rust.json`
records the cold API and worker builds in 240.40 seconds.
`chum-mem-web.json` records the independent cold web build in 75.35
seconds. `chum-mem-runtime.json` verifies loading the three source-built
images by digest into a fresh store, pulling PostgreSQL, checking all
three service ports, completing the worker job, importing a Codex JSONL
session, and exercising interactive exec. It verified persistence across
a native VM restart and Compose recreation in 136.58 seconds. The
dashboard screenshot shows two rendered sessions. Each case verified
complete guest and fixture cleanup and unchanged production fingerprints.
