# Expanded Docker compatibility task board

> Current execution limit is 15 seconds per case per engine, including setup and cleanup. This supersedes earlier duration instructions below. Preserve historical receipts and longer-duration contracts, and mark cases incomplete when the new limit prevents qualification.


Plan: [Docker compatibility matrix](docker-compatibility-matrix-plan.md).

The matrix tracks 88 baseline and 54 expanded cases. Historical
results remain tied to their original packages and harnesses.
The older package receipts match 110 cases. Forty-three distinct cases
have a paired 15-second result across package revisions.
`cold-paired-ledger-03.json` is the latest consolidated snapshot.
DC-111 through DC-113 matched both engines on the optimized app from
`4fbf1db`. DC-114 matched on the separate-issuer app, DC-115
matched on the identity-refresh app, DC-116 matched on the
health-check app, DC-117 matched on the health-event app, and DC-118
matched on the health-timeout app. DC-119 matched on the image-list app
and DC-120 matched on the image-time app. DC-121 matched on the image
record-time app, DC-122 matched on the API 1.57 image-list app, and
DC-123 matched on the registry-record app. DC-124 matched on the
registry-alias app. DC-125 and DC-126 matched on the pull-provenance app.
DC-127 matched on the registry-index app.
DC-128 matched on the index-archive app.
DC-129 matched on the OCI archive load app.
DC-130 matched on the image platform app.
DC-131 matched on the image-ID app.
DC-132 matched on the image-ID lifecycle app.
DC-133 matched on the legacy index-list app.
DC-134 matched on the image index identity app.
DC-135 passed on Conjet. The paired result failed because Docker Engine
could load the nested index but could not save it.
DC-136 matched after one restart on the container metadata app.
DC-137 matched forced tag and unowned index removal.
DC-138 matched force deletion and restart recovery for a stopped container.
DC-139 matched the conflict and preservation checks for a running container.
DC-140 matched forced deletion by authenticated repository digest.
DC-141 matched deletion of untagged image ancestors and `noprune`.
DC-142 matched platform deletion and recovery of the variant by archive reload.
`compatibility-receipt-reconciliation-35.json` records the source
packages and case budgets.

## Current execution queue

| Work | State | Completion evidence |
| --- | --- | --- |
| Cold launcher deadline | Eight cases matched in the latest consolidated ledger. Focused DC-016 and DC-109 comparisons matched afterward. | Extend bounded setup and cleanup to the remaining case families. |
| DC-110 prune and DC-043, DC-044, DC-108, DC-109 regressions | DC-043, DC-108 and DC-110 matched the latest ledger. DC-044 matched the earlier ledger and timed out on replay. DC-109 matched with verified runtime restarts. | Reconcile DC-044 on the next consolidated run. |
| DC-104 PID and DC-106 CPU API | Matched both engines | The same package passed PID lifecycle, both inspect aliases, guest CPU count, highest-CPU selection and live affinity change. |
| DC-055 published TCP | Failed | Verify the LAN accept and echo in the host control before a new engine pair. Preserve both address-path assertions. |
| Docker and Compose long non-TTY exec | DC-016 exposed and then verified a fix for canceled non-TTY execs after client close. Both engines matched framing, concurrent EOF, output draining and exit status. | Retain historical client and long-duration evidence. The changed stream path has bounded packaged coverage. |
| Private-registry HTTPS Basic | DC-113 matched both engines | Both engines verified valid and invalid login, helper storage, trusted HTTPS digest pull, logout, pull denial and cleanup. |
| Private-registry same-origin HTTPS Bearer | DC-111 matched both engines | Both engines passed the login and helper flow with two verified restarts and scoped trust removal. Conjet rejected the offered token redirect before contacting its target. |
| HTTPS external token authority | DC-114 matched both engines | The configured token service received credentials, the registry received its Bearer token, and helper-backed digest pull worked until logout. |
| Identity-token refresh | DC-115 matched both engines | The Engine returned the offline token, the helper stored it, and a scoped refresh enabled digest pull. Invalid tokens and pulls after logout were rejected. |
| Docker Hub account and device login | Open | Map the separate account and device flows before live authentication. |
| Volume list filter parameters | DC-108 passed on API 1.44 and 1.57 | Qualify further contracts through their mapped cases. |
| Image summary labels and dangling selection | DC-119 matched both engines on API 1.44 | After retagging the replacement, both engines returned summary labels, selected the dangling or tagged image, and honored label negation. |
| Image summary creation time and bounds | DC-120 matched both engines on API 1.44 | Both engines reported OCI creation seconds and intersected strict subsecond `before` and `since` bounds. |
| Image record time cutoff | DC-121 matched both engines on API 1.44 | Both engines honored absolute and relative `until` cutoffs for retained tags, newly created aliases and a local dangling record after retagging. |
| Image listing on API 1.57 | DC-122 matched both engines | Both engines returned newest-first local summaries, actual container counts, opt-in manifests, filtered shared size and the identity dependency error. |
| HTTPS digest records and pull identity | DC-123 matched both engines | Both engines retained the named digest clock on repull, reported the verified repository on request, and removed the digest when it was the last reference. |
| HTTPS digest restart and shared-content removal | DC-124 matched both engines | Both engines retained the digest clock, pull origin and local tag after restart. Removing the digest returned 404 on later lookup while the other tag remained exportable. |
| Pull provenance after alias deletion | DC-125 matched both engines | The registry name stayed absent after restart and the local tag kept its verified repository. |
| HTTPS tagged-pull discovery and provenance | DC-126 matched both engines | The tag appeared in explicit API 1.57 listings with opt-in pull identity. Repeating the pull preserved the original cutoff. |
| OCI index summaries and shared package size | DC-127 matched both engines | Both engines retained the index and child as separate summaries, distinguished platform availability, and reported shared size for the selected content. |
| Indexed image history and save | DC-128 matched both engines on API 1.44 | History uses the available platform and retains the index ID. Both save routes preserve the verified index and include a Docker compatibility manifest. |
| Indexed OCI archive load | DC-129 matched both engines on API 1.44 | Compressed OCI-only input preserved the index and its staged platform through save and reload, with both aliases restored. |
| Explicit image platform selection | DC-130 matched both engines on API 1.57 | ARM64 history, single-platform leaf save, repeated-platform index save, selected load and rejection paths matched. |
| Untagged indexes and image IDs | DC-131 matched both engines | Full and short IDs work for inspect, history, tag and save. API 1.57 lists the untagged index. A digest-based export carries no tag annotations. |
| Container creation and default removal by image ID | DC-132 matched both engines | Creating by a short ID pins the index. Removing a sibling index preserves the shared manifest. An in-use target remains protected. |
| Legacy OCI index listing | DC-133 matched both engines on API 1.44 | Two targets sharing one staged child remain separate and retain their tags, dangling state and shared size through filters. |
| Container counts and time-filter ambiguity | DC-134 matched both engines | Container counts track the selected manifest. API 1.44 rejects ambiguous time-filter IDs and resolves full IDs. |
| Nested OCI image archive | DC-135 passed on Conjet. Docker Engine returned HTTP 500 on save. | Keep the failed comparison and the native round-trip receipt. Nested registry pull has separate acceptance. |
| Invalid image-load platform response | DC-130 passed on the repaired Conjet app | The malformed platform upload received HTTP 400. Focused checks confirmed bounded body handling and early rejection for large and `100-continue` requests. |
| Container recovery by short index ID | DC-136 matched both engines | The container kept its image ID, original request and creation time after a restart with a colliding index. Deletion of the pinned index returned 409. |
| Forced tag and unowned index removal | DC-137 matched both engines | A named alias preserves other owners. Forced ID removal deletes all aliases of the unused index and retains shared content for its sibling. |
| Forced index removal while a container is stopped | DC-138 matched both engines | The image disappeared from lookup and list. The existing container kept its identity and ran after the engine restarted. |
| Forced index removal while a container is running | DC-139 matched both engines | HTTP 409 identifies the running container conflict. The tag and index stay visible, and the same container still accepts exec. |
| Forced removal by qualified registry digest | DC-140 matched both engines | Same-repository tags at the selected target are removed. Other repositories and different targets stay available. |
| Commit ancestry and deletion | DC-141 matched both engines | Default deletion prunes the untagged parent. `noprune` preserves it, and the tagged base stays available. |
| Platform-qualified image deletion | DC-142 matched both engines | Both index names persist across restart, the removed manifest is unavailable, and archive reload restores it. |
| Explicit Engine API versions | Open | Map each operation and field to an actual versioned observation on both engines. |
| Health-check startup and history | DC-116 matched both engines on API 1.44. DC-068 passed on the same Conjet app. | Startup failures preserved a zero streak, regular failures counted and a successful probe restored health. Compose waited for the right states and blocked failed dependencies. |
| Health status events | DC-117 matched both engines on API 1.44 | Every status change replayed in order with the right actor. Additional probes in the same state produced no duplicate events. |
| Health-check timeout and cleanup | DC-118 matched both engines on API 1.44 | Both engines kept the probe output and configured duration, reaped the timed-out PID, and recovered health in the same container. |
| Container rename API | DC-103 matched for name validation, live implicit bridge DNS, rename event identity, and bounded event history. DC-112 matched for live rename with explicit bridge aliases. | Cover overlay endpoint rename and retain aliases in older records that lack provenance. |
| Remaining CLI, Engine, Compose, Buildx and protocol rows | Open | Triage each frozen row by confirmed defect, missing fixture, missing mapping or prerequisite. Retain an operation identifier and evidence for each disposition. |
| Final optimized package, ChumMem, ARTEX and Core memory | Open | Reconcile the full baseline and expanded denominator on one exact bundle. Retain the long-duration, external and project blockers with their receipts. |

## Resumed implementation review

### Volume filtering and prune

- **Title** Local volume selection and reclamation
- **Description** Match named and anonymous volume filtering and protect referenced data.
- **Is blocked by task** Cold launcher deadline for paired qualification.
- **Acceptance Criteria** DC-043, DC-044 and DC-108 through DC-110 match the reference without losing referenced or unrelated volumes.
- **Problem and Evidence** Volume prune and the driver, dangling and name list filters were missing. A present empty exclusion set must exclude all selected volumes.
- **Approach** Use the container ledger and serialize measured guest removal with mount ownership.
- **Evidence** Nine focused discovery and volume tests passed. DC-043, DC-044, DC-108, DC-109 and DC-110 matched the pinned Docker reference. DC-109 verified data and labels after replacement of Core and dockerd.
- **Source** `6e8ff92`, `test_volume_prune.py` and `test_volume_api_v157.py`.
- **Review** Checked the pinned Moby filter and prune semantics and the optimized ARM64 guest build.
- **Next Action** Carry the verified restart comparison into the next consolidated ledger.

### Registry authentication

- **Title** Scoped HTTPS registry login and pull
- **Description** Exchange credentials at the registry or its configured HTTPS issuer and request only repository pull scope.
- **Is blocked by task** Docker Hub account and device login require their own qualification.
- **Acceptance Criteria** Both engines pass trusted TLS login, helper-backed pull, logout and credential failure handling.
- **Problem and Evidence** An approved private HTTPS registry that challenged for Bearer authentication failed before its token exchange.
- **Approach** Validate the challenge against the per-registry issuer, keep blob mirror requests separate and prohibit token redirects.
- **Evidence** DC-111 matched in 7.859 seconds on Conjet and 13.432 on Docker. DC-113 matched in 6.416 and 13.561 seconds. DC-114 matched in 6.663 and 13.915 seconds. DC-115 matched in 6.161 and 14.273 seconds. Each run included runtime and fixture cleanup.
- **Source** `d4784d3`, `b817dd5`, DC-036 through DC-038, DC-107, DC-111 and DC-113 through DC-115.
- **Review** Verified exact authority, pull-only normalization, error handling and secret delivery through a pipe.
- **Next Action** Map Docker Hub account and device-login contracts separately from the scoped registry flow.

### Attached exec

- **Title** Long-running attached non-TTY Docker exec
- **Description** Stream stdout and stderr independently while preserving terminal exit status.
- **Is blocked by task** Cold launcher deadline and the full-duration observation requirement.
- **Acceptance Criteria** Pinned clients preserve split output, stdin EOF, inspect status, disconnect behavior and slot cleanup.
- **Problem and Evidence** Buffered and streaming paths capped otherwise ordinary attached commands at two and 30 seconds.
- **Approach** Reuse the continuous stream, observe disconnect independently of backpressured stdin and wake blocked guest input during cleanup.
- **Evidence** The original app returned exit 125 after attachment closed. The repaired app matched Docker in the expanded DC-016, including two concurrent stdin EOF checks and exit 23 after a disconnected command wrote output and a file. Both runtimes cleaned up.
- **Source** `9eec3d3`, DC-004, DC-016, DC-089 and DC-105.
- **Review** Checked stdout and stderr framing, half-close, error propagation and cancellation.
- **Next Action** Preserve the separate long-duration contract and the historical official-client receipts.

### Health-check startup and history

- **Title** Health-check timing and inspect history
- **Description** Use the startup interval and grace period, then report probe outcomes and regular retries.
- **Is blocked by task** Explicit API 1.57 qualification remains open.
- **Acceptance Criteria** Both engines apply startup grace and then regular retry accounting, recover after a success, and retain five timestamped inspect results.
- **Problem and Evidence** The prior app rejected `StartInterval` with HTTP 400. Its health monitor also emitted an empty probe history.
- **Approach** Schedule checks from guest readiness and update the failure streak according to the probe start time. Retain bounded output and exit status in the health state.
- **Evidence** DC-116 matched in 5.880 seconds on Conjet and 13.350 on Docker. Three focused unit tests passed. The full DC-068 Compose fixture passed on the same Conjet app in 9.883 seconds. DC-117 matched in 5.154 and 13.774 seconds and the same Conjet app passed the DC-116 regression.
- **Source** `test_health_check.py`, `test_health_events.py`, DC-116 and DC-117.
- **Review** Checked the pinned Moby startup timer, retry threshold and health log shape.
- **Next Action** Qualify the health-check exec startup allowance and additional API versions. Retain the historical DC-068 reference comparison until the full reference fixture fits the current deadline.

### Health-check timeout and cleanup

- **Title** Health-probe timeout diagnostics
- **Description** Retain output captured before the timeout and report the configured duration.
- **Is blocked by task** A distinct startup allowance and explicit API 1.57 coverage remain open.
- **Acceptance Criteria** Both engines report exit code -1 with retained output, reap the timed-out probe, and recover the same container after a successful probe.
- **Problem and Evidence** The guest returned a generic exec deadline error that replaced captured probe output.
- **Approach** Negotiate an optional timeout-output reply and reuse the existing buffered exec result after cleanup.
- **Evidence** DC-118 matched in 5.436 seconds on Conjet and 14.173 on Docker. DC-117 passed in 5.335 seconds with the new host and earlier guest.
- **Source** DC-118 and `cold-compare-dc-118-health-timeout-25.json`.
- **Review** Checked timeout output, guest capability fallback, and preservation of the ordinary exec reply.
- **Next Action** Qualify time spent starting a probe separately from time spent executing it.

### Image summary labels and dangling selection

- **Title** Image metadata and filters after tag replacement
- **Description** Return top-level labels on image summaries and filter by tag ownership and negated labels.
- **Is blocked by task** Image time filters and API 1.57 qualification remain open.
- **Acceptance Criteria** An unfiltered or exact-reference listing includes image labels. Moving a tag leaves the retained local image discoverable as dangling, and label negation selects the matching replacement.
- **Problem and Evidence** The previous app omitted labels from two list paths and rejected dangling and negated-label filters.
- **Approach** Share summary label projection and distinguish local archive references from named repository digests.
- **Evidence** DC-119 matched in 4.787 seconds on Conjet and 13.075 on Docker. Both focused discovery tests passed.
- **Source** DC-119 and `cold-compare-dc-119-image-list-26.json`.
- **Review** Checked tag selection and filter semantics against pinned Moby and preserved volume filter assertions.
- **Next Action** Retain the verified DC-119 regression from the image-time app.

### Image creation time and bounds

- **Title** Image summary creation time and strict bounds
- **Description** Report OCI creation seconds and apply `before` and `since` image anchors.
- **Is blocked by task** No blocker for the recorded API 1.44 case.
- **Acceptance Criteria** Both engines return creation seconds, intersect strict subsecond bounds, resolve a tag and an image ID, and handle missing or undated anchors.
- **Problem and Evidence** The previous app omitted summary `Created` and rejected both filters.
- **Approach** Read OCI configuration metadata and intersect the earliest upper and latest lower timestamp bounds.
- **Evidence** DC-120 matched in 4.936 seconds on Conjet and 13.017 on Docker. DC-119 passed on the same Conjet app in 3.968 seconds. All three runs verified cleanup.
- **Source** DC-120 and `cold-compare-dc-120-image-time-27.json`.
- **Review** Checked time-zone offsets, subsecond comparisons, tag and ID anchors, and exact-reference summaries.
- **Next Action** Retain the verified DC-120 regression from the image record-time app.

### Image record time cutoff

- **Title** Image list `until` on local records
- **Description** Apply the cutoff to tag and dangling creation times.
- **Is blocked by task** No blocker for the recorded local image case.
- **Acceptance Criteria** Both engines honor absolute and relative cutoffs and filter aliases independently. A local image left dangling after retagging uses its new record time.
- **Problem and Evidence** The previous app rejected `until`. Docker's source and the live fixture distinguish record creation from the OCI timestamp.
- **Approach** Persist tag and dangling timestamps in the existing atomic tag snapshot. Import the legacy snapshot clock as an upper bound for old tags.
- **Evidence** DC-121 matched in 4.387 seconds on Conjet and 13.426 on Docker. DC-120 and DC-119 passed with verified cleanup on the same Conjet app.
- **Source** DC-121 and `cold-compare-dc-121-image-until-28.json`.
- **Review** Verified unchanged-tag time, alias replacement, the clock on a newly dangling record and legacy snapshot migration.
- **Next Action** Retain the verified HTTPS digest case alongside DC-121.

### Explicit API 1.57 image summaries

- **Title** Versioned local image summaries and manifests
- **Description** Admit `GET /v1.57/images/json` and project its summary and optional per-manifest data.
- **Is blocked by task** Build and signature provenance and multi-platform index projections need independent fixtures.
- **Acceptance Criteria** Both engines return ordered local summaries, correct counts and manifest container IDs, shared bytes over the filtered set, and a dependency error for identity without manifests.
- **Problem and Evidence** The previous package rejected the explicit API route with HTTP 400.
- **Approach** Reuse the image inventory and filter results. Project the versioned schema with real container IDs and shared OCI content sizes.
- **Evidence** DC-122 matched in 4.615 seconds on Conjet and 12.442 on Docker. DC-119 through DC-121 passed on the same Conjet app.
- **Source** DC-122 and `cold-compare-dc-122-v157-versioned-29.json`.
- **Review** Verified scoped version routing, manifest option dependency, retained legacy list behavior and actual image container ownership.
- **Next Action** Qualify the remaining identity origins and multi-platform index projections.

### HTTPS digest record clock and pull origin

- **Title** Durable registry digests and verified pull identity
- **Description** List the real repository digest and persist the time of first registration.
- **Is blocked by task** No blocker for the recorded HTTPS digest case.
- **Acceptance Criteria** A verified HTTPS digest appears in both API versions, keeps its original cutoff on repull, exposes its origin on request, and disappears after removal of the last reference.
- **Problem and Evidence** The previous app listed private digest pulls at the local archive address and omitted pull identity.
- **Approach** Verify scoped manifest bindings and save alias clocks and provenance in the tag snapshot.
- **Evidence** DC-123 matched in 5.621 seconds on Conjet and 12.070 on Docker. The focused snapshot reopen test passed.
- **Source** `cold-compare-dc-123-origin-final-30.json` and `registry-record-bounds-unit-30.json`.
- **Review** Checked registry scope, removal ownership, metadata validation, and opt-in identity projection.
- **Next Action** Retain the post-pull restart and shared-content evidence from DC-124.

### HTTPS digest restart and shared-content removal

- **Title** Remove a registry name while another tag retains the image
- **Description** Use persistent name ownership for registry digest lookups and retain local tag access to shared content.
- **Is blocked by task** No blocker for the recorded shared-content removal case.
- **Acceptance Criteria** The digest cutoff and pull origin survive restart. Removing the registry digest hides that name and leaves the other tag available for inspect and export.
- **Problem and Evidence** The prior app returned HTTP 200 when inspecting the deleted registry digest after a post-pull restart.
- **Approach** Record which manifests have managed names and preserve remaining tag targets in the same snapshot update that removes the digest alias.
- **Evidence** DC-124 matched in 6.682 seconds on Conjet and 13.943 on Docker, including two verified restarts. DC-123 and DC-121 passed on the same Conjet app.
- **Source** `cold-compare-dc-124-registry-alias-31.json` and `registry-alias-unit-31.json`.
- **Review** Checked the retained content path, registry-specific lookups, saved tag timestamps and legacy snapshots.
- **Next Action** Retain the post-deletion restart evidence from DC-125.

### Retained and tagged pull provenance

- **Title** Persist verified source repositories for staged image content
- **Description** Preserve pull identity through name removal, restart and repeat pulls.
- **Is blocked by task** Build and signature identity and nested index projections need separate fixtures.
- **Acceptance Criteria** A retained local tag still exposes its origin after the digest name is deleted and the engine restarts. A verified HTTPS tag is discoverable and keeps its cutoff on repull.
- **Problem and Evidence** The previous app erased origin metadata with the digest alias and omitted HTTPS tags from summary listings.
- **Approach** Keep pull metadata by manifest, use staged manifests to group tags, and validate tag names before publishing a new clock.
- **Evidence** DC-125 matched in 7.070 and 13.794 seconds. DC-126 matched in 5.461 and 13.232 seconds. DC-123 and DC-124 passed on the same Conjet app.
- **Source** `cold-compare-dc-125-provenance-32.json` and `cold-compare-dc-126-provenance-32.json`.
- **Review** Checked snapshot migration, content removal, alias-independent retention and the unchanged tag clock.
- **Next Action** Qualify remaining image identity fields and nested index projections.

### OCI index summaries and shared package size

- **Title** Preserve index and child targets over shared staged content
- **Description** Show the OCI index descriptor and both platform descriptors in the API 1.57 list.
- **Is blocked by task** Nested indexes, attestations and platform-specific actions need separate validation.
- **Acceptance Criteria** An ARM64-pulled index lists its available ARM64 child and unavailable AMD64 child. A direct child pull produces a distinct row with shared size.
- **Problem and Evidence** An index appeared under the staged config ID. The initial projection fix still omitted the shared unpacked package from `SharedSize`.
- **Approach** Verify the saved index binding, group aliases by target digest, and count shared CAS blobs and packages over the selected summaries.
- **Evidence** DC-127 matched in 5.725 seconds on Conjet and 13.145 on Docker. The proof-validation tests and DC-122 regression passed.
- **Source** `cold-compare-dc-127-registry-index-shared-33.json` and `registry-index-unit-33.json`.
- **Review** Checked original descriptors, unavailable child size, alias independence, shared size and the persisted index proof.
- **Next Action** Qualify nested indexes, attestations and platform-specific image actions.

### Indexed OCI archive load

- **Title** Preserve a named OCI index through load and save.
- **Description** Load a gzip-compressed OCI archive and use its original target for restored tags.
- **Dependencies** Nested indexes and untagged index discovery have separate acceptance.
- **Acceptance criteria** Restore both aliases, verify available content and preserve the partial index across the save and reload.
- **Failure** The prior app returned HTTP 400 for the missing Docker compatibility manifest.
- **Implementation** Verify descriptor sizes and digests before publishing staged content and index proofs. Retain proofs when their selected manifest is still tagged.
- **Evidence** DC-129 matched in 4.250 seconds on Conjet and 12.866 on Docker. The DC-122 legacy load regression and four Rust checks passed.
- **Receipts** `cold-compare-dc-129-index-load-35.json` and `index-load-unit-35.json`.
- **Review** Checked bounded metadata, alias conflicts, blob hashing, partial publication rollback and ownership of shared content.
- **Next action** Qualify image-ID lookup and nested indexes.

### Explicit platforms for history, save and load

- **Title** Use OCI platform selectors on API 1.57 image operations.
- **Description** Read, save and load available Linux ARM64 content under explicit platform selection.
- **Dependencies** Nested indexes and multiple locally staged architectures have separate acceptance.
- **Acceptance criteria** History identifies the original index, one-platform save targets the selected manifest, and repeated-platform save preserves the partial index. Load rejects unavailable selections before publishing tags.
- **Failure** The earlier package rejected the versioned routes before reading the platform option.
- **Implementation** Decode platform objects on the versioned routes and check them against the staged image or archive before using it.
- **Evidence** DC-130 matched in 4.339 seconds on Conjet and 12.900 on Docker. DC-129 and three Rust HTTP checks passed.
- **Receipts** `cold-compare-dc-130-platform-36.json` and `image-platform-unit-36-final.json`.
- **Review** Checked repeated query handling, routing boundaries, missing-platform errors, archive identity and API 1.44 behavior.
- **Next action** Qualify image-ID container creation and removal.

### Image IDs and untagged indexes

- **Title** Resolve published image targets by full and short image ID.
- **Description** Address untagged OCI indexes for inspect, history, tag and save.
- **Dependencies** Forced image deletion and short-ID collisions have separate acceptance.
- **Acceptance criteria** Resolve the index ID, list it on API 1.57 and preserve its identity in archives. Saving by ID omits tag names, and a missing ID returns 404.
- **Failure** Import succeeded, but inspect by the raw digest returned HTTP 404.
- **Implementation** Persist untagged targets alongside tags and resolve only staged, independently addressable targets.
- **Evidence** DC-131 matched in 4.317 seconds on Conjet and 12.830 on Docker. DC-128 and three focused Rust checks passed.
- **Receipts** `cold-compare-dc-131-image-id-37.json` and `image-id-unit-37.json`.
- **Review** Checked precedence for tags, digest proof verification, target and leaf identity, and archive naming.
- **Next action** Qualify forced image deletion and restoration after create by short ID.

### Container creation and shared image removal by ID

- **Title** Create by image ID and delete an unused index over shared content.
- **Description** Keep the Docker index identity on the container and protect the materialized guest image when targets share it.
- **Dependencies** Forced removal and restarting a container created by short ID need separate runtime coverage.
- **Acceptance criteria** Create by short ID, inspect the index ID, remove the unused sibling index, and reject deletion of the target in use until its container is removed.
- **Failure** Container create returned HTTP 400 because the short ID entered the registry reference path.
- **Implementation** Resolve a verified immutable image before staging. Use the target for image ownership and retain the selected manifest until no target needs it.
- **Evidence** DC-132 matched in 4.483 seconds on Conjet and 12.903 on Docker. DC-109 and three Rust checks passed.
- **Receipts** `cold-compare-dc-132-image-id-lifecycle-38.json` and `image-id-lifecycle-unit-38.json`.
- **Review** Checked saved container references, exact conflict attribution, shared manifest ownership and index-proof removal.
- **Next action** Qualify short-ID collisions and forced deletion as separate assertions.

### Legacy OCI index listing

- **Title** List distinct shared OCI index targets on API 1.44.
- **Description** Expose the original index identity and legacy field shape in image summaries.
- **Dependencies** Nested index traversal has separate acceptance.
- **Acceptance criteria** Distinguish a tagged index and a dangling sibling, apply exact and wildcard filters, and report their shared size.
- **Failure** API 1.44 grouped both targets under the staged config ID.
- **Implementation** Group published targets before filtering and run version-aware summary projection.
- **Evidence** DC-133 matched in 4.324 seconds on Conjet and 13.894 on Docker. DC-119, DC-127 and two focused Rust checks passed.
- **Receipts** `cold-compare-dc-133-legacy-index-list-39.json` and `legacy-index-list-unit-39.json`.
- **Review** Checked target separation, older cached digest lookup, reference filters and the API field boundary.
- **Next action** Qualify nested index traversal.

### Manifest counts and time-filter identity

- **Title** Use exact manifest and index identities in image listing.
- **Description** Attribute containers to the selected manifest and resolve time-filter IDs through the common image resolver.
- **Dependencies** Nested index traversal and forced image deletion have separate acceptance.
- **Acceptance criteria** Count the same container on indexes sharing its selected manifest. Keep a different manifest with the same config separate. Return 404 for a colliding short ID in both time filters and accept both full IDs.
- **Failure** The old list counted distinct manifests together and returned 200 for ambiguous time-filter anchors.
- **Implementation** Retain the manifest digest alongside the container's index identity and reuse the verified local image resolver for filter anchors.
- **Evidence** DC-134 matched in 4.600 seconds on Conjet and 12.777 on Docker. DC-120, DC-122 and three Rust checks passed.
- **Receipts** `cold-compare-dc-134-index-identity-40.json` and `image-index-identity-unit-40.json`.
- **Review** Checked persistent reference reconstruction, shared-manifest behavior, config identity fallback and exact ID lookup.
- **Next action** Qualify nested index traversal and restart recovery for containers created by short ID.

### Nested OCI image archive

- **Title** Load and save OCI archives containing a nested index.
- **Description** Preserve the selected index chain across image metadata, export and recovery.
- **Dependencies** A verified Linux ARM64 leaf, existing OCI archive bounds and the pinned reference engine.
- **Acceptance criteria** Preserve root identity, list the descendant manifests, keep their availability, and save and reload the original index bytes.
- **Failure** The previous app returned HTTP 400 because the root lacked a direct ARM64 manifest.
- **Implementation** Verify the selected descriptor chain and publish it atomically. Reuse it for listing, history and export.
- **Evidence** DC-135 passed on Conjet in 4.655 seconds. Docker Engine passed the metadata assertions and failed on save in 12.674 seconds. DC-129 passed in 3.825 seconds. Four focused Rust checks and bundle signature validation passed.
- **Receipts** `cold-compare-dc-135-nested-index-41.json` and `nested-index-unit-final-41.json`.
- **Review** Checked root and child digest binding, cache accounting, old flat proofs, cleanup and exact archive bytes.
- **Next action** Qualify registry traversal separately.

### Invalid image-load platform response

- **Title** Deliver HTTP 400 for a malformed platform query during a small fixed-length upload.
- **Description** Keep the socket open long enough for the client's pending upload to finish.
- **Dependencies** The API 1.57 image-load handler and the existing HTTP read deadline.
- **Acceptance criteria** DC-130 completes and observes HTTP 400. Large and `100-continue` requests receive early rejection.
- **Failure** Conjet closed the socket before the fixture finished writing its request body.
- **Implementation** Discard at most 256 KiB of declared upload bytes within the request deadline before returning the query error.
- **Evidence** DC-130 passed in 3.915 seconds, with verified cleanup. Three focused Rust checks and strict bundle signature validation passed.
- **Receipts** `cold-native-dc-130-image-load-rejection-42.json` and `image-load-rejection-unit-final-42.json`.
- **Review** Checked request length, malformed framing, the deadline, and preservation of the invalid-query response.
- **Next action** Qualify forced image deletion by alias and index ID.

### Short index ID and container creation time across restart

- **Title** Preserve a container's pinned image and creation instant across an engine restart.
- **Description** Recover a created container by its saved full index even when the requested prefix has become ambiguous.
- **Dependencies** Existing persistent container records, indexed OCI archive load and a verified restart.
- **Acceptance criteria** Keep the original full image ID in inspect and list, retain the original short ID and creation timestamp, reject the ambiguous prefix, and protect the pinned index from deletion.
- **Failure** The previous app omitted `Created` from inspect, stopping the baseline case before restart.
- **Implementation** Persist fractional seconds for new records and use the existing UTC formatter. Preserve the previous time for records created before the change.
- **Evidence** DC-136 passed in 5.508 seconds on Conjet and 12.138 on Docker. Both verified one restart and cleanup. Two focused Rust checks and strict bundle signature validation passed.
- **Receipts** `cold-compare-dc-136-short-id-restart-43.json`, `short-id-restart-unit-43.json` and `schema-inventory-23.json`.
- **Review** Checked legacy record loading, valid fractional range, list timestamp representation, retained index identity and exact fixture reuse.
- **Next action** Verify forced removal across aliases and active container references separately.

### Forced tag and unowned index removal

- **Title** Honor forced image removal by alias and by unowned index ID.
- **Description** Delete references by immutable target while preserving the shared ARM64 manifest for other index owners.
- **Dependencies** Image-ID resolution, atomic tag metadata and staged image ownership.
- **Acceptance criteria** Untag one alias, force-delete an unused index with multiple tags, preserve the sibling, untag an index that a container still owns, and delete the index once its last alias is unowned.
- **Failure** The prior app returned HTTP 400 for the force option.
- **Implementation** Route forced deletion to the existing ID ownership and shared-content removal logic where the reference is eligible.
- **Evidence** DC-137 matched in 4.503 seconds on Conjet and 12.790 on Docker. DC-132 passed in 3.686 seconds. Both focused Rust tests and bundle signature validation passed.
- **Receipts** `cold-compare-dc-137-force-image-44.json` and `force-image-unit-44.json`.
- **Review** Checked exact index ownership, shared manifests, alias-specific and all-alias responses, and the default conflict.
- **Next action** Verify the hard conflict for forced ID removal while the container is running.

### Forced index deletion and stopped-container recovery

- **Title** Force-delete an index that a stopped container owns.
- **Description** Withdraw its public references and preserve the existing container's verified content across engine restart.
- **Dependencies** Persistent image metadata, container recovery and ownership-aware cleanup.
- **Acceptance criteria** Default deletion conflicts. Force deletion hides the image while the existing container preserves its ID and runs after restart.
- **Failure** The previous app returned HTTP 409 for both deletion modes.
- **Implementation** Record the removed index and manifest in the atomic image snapshot. Restore the pinned identity for saved containers and collect the content after the last owner releases it.
- **Evidence** DC-138 passed in 5.436 seconds on Conjet and 13.916 on Docker. DC-137 passed in 3.995 seconds. Two focused Rust checks and strict bundle signature verification passed.
- **Receipts** `cold-compare-dc-138-retained-image-45.json` and `retained-image-unit-45.json`.
- **Review** Checked visibility by ID and qualified reference, startup recovery, shared manifest ownership and collection after container removal.
- **Next action** Verify qualified digest removal and ancestor pruning.

### Forced index removal conflict for running containers

- **Title** Identify the running container that blocks forced image deletion.
- **Description** Preserve its image references and permit continued execution.
- **Dependencies** Exact index ID ownership and live container state.
- **Acceptance criteria** Return HTTP 409 with the running-container reason, preserve the tag and index, execute inside the existing container after rejection, and delete the image after container removal.
- **Failure** The baseline returned HTTP 409 without identifying the running state. The first reference fixture timed out during container removal.
- **Implementation** Check the lifecycle of each owner before modifying references. The revised probe exits after the successful exec.
- **Evidence** DC-139 matched in 4.931 seconds on Conjet and 12.164 on Docker. DC-138 passed in 5.363 seconds with one restart. Both cases verified cleanup.
- **Receipts** `cold-compare-dc-139-running-image-46.json` and `cold-native-dc-138-running-image-regression-46.json`.
- **Review** Checked the lifecycle lock order and the separation between hard conflict and stopped-image retention.
- **Next action** Verify ancestor pruning after deletion.

### Forced deletion by qualified registry digest

- **Title** Honor repository and target scope for forced digest deletion.
- **Description** Remove the qualified name and tags at that target in the same repository. Keep other owners and report the target when the image itself is removed.
- **Dependencies** Authenticated digest records, canonical tag keys and exact target ownership.
- **Acceptance criteria** Delete the requested digest and its same-target repository tags, preserve both controls, and delete the target when the final reference is removed.
- **Failure** Conjet removed the digest reference alone and left same-target tags in that repository.
- **Implementation** Match the repository and immutable target, reuse image ID removal for the final unused reference, and retain the index identity when another tag is rebased.
- **Evidence** DC-140 matched in 6.075 seconds on Conjet and 12.437 on Docker. DC-124 passed in 6.194 seconds. Both focused Rust checks and strict bundle signature verification passed.
- **Receipts** `cold-compare-dc-140-force-qualified-digest-47.json` and `force-qualified-digest-unit-47.json`.
- **Review** Checked the repository boundary, immutable target scope, alias rebasing, and publication before removal of in-memory registry records.
- **Next action** Verify platform-qualified image deletion.

### Commit ancestry and image deletion

- **Title** Prune untagged ancestors by default and preserve them on request.
- **Description** Track the exact parent of locally committed images and use it during image deletion.
- **Dependencies** Commit snapshots, immutable image storage and shared-content ownership.
- **Acceptance criteria** Inspect reports the committed target and its parent. Default deletion removes the untagged parent, and `noprune` preserves it.
- **Failure** Conjet could issue the archive request before guest startup completed. Its deletion path also had no stored commit ancestry.
- **Implementation** Wait for guest archive readiness, persist parent links with tag metadata, and follow eligible parent records after deletion.
- **Evidence** DC-141 matched in 5.457 seconds on Conjet and 12.797 on Docker. DC-140 passed in 5.502 seconds. Two metadata tests and strict bundle signature verification passed.
- **Receipts** `cold-compare-dc-141-ancestor-prune-48.json` and `ancestor-prune-unit-48.json`.
- **Review** Checked exact image target selection, bounded ancestry, tag and container ownership, and metadata reload.
- **Next action** Verify image removal with explicit platform selectors.

### Platform-qualified image deletion

- **Title** Delete a staged platform while preserving OCI image indexes.
- **Description** Apply API 1.57 `platforms` selection to a shared ARM64 manifest.
- **Dependencies** Verified OCI index proofs, durable tag metadata, and content reclamation.
- **Acceptance criteria** Require force, reject malformed and absent selections, keep both index aliases after deletion and restart, and restore platform availability on archive load.
- **Failure** The previous app rejected the versioned request before it could evaluate the platform.
- **Implementation** Persist withdrawal by manifest digest, retain index metadata and pinned container data, and clear the withdrawal on load or pull.
- **Evidence** DC-142 matched in 5.521 seconds on Conjet and 12.103 on Docker. DC-130 passed in 3.618 seconds and DC-132 passed in 4.051 seconds on the same app. Two metadata tests and strict bundle signature verification passed.
- **Receipts** `cold-compare-dc-142-platform-delete-49.json`, `platform-delete-unit-49.json` and `schema-inventory-29.json`.
- **Review** Checked shared content ownership, restart recovery, preservation of legacy tag snapshots, and separation of API 1.44 and API 1.57 evidence.
- **Next action** Qualify container retention after platform withdrawal and selection across multiple staged platforms.

### Prioritized operation inventory

| Family | Existing assertions and open work |
| --- | --- |
| Build, cache and import | DC-060 through DC-066 cover Dockerfile input, cache invalidation and transfer, outputs, concurrent builds and Bake. The ARTEX frontend tasks below describe separate gaps. |
| Images | DC-035 through DC-042 and DC-090 through DC-098 cover reference selection, registry TLS and push, archive round-trip, ownership and cancellation. DC-119 through DC-122 cover labels, time filters and explicit 1.57 local summaries. DC-123 through DC-126 cover HTTPS discovery, provenance, restarts and alias removal. DC-127 covers index and child summaries and shared sizes. DC-128 covers indexed history and exports. DC-129 covers compressed OCI load and named index round-trip. DC-130 covers explicit API 1.57 platform options for history, save and load with one staged platform. DC-131 covers untagged indexes and inspect, history, tag and save by ID. DC-132 covers container creation and non-forced shared index removal by ID. DC-133 covers legacy OCI index listing and filters. DC-134 covers manifest-based counts and ambiguous time-filter IDs. DC-135 covers the native nested OCI archive round trip. DC-137 through DC-142 cover forced tag, target, digest and platform removal and ancestry pruning. Build and signature provenance, nested registry indexes, selection across multiple staged platforms and container retention after platform withdrawal remain open. |
| DNS, published ports and service networking | DC-051 through DC-059 cover project and application DNS, network mutation and external paths. DC-055 fails at the host accept boundary. DC-103 and DC-112 cover generated and explicit aliases during bridge rename. |
| Mounts, volumes and persistence | DC-007, DC-008, DC-043 through DC-050 and DC-108 through DC-110 cover existing persistence, mount and volume assertions. Custom drivers, multiple mounts and additional API versions still need explicit contracts. |
| Exec, logs, health and lifecycle | DC-004, DC-009 through DC-018, DC-068, DC-071 and DC-089 cover core assertions. Live and historical logs, concurrent cancellation and additional health fields need exact operation mappings. |
| CLI plugins and API rows | The current command, schema and protocol receipts enumerate each unmapped, blocked or mapped row. Positive managed-plugin coverage needs an isolated plugin with a real volume data path. Optional plugins need pinned executables and applicable service access. |

## INPROGRESS

### DC-BUILD-002 — Frontend metadata mount and identity

Title: Enforce the external Dockerfile frontend's OCI configuration.
Description: Support its read-only metadata mount, isolated network namespace and requested supplementary groups.
Is blocked by task: None; the rejected preset has been captured.
Acceptance Criteria: Validate the metadata source under the owned worker root, retain a verified descriptor, enforce read-only mount flags, match group/network behavior and prove cancellation unmounts it. Invalid sources remain rejected.
Problem and Evidence: ARTEX reaches `unsupported live BuildKit OCI preset`; its frontend adds `/run/config/buildkit/metadata`, a network namespace and group 0.
Approach: Implement the actual mount and identity semantics; do not add a policy hash that accepts unimplemented behavior.
Evidence: conjet-compat-evidence/rejected-frontend-policy.json and artex-policy.json on ExternalSSD.
Source: guest/launch-service/src/build_snapshot/bundle.rs and mounts.rs.
Review: Investigation complete; implementation remains outstanding.
Next Action: Add owned metadata descriptor transfer and focused mount/identity fixtures.

## UNDERREVIEW

### DC-BUILD-001 — Verified Docker Hub build mirror

Title: Separate BuildKit content downloads from runnable-image admission.
Description: Serve tags, manifest lists and verified blobs for ordinary Docker Hub build dependencies.
Is blocked by task: None.
Acceptance Criteria: ARTEX resolves and extracts its unchanged `docker/dockerfile:1` frontend. Reject corrupt/unauthorized content, unsafe repository paths and exceeded bounds. Existing sample builds and Core memory remain passing.
Problem and Evidence: The previous mirror accepted only fixture image references and closed unsupported tag requests without a response.
Approach: Dedicated bounded content-addressed cache; repository-scoped descriptor grants; preserve image/worker privilege admission.
Evidence: 36 focused Rust tests; ARTEX frontend downloaded and extracted; packaged smoke/memory receipts recorded in conjet-compat-evidence.
Source: jetstream/src/native/docker/build_mirror.rs and build_registry.rs.
Review: Pending independent review; does not qualify ARTEX execution or full Docker compatibility.
Next Action: Review the isolated increment and complete DC-BUILD-002 onward.

## DONE

DC-104, DC-106, DC-108, DC-109 and DC-110 have matching bounded cold receipts
for the resumed package. See [Docker command compatibility status](docker-command-compatibility-status.md).

## BACKLOG

### DC-BUILD-003 — Frontend duplex protocol

Title: Carry stdin and stdout between BuildKit and its frontend without loss.
Description: Add owned, bounded bidirectional input/output to BuildRuntime operations.
Is blocked by task: DC-BUILD-002.
Acceptance Criteria: Frontend RPC completes; streams larger than 64 KiB are delivered exactly once; backpressure, EOF and cancellation terminate cleanly without orphaned processes.
Problem and Evidence: BuildOperation has no stdin operation; process_spec sets open_stdin false; current output is retained under a fixed workload budget.
Approach: Reuse workload input primitives and introduce acknowledged bounded stream consumption under the verified execution handle.
Evidence: Source inspection; runtime acceptance pending.
Source: guest/launch-service/src/build_runtime.rs; fresh_fixture.rs; workload_input.rs.
Review: Pending.
Next Action: Add a round-trip streaming fixture before enabling frontend execution.

### DC-BUILD-004 — Concurrent build execution ownership

Title: Run independent BuildKit executions concurrently.
Description: Replace the single ActiveBuild slot with bounded per-worker execution ownership.
Is blocked by task: DC-BUILD-003.
Acceptance Criteria: A frontend and two independent RUN steps overlap; identities, output, roots and cancellation cannot cross workers; all owned resources are reconciled on shutdown.
Problem and Evidence: BuildRuntime currently retains one active execution.
Approach: Key execution state by worker generation and runtime ID; enforce a capacity limit and per-execution cleanup.
Evidence: Source inspection; runtime acceptance pending.
Source: guest/launch-service/src/fresh_fixture.rs.
Review: Pending.
Next Action: Implement ownership tests and concurrent lifecycle fixtures.

### DC-BUILD-005 — Long RUN cancellation and timeout

Title: Support RUN steps beyond the fixture's 33-second wait.
Description: Tie runtime lifetime to the owned build session and explicit cancellation policy.
Is blocked by task: DC-BUILD-004.
Acceptance Criteria: A 60-second RUN completes; canceled and disconnected builds stop only their own execution; timeout errors remain explicit; memory and mounts are reclaimed.
Problem and Evidence: build_runtime.rs uses a fixed 33-second wait deadline.
Approach: Define a supported session timeout, propagate cancellation and retain bounded control-request deadlines.
Evidence: Source inspection; runtime acceptance pending.
Source: guest/launch-service/src/build_runtime.rs.
Review: Pending.
Next Action: Reproduce duration failure and add cancellation/disconnection checks.

### DC-BUILD-006 — Unchanged ARTEX package acceptance

Title: Complete ARTEX's Compose build on an isolated installed package.
Description: Reuse the actual ARTEX project without Dockerfile edits, secret loading or service startup.
Is blocked by task: DC-BUILD-001 through DC-BUILD-005.
Acceptance Criteria: All frontend, Node, Go, Debian and Python stages complete; exported image is inspectable; a warm rebuild succeeds; Core canary and standard Docker E2E pass on the same package. Record additional discovered gaps as tasks instead of changing ARTEX.
Problem and Evidence: The current build stops at frontend admission before any application stage.
Approach: Run native-fresh-buildx.py --compose-project against a verified optimized DMG extraction and a fresh private profile.
Evidence: Current failed reproducer and cleanup receipts are retained on ExternalSSD.
Source: ARTEX/Dockerfile; ARTEX/docker-compose.yml; benchmarks/native-fresh-buildx.py.
Review: Pending.
Next Action: Rerun after the preceding execution features pass.

### DC-INFRA — Isolated differential fixture harness

Title: Run one fixture against explicit reference Docker and Conjet endpoints.
Description: Implement owned-resource cleanup, endpoint identity checks, bounded subprocesses and evidence receipts before replacing any case contract.
Is blocked by task: None.
Acceptance Criteria: Refuse default/production endpoints, non-ExternalSSD data roots and missing artifact identities; interrupt and timeout clean only task-owned resources; negative tests prove refusal.
Problem and Evidence: Existing 71-case qualification does not cover this expanded inventory.
Approach: Reuse isolated lifecycle tooling; require explicit reference and candidate sockets; never switch global context.
Evidence: Pending.
Source: benchmarks/compatibility/matrix.json; existing run-conjet-speedup.py.
Review: Pending.
Next Action: Map reusable launcher contracts and implement harness tests.

### DC-SPEC — Freeze feature and version inventory

Title: Audit pinned Engine API and Compose schema coverage.
Description: Record actual reference engine/API versions and upstream schema commits; enumerate every endpoint, request field and Compose key into covered, unsupported or not-applicable rows.
Is blocked by task: None.
Acceptance Criteria: No schema field silently omitted; platform exclusions justified; compound matrix rows split into parametrized cases; every advertised feature has enforcement evidence requirements.
Problem and Evidence: 88 starting contracts are not an exhaustive API schema audit.
Approach: Compare official pinned schemas to native adapter routes and guest capabilities; preserve original 71 cases.
Evidence: Pending.
Source: Docker Engine API and Compose specification.
Review: Pending.
Next Action: Freeze official specification revisions.

### DC-001 — version-negotiation

Title: Qualify version-negotiation.
Description: Negotiate supported API versions; reject unsupported versions without mutation.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Negotiate supported API versions; reject unsupported versions without mutation. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded api behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_api.py::test_version_negotiation with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-001 after harness and specification prerequisites pass.

### DC-002 — response-contracts

Title: Qualify response-contracts.
Description: Compare status codes, null versus absent fields, errors and filters with reference Docker.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Compare status codes, null versus absent fields, errors and filters with reference Docker. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded api behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_api.py::test_response_contracts with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-002 after harness and specification prerequisites pass.

### DC-003 — http-framing

Title: Qualify http-framing.
Description: Exercise chunked trailers, Expect, keepalive and Connection close without losing request boundaries.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Exercise chunked trailers, Expect, keepalive and Connection close without losing request boundaries. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded api behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_api.py::test_http_framing with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-003 after harness and specification prerequisites pass.

### DC-004 — exec-exit

Title: Qualify exec-exit.
Description: Java and Python SDK exec returns complete stdout, stderr and integer terminal exit status.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Java and Python SDK exec returns complete stdout, stderr and integer terminal exit status. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded api behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_api.py::test_exec_exit with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/551
Review: Pending independent review.
Next Action: Implement only DC-004 after harness and specification prerequisites pass.

### DC-005 — network-connect-status

Title: Qualify network-connect-status.
Description: Node Testcontainers connects an alias network and resolves its peer successfully.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Node Testcontainers connects an alias network and resolves its peer successfully. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded api behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_api.py::test_network_connect_status with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/878
Review: Pending independent review.
Next Action: Implement only DC-005 after harness and specification prerequisites pass.

### DC-006 — inspect-recreate

Title: Qualify inspect-recreate.
Description: Recreate from inspect metadata and preserve mounts, ports, environment and labels.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Recreate from inspect metadata and preserve mounts, ports, environment and labels. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded api behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_api.py::test_inspect_recreate with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/610
Review: Pending independent review.
Next Action: Implement only DC-006 after harness and specification prerequisites pass.

### DC-007 — durable-container

Title: Qualify durable-container.
Description: Write a checksum to a container layer; restart engine; start same container and verify bytes and metadata.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Write a checksum to a container layer; restart engine; start same container and verify bytes and metadata. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded lifecycle behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_lifecycle.py::test_durable_container with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-007 after harness and specification prerequisites pass.

### DC-008 — durable-tags

Title: Qualify durable-tags.
Description: Local image aliases resolve to the same image after engine restart.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Local image aliases resolve to the same image after engine restart. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded lifecycle behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_lifecycle.py::test_durable_tags with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-008 after harness and specification prerequisites pass.

### DC-009 — restart-policy

Title: Qualify restart-policy.
Description: Verify no, always, unless-stopped and on-failure across exit, explicit stop and engine restart.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Verify no, always, unless-stopped and on-failure across exit, explicit stop and engine restart. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded lifecycle behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_lifecycle.py::test_restart_policy with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-009 after harness and specification prerequisites pass.

### DC-010 — signal-init

Title: Qualify signal-init.
Description: PID 1 receives configured stop signal; init reaps zombies; timeout escalates and reports exit correctly.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: PID 1 receives configured stop signal; init reaps zombies; timeout escalates and reports exit correctly. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded lifecycle behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_lifecycle.py::test_signal_init with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-010 after harness and specification prerequisites pass.

### DC-011 — pause-update

Title: Qualify pause-update.
Description: Pause freezes progress; unpause resumes; resource update preserves unrelated configuration.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Pause freezes progress; unpause resumes; resource update preserves unrelated configuration. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded lifecycle behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_lifecycle.py::test_pause_update with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-011 after harness and specification prerequisites pass.

### DC-012 — name-races

Title: Qualify name-races.
Description: Concurrent create with one name admits one owner; failed start releases only its owned resources.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Concurrent create with one name admits one owner; failed start releases only its owned resources. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded lifecycle behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_lifecycle.py::test_name_races with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-012 after harness and specification prerequisites pass.

### DC-013 — lost-guest-reply

Title: Qualify lost-guest-reply.
Description: Drop a guest reply; request times out and unrelated info and cancellation remain responsive.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Drop a guest reply; request times out and unrelated info and cancellation remain responsive. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded lifecycle behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_lifecycle.py::test_lost_guest_reply with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/948
Review: Pending independent review.
Next Action: Implement only DC-013 after harness and specification prerequisites pass.

### DC-014 — disk-full-recovery

Title: Qualify disk-full-recovery.
Description: Fill isolated disk during write and pull; reclaim owned data; restart and verify recovery and original checksums.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Fill isolated disk during write and pull; reclaim owned data; restart and verify recovery and original checksums. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded lifecycle behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_lifecycle.py::test_disk_full_recovery with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-014 after harness and specification prerequisites pass.

### DC-015 — attach-reconnect

Title: Qualify attach-reconnect.
Description: StdinOnce false survives attach disconnect and reconnect without premature EOF.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: StdinOnce false survives attach disconnect and reconnect without premature EOF. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded interactive behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_interactive.py::test_attach_reconnect with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/128
Review: Pending independent review.
Next Action: Implement only DC-015 after harness and specification prerequisites pass.

### DC-016 — tty-resize

Title: Qualify tty-resize.
Description: TTY allocation and resize update guest dimensions; non-TTY stdout and stderr remain separate.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: TTY allocation and resize update guest dimensions; non-TTY stdout and stderr remain separate. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded interactive behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_interactive.py::test_tty_resize with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-016 after harness and specification prerequisites pass.

### DC-017 — detach-keys

Title: Qualify detach-keys.
Description: Detach sequence split across reads detaches without dropping ordinary input or stopping container.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Detach sequence split across reads detaches without dropping ordinary input or stopping container. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded interactive behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_interactive.py::test_detach_keys with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/128
Review: Pending independent review.
Next Action: Implement only DC-017 after harness and specification prerequisites pass.

### DC-018 — websocket-attach

Title: Qualify websocket-attach.
Description: WebSocket masking, ping, close, backpressure and disconnect have bounded memory and correct stream behavior.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: WebSocket masking, ping, close, backpressure and disconnect have bounded memory and correct stream behavior. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded interactive behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_interactive.py::test_websocket_attach with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/128
Review: Pending independent review.
Next Action: Implement only DC-018 after harness and specification prerequisites pass.

### DC-019 — cap-drop

Title: Qualify cap-drop.
Description: Drop ALL; inspect capability sets and prove a capability-dependent operation fails.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Drop ALL; inspect capability sets and prove a capability-dependent operation fails. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded security behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_security.py::test_cap_drop with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-019 after harness and specification prerequisites pass.

### DC-020 — cap-add

Title: Qualify cap-add.
Description: Add NET_ADMIN in a private network namespace; permitted operation succeeds without unrelated capabilities.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Add NET_ADMIN in a private network namespace; permitted operation succeeds without unrelated capabilities. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded security behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_security.py::test_cap_add with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-020 after harness and specification prerequisites pass.

### DC-021 — read-only

Title: Qualify read-only.
Description: Rootfs write fails while writable named volume succeeds.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Rootfs write fails while writable named volume succeeds. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded security behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_security.py::test_read_only with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-021 after harness and specification prerequisites pass.

### DC-022 — no-new-privileges

Title: Qualify no-new-privileges.
Description: Kernel NoNewPrivs is set and a controlled setuid elevation is denied.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Kernel NoNewPrivs is set and a controlled setuid elevation is denied. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded security behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_security.py::test_no_new_privileges with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-022 after harness and specification prerequisites pass.

### DC-023 — seccomp

Title: Qualify seccomp.
Description: Configured syscall allow and deny behavior matches policy; unsupported profiles fail before start.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Configured syscall allow and deny behavior matches policy; unsupported profiles fail before start. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded security behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_security.py::test_seccomp with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-023 after harness and specification prerequisites pass.

### DC-024 — namespace-sharing

Title: Qualify namespace-sharing.
Description: Verify private, host and container PID and IPC modes against guest identities without contaminating supervisor namespaces.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Verify private, host and container PID and IPC modes against guest identities without contaminating supervisor namespaces. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded security behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_security.py::test_namespace_sharing with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-024 after harness and specification prerequisites pass.

### DC-025 — privileged-devices

Title: Qualify privileged-devices.
Description: Verify supported privileged and device access remains within VM boundary; unsupported requests fail explicitly.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Verify supported privileged and device access remains within VM boundary; unsupported requests fail explicitly. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded security behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_security.py::test_privileged_devices with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-025 after harness and specification prerequisites pass.

### DC-026 — cpu-quota

Title: Qualify cpu-quota.
Description: Quota is applied and sustained load shows throttling; removing quota preserves other limits.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Quota is applied and sustained load shows throttling; removing quota preserves other limits. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded limits behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_limits.py::test_cpu_quota with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/129
Review: Pending independent review.
Next Action: Implement only DC-026 after harness and specification prerequisites pass.

### DC-027 — cpu-affinity

Title: Qualify cpu-affinity.
Description: Requested available CPUs constrain execution; invalid CPU sets are rejected atomically.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Requested available CPUs constrain execution; invalid CPU sets are rejected atomically. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded limits behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_limits.py::test_cpu_affinity with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/129
Review: Pending independent review.
Next Action: Implement only DC-027 after harness and specification prerequisites pass.

### DC-028 — memory-oom

Title: Qualify memory-oom.
Description: Hard limit triggers expected OOM state while sibling workload remains healthy.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Hard limit triggers expected OOM state while sibling workload remains healthy. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded limits behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_limits.py::test_memory_oom with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-028 after harness and specification prerequisites pass.

### DC-029 — reservation-swap

Title: Qualify reservation-swap.
Description: Reservation and memory-plus-swap combinations match reference cgroup behavior; unsupported settings are explicit.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Reservation and memory-plus-swap combinations match reference cgroup behavior; unsupported settings are explicit. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded limits behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_limits.py::test_reservation_swap with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/129; https://github.com/libracoder/kiri/issues/523
Review: Pending independent review.
Next Action: Implement only DC-029 after harness and specification prerequisites pass.

### DC-030 — pids-ulimits

Title: Qualify pids-ulimits.
Description: Fork and file-open fixtures hit configured PID and descriptor limits without exhausting guest.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Fork and file-open fixtures hit configured PID and descriptor limits without exhausting guest. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded limits behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_limits.py::test_pids_ulimits with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-030 after harness and specification prerequisites pass.

### DC-031 — transactional-update

Title: Qualify transactional-update.
Description: Invalid multi-field update leaves all previously effective limits unchanged.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Invalid multi-field update leaves all previously effective limits unchanged. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded limits behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_limits.py::test_transactional_update with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-031 after harness and specification prerequisites pass.

### DC-032 — idle-burst

Title: Qualify idle-burst.
Description: Database stays healthy through idle reclaim then a workload burst; verify growth and data integrity.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Database stays healthy through idle reclaim then a workload burst; verify growth and data integrity. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded core behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_core.py::test_idle_burst with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/891
Review: Pending independent review.
Next Action: Implement only DC-032 after harness and specification prerequisites pass.

### DC-033 — reclaim-stability

Title: Qualify reclaim-stability.
Description: Eight-hour idle-stack soak measures host footprint, guest pressure, faults and IO without recurring reclaim oscillation.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Eight-hour idle-stack soak measures host footprint, guest pressure, faults and IO without recurring reclaim oscillation. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded core behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_core.py::test_reclaim_stability with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/646
Review: Pending independent review.
Next Action: Implement only DC-033 after harness and specification prerequisites pass.

### DC-034 — mixed-pressure

Title: Qualify mixed-pressure.
Description: Concurrent database and build under pressure preserve checksums, limits and bounded preparation eviction.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Concurrent database and build under pressure preserve checksums, limits and bounded preparation eviction. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded core behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_core.py::test_mixed_pressure with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-034 after harness and specification prerequisites pass.

### DC-035 — general-references

Title: Qualify general-references.
Description: Pull mutable tags and digests from public and private registries; resolve correct platform and immutable identity.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Pull mutable tags and digests from public and private registries; resolve correct platform and immutable identity. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded images behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_images.py::test_general_references with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-035 after harness and specification prerequisites pass.

### DC-036 — auth-null-fields

Title: Qualify auth-null-fields.
Description: SDK authentication with optional null fields works; invalid and expired tokens fail without leaking credentials.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: SDK authentication with optional null fields works; invalid and expired tokens fail without leaking credentials. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded images behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_images.py::test_auth_null_fields with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/654
Review: Pending independent review.
Next Action: Implement only DC-036 after harness and specification prerequisites pass.

### DC-037 — registry-tls

Title: Qualify registry-tls.
Description: Custom CA and proxy paths work; untrusted certificates and cross-origin credential forwarding are rejected.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Custom CA and proxy paths work; untrusted certificates and cross-origin credential forwarding are rejected. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded images behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_images.py::test_registry_tls with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-037 after harness and specification prerequisites pass.

### DC-038 — push-digests

Title: Qualify push-digests.
Description: Push and pull roundtrip preserve manifest identity; RepoDigests contains registry digest rather than config ID.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Push and pull roundtrip preserve manifest identity; RepoDigests contains registry digest rather than config ID. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded images behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_images.py::test_push_digests with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-038 after harness and specification prerequisites pass.

### DC-039 — diffids-scanner

Title: Qualify diffids-scanner.
Description: Inspect RootFS diff IDs match saved archive; Trivy can scan through Docker API.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Inspect RootFS diff IDs match saved archive; Trivy can scan through Docker API. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded images behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_images.py::test_diffids_scanner with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/573
Review: Pending independent review.
Next Action: Implement only DC-039 after harness and specification prerequisites pass.

### DC-040 — archive-roundtrip

Title: Qualify archive-roundtrip.
Description: Save and load compressed and multi-image archives preserving tags, metadata and runnable contents.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Save and load compressed and multi-image archives preserving tags, metadata and runnable contents. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded images behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_images.py::test_archive_roundtrip with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-040 after harness and specification prerequisites pass.

### DC-041 — concurrent-ingest

Title: Qualify concurrent-ingest.
Description: Concurrent loads sharing layers and canceled transfers preserve atomic image publication and reference counts.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Concurrent loads sharing layers and canceled transfers preserve atomic image publication and reference counts. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded images behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_images.py::test_concurrent_ingest with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/756
Review: Pending independent review.
Next Action: Implement only DC-041 after harness and specification prerequisites pass.

### DC-042 — prune-references

Title: Qualify prune-references.
Description: Prune and replacement reclaim only unused content; referenced image and layer data remain intact.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Prune and replacement reclaim only unused content; referenced image and layer data remain intact. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded images behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_images.py::test_prune_references with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/864; https://github.com/libracoder/kiri/issues/722
Review: Pending independent review.
Next Action: Implement only DC-042 after harness and specification prerequisites pass.

### DC-043 — volume-in-use

Title: Qualify volume-in-use.
Description: Force removal of a volume referenced by running or stopped container is refused and checksum survives.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Force removal of a volume referenced by running or stopped container is refused and checksum survives. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded storage behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_storage.py::test_volume_in_use with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/773
Review: Pending independent review.
Next Action: Implement only DC-043 after harness and specification prerequisites pass.

### DC-044 — volume-copyup

Title: Qualify volume-copyup.
Description: Named and anonymous volume population, nocopy, UID and mode match reference behavior.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Named and anonymous volume population, nocopy, UID and mode match reference behavior. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded storage behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_storage.py::test_volume_copyup with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-044 after harness and specification prerequisites pass.

### DC-045 — archive-ownership

Title: Qualify archive-ownership.
Description: Copy in and out preserve expected UID, GID, mode, links and directory-content semantics.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Copy in and out preserve expected UID, GID, mode, links and directory-content semantics. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded storage behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_storage.py::test_archive_ownership with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/741; https://github.com/libracoder/kiri/issues/617
Review: Pending independent review.
Next Action: Implement only DC-045 after harness and specification prerequisites pass.

### DC-046 — host-file-events

Title: Qualify host-file-events.
Description: Host create, atomic save, rename and delete emit events and trigger application reload.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Host create, atomic save, rename and delete emit events and trigger application reload. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded storage behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_storage.py::test_host_file_events with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/531
Review: Pending independent review.
Next Action: Implement only DC-046 after harness and specification prerequisites pass.

### DC-047 — host-permissions

Title: Qualify host-permissions.
Description: Parallel non-root creates and renames preserve permission semantics without intermittent EACCES.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Parallel non-root creates and renames preserve permission semantics without intermittent EACCES. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded storage behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_storage.py::test_host_permissions with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/796
Review: Pending independent review.
Next Action: Implement only DC-047 after harness and specification prerequisites pass.

### DC-048 — filesystem-metadata

Title: Qualify filesystem-metadata.
Description: Exercise xattrs, hardlinks, sparse files, locking and fsync on supported mount types.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Exercise xattrs, hardlinks, sparse files, locking and fsync on supported mount types. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded storage behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_storage.py::test_filesystem_metadata with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-048 after harness and specification prerequisites pass.

### DC-049 — mount-paths

Title: Qualify mount-paths.
Description: Bind ExternalSSD paths with spaces and Unicode; distinguish host case sensitivity from guest volume behavior.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Bind ExternalSSD paths with spaces and Unicode; distinguish host case sensitivity from guest volume behavior. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded storage behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_storage.py::test_mount_paths with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-049 after harness and specification prerequisites pass.

### DC-050 — tmpfs-options

Title: Qualify tmpfs-options.
Description: Tmpfs size, UID, GID and mode apply even when image target directory is absent.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Tmpfs size, UID, GID and mode apply even when image target directory is absent. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded storage behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_storage.py::test_tmpfs_options with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-050 after harness and specification prerequisites pass.

### DC-051 — project-dns

Title: Qualify project-dns.
Description: Two Compose projects using same service names resolve only their own peers.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Two Compose projects using same service names resolve only their own peers. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_project_dns with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/294
Review: Pending independent review.
Next Action: Implement only DC-051 after harness and specification prerequisites pass.

### DC-052 — application-dns

Title: Qualify application-dns.
Description: Go gRPC, Node and JVM resolvers connect successfully over sustained requests.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Go gRPC, Node and JVM resolvers connect successfully over sustained requests. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_application_dns with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/715
Review: Pending independent review.
Next Action: Implement only DC-052 after harness and specification prerequisites pass.

### DC-053 — network-mutation

Title: Qualify network-mutation.
Description: Connect and disconnect first and secondary networks; update aliases and release DNS listeners.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Connect and disconnect first and secondary networks; update aliases and release DNS listeners. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_network_mutation with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/789; https://github.com/libracoder/kiri/issues/248
Review: Pending independent review.
Next Action: Implement only DC-053 after harness and specification prerequisites pass.

### DC-054 — internal-isolation

Title: Qualify internal-isolation.
Description: Internal network prevents egress while allowed peers communicate; configured bridge isolation is enforced.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Internal network prevents egress while allowed peers communicate; configured bridge isolation is enforced. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_internal_isolation with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-054 after harness and specification prerequisites pass.

### DC-055 — ports

Title: Qualify ports.
Description: TCP and UDP publication, loopback versus LAN binding, ephemeral ports and collisions match selected platform contract.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: TCP and UDP publication, loopback versus LAN binding, ephemeral ports and collisions match selected platform contract. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_ports with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-055 after harness and specification prerequisites pass.

### DC-056 — idle-stream

Title: Qualify idle-stream.
Description: Keep a TCP session idle beyond five minutes then transfer bytes without unexpected disconnect.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Keep a TCP session idle beyond five minutes then transfer bytes without unexpected disconnect. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_idle_stream with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/530
Review: Pending independent review.
Next Action: Implement only DC-056 after harness and specification prerequisites pass.

### DC-057 — host-access

Title: Qualify host-access.
Description: Reach macOS IPv4 and IPv6 loopback services using documented host gateway behavior.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Reach macOS IPv4 and IPv6 loopback services using documented host gateway behavior. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_host_access with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-057 after harness and specification prerequisites pass.

### DC-058 — dual-stack

Title: Qualify dual-stack.
Description: IPv4 and IPv6 static endpoints, IPAM and inspection agree with actual connectivity.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: IPv4 and IPv6 static endpoints, IPAM and inspection agree with actual connectivity. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_dual_stack with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-058 after harness and specification prerequisites pass.

### DC-059 — vpn-proxy

Title: Qualify vpn-proxy.
Description: Approved split-tunnel VPN and proxy fixtures resolve and route correctly without altering host networking globally.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Approved split-tunnel VPN and proxy fixtures resolve and route correctly without altering host networking globally. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded network behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_network.py::test_vpn_proxy with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-059 after harness and specification prerequisites pass.

### DC-060 — dockerfile

Title: Qualify dockerfile.
Description: Test each pinned Dockerfile instruction and flag through separate parametrized fixtures, including multi-stage and ignore rules.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Test each pinned Dockerfile instruction and flag through separate parametrized fixtures, including multi-stage and ignore rules. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded build behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_build.py::test_dockerfile with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-060 after harness and specification prerequisites pass.

### DC-061 — cache-invalidation

Title: Qualify cache-invalidation.
Description: Unchanged, source-only and dependency changes reuse only valid cache; outputs have expected checksums.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Unchanged, source-only and dependency changes reuse only valid cache; outputs have expected checksums. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded build behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_build.py::test_cache_invalidation with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-061 after harness and specification prerequisites pass.

### DC-062 — secret-ssh

Title: Qualify secret-ssh.
Description: Secret and SSH sessions work; secret material is absent from final image, history and exported cache.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Secret and SSH sessions work; secret material is absent from final image, history and exported cache. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded build behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_build.py::test_secret_ssh with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-062 after harness and specification prerequisites pass.

### DC-063 — drivers

Title: Qualify drivers.
Description: Qualify default docker and docker-container drivers separately with explicit capability reporting.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Qualify default docker and docker-container drivers separately with explicit capability reporting. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded build behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_build.py::test_drivers with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/49
Review: Pending independent review.
Next Action: Implement only DC-063 after harness and specification prerequisites pass.

### DC-064 — outputs

Title: Qualify outputs.
Description: Load, OCI, local and registry outputs preserve identity; built image is immediately inspectable and runnable.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Load, OCI, local and registry outputs preserve identity; built image is immediately inspectable and runnable. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded build behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_build.py::test_outputs with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-064 after harness and specification prerequisites pass.

### DC-065 — cancel-concurrent

Title: Qualify cancel-concurrent.
Description: Concurrent builds plus cancellation clean mounts and processes without corrupting cache or sibling build.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Concurrent builds plus cancellation clean mounts and processes without corrupting cache or sibling build. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded build behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_build.py::test_cancel_concurrent with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-065 after harness and specification prerequisites pass.

### DC-066 — contexts-bake

Title: Qualify contexts-bake.
Description: Named and remote contexts, cache import/export and Bake targets produce expected artifacts.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Named and remote contexts, cache import/export and Bake targets produce expected artifacts. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded build behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_build.py::test_contexts_bake with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-066 after harness and specification prerequisites pass.

### DC-067 — config-resolution

Title: Qualify config-resolution.
Description: Overrides, interpolation, env files, profiles, includes and relative paths match pinned official Compose processing.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Overrides, interpolation, env files, profiles, includes and relative paths match pinned official Compose processing. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded compose behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_compose.py::test_config_resolution with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-067 after harness and specification prerequisites pass.

### DC-068 — health-dependencies

Title: Qualify health-dependencies.
Description: Started, healthy and completed dependencies plus up wait enforce actual readiness and failure semantics.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Started, healthy and completed dependencies plus up wait enforce actual readiness and failure semantics. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded compose behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_compose.py::test_health_dependencies with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-068 after harness and specification prerequisites pass.

### DC-069 — resource-fields

Title: Qualify resource-fields.
Description: Compose limits, reservations and capabilities reach actual cgroup and process state; no silent ineffective settings.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Compose limits, reservations and capabilities reach actual cgroup and process state; no silent ineffective settings. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded compose behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_compose.py::test_resource_fields with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-069 after harness and specification prerequisites pass.

### DC-070 — secrets-configs

Title: Qualify secrets-configs.
Description: File and supported environment sources mount with correct targets and access; missing sources fail before start.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: File and supported environment sources mount with correct targets and access; missing sources fail before start. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded compose behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_compose.py::test_secrets_configs with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-070 after harness and specification prerequisites pass.

### DC-071 — lifecycle-scale

Title: Qualify lifecycle-scale.
Description: Scale, recreate, restart, orphan removal and down preserve or remove resources according to flags.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Scale, recreate, restart, orphan removal and down preserve or remove resources according to flags. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded compose behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_compose.py::test_lifecycle_scale with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-071 after harness and specification prerequisites pass.

### DC-072 — watch-hooks

Title: Qualify watch-hooks.
Description: Supported watch and lifecycle hooks execute in correct order; failures and unsupported configuration are explicit.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Supported watch and lifecycle hooks execute in correct order; failures and unsupported configuration are explicit. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded compose behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_compose.py::test_watch_hooks with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-072 after harness and specification prerequisites pass.

### DC-073 — build-pull-policy

Title: Qualify build-pull-policy.
Description: Up build and pull policy select correct artifact; project build secrets and additional contexts function.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Up build and pull policy select correct artifact; project build secrets and additional contexts function. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded compose behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_compose.py::test_build_pull_policy with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-073 after harness and specification prerequisites pass.

### DC-074 — testcontainers

Title: Qualify testcontainers.
Description: Run pinned Java, Node, Python, Go and .NET fixtures including readiness, exec, networks and cleanup.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Run pinned Java, Node, Python, Go and .NET fixtures including readiness, exec, networks and cleanup. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded ecosystem behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_ecosystem.py::test_testcontainers with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-074 after harness and specification prerequisites pass.

### DC-075 — devcontainers

Title: Qualify devcontainers.
Description: Open a pinned development fixture with mounts, non-root user, exec and rebuild; verify file edits.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Open a pinned development fixture with mounts, non-root user, exec and rebuild; verify file edits. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded ecosystem behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_ecosystem.py::test_devcontainers with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-075 after harness and specification prerequisites pass.

### DC-076 — database-stack

Title: Qualify database-stack.
Description: Application plus PostgreSQL, Redis and reverse proxy serves requests across recreate and engine restart.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Application plus PostgreSQL, Redis and reverse proxy serves requests across recreate and engine restart. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded ecosystem behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_ecosystem.py::test_database_stack with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-076 after harness and specification prerequisites pass.

### DC-077 — help-no-effects

Title: Qualify help-no-effects.
Description: All help and version commands leave processes, Docker config, shell profiles and startup registrations unchanged.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: All help and version commands leave processes, Docker config, shell profiles and startup registrations unchanged. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded product behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_product.py::test_help_no_effects with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/982
Review: Pending independent review.
Next Action: Implement only DC-077 after harness and specification prerequisites pass.

### DC-078 — socket-coexistence

Title: Qualify socket-coexistence.
Description: Explicit test context remains isolated; startup and stop do not replace production socket or selected context.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Explicit test context remains isolated; startup and stop do not replace production socket or selected context. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded product behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_product.py::test_socket_coexistence with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-078 after harness and specification prerequisites pass.

### DC-079 — upgrade-rollback

Title: Qualify upgrade-rollback.
Description: Installed candidate preserves supported data across upgrade and documented rollback using isolated copies.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Installed candidate preserves supported data across upgrade and documented rollback using isolated copies. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded product behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_product.py::test_upgrade_rollback with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-079 after harness and specification prerequisites pass.

### DC-080 — single-node

Title: Qualify single-node.
Description: Init and leave plus service create, inspect and remove expose correct task lifecycle.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Init and leave plus service create, inspect and remove expose correct task lifecycle. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded swarm behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_swarm.py::test_single_node with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: https://github.com/libracoder/kiri/issues/603
Review: Pending independent review.
Next Action: Implement only DC-080 after harness and specification prerequisites pass.

### DC-081 — update-rollback

Title: Qualify update-rollback.
Description: Rolling service update, failure rollback, replicas and job modes follow declared policy.
Is blocked by task: DC-INFRA, DC-SPEC, DC-080.
Acceptance Criteria: Rolling service update, failure rollback, replicas and job modes follow declared policy. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded swarm behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_swarm.py::test_update_rollback with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-081 after harness and specification prerequisites pass.

### DC-082 — secrets-configs

Title: Qualify secrets-configs.
Description: Service secrets and configs have expected permissions, lifecycle and access restrictions.
Is blocked by task: DC-INFRA, DC-SPEC, DC-080.
Acceptance Criteria: Service secrets and configs have expected permissions, lifecycle and access restrictions. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded swarm behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_swarm.py::test_secrets_configs with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-082 after harness and specification prerequisites pass.

### DC-083 — overlay-routing

Title: Qualify overlay-routing.
Description: Multi-node overlay discovery, VIP and routing mesh reach healthy tasks across nodes.
Is blocked by task: DC-INFRA, DC-SPEC, DC-080.
Acceptance Criteria: Multi-node overlay discovery, VIP and routing mesh reach healthy tasks across nodes. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded swarm behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_swarm.py::test_overlay_routing with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-083 after harness and specification prerequisites pass.

### DC-084 — quorum-recovery

Title: Qualify quorum-recovery.
Description: Three managers survive leader loss; partition and recovery preserve agreed state without duplicate ownership.
Is blocked by task: DC-INFRA, DC-SPEC, DC-080.
Acceptance Criteria: Three managers survive leader loss; partition and recovery preserve agreed state without duplicate ownership. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded swarm behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_swarm.py::test_quorum_recovery with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-084 after harness and specification prerequisites pass.

### DC-085 — amd64

Title: Qualify amd64.
Description: Foreign-platform pull, build and execution use emulation correctly or fail explicitly before execution.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Foreign-platform pull, build and execution use emulation correctly or fail explicitly before execution. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded advanced behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_advanced.py::test_amd64 with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-085 after harness and specification prerequisites pass.

### DC-086 — plugins

Title: Qualify plugins.
Description: Each advertised volume, network and logging plugin contract passes lifecycle and failure tests.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Each advertised volume, network and logging plugin contract passes lifecycle and failure tests. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded advanced behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_advanced.py::test_plugins with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-086 after harness and specification prerequisites pass.

### DC-087 — gpu-cdi

Title: Qualify gpu-cdi.
Description: Advertised GPU or CDI devices perform a real workload; unavailable hardware is not reported as supported.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Advertised GPU or CDI devices perform a real workload; unavailable hardware is not reported as supported. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded advanced behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_advanced.py::test_gpu_cdi with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-087 after harness and specification prerequisites pass.

### DC-088 — rootless-checkpoint

Title: Qualify rootless-checkpoint.
Description: Rootless and checkpoint restore require separate declared capability fixtures; unsupported modes remain explicit.
Is blocked by task: DC-INFRA, DC-SPEC.
Acceptance Criteria: Rootless and checkpoint restore require separate declared capability fixtures; unsupported modes remain explicit. Positive, invalid-input and cleanup checks pass against pinned reference and candidate; restart/failure variants apply where state persists.
Problem and Evidence: Expanded advanced behavior is UNTESTED; 71/71 does not establish this case.
Approach: Replace cases/test_advanced.py::test_rootless_checkpoint with a real bounded fixture; reproduce difference before changing engine; add focused Rust/Swift regression tests for defects.
Evidence: Pending; no runtime checks executed.
Source: Pinned official Docker specification; see matrix plan.
Review: Pending independent review.
Next Action: Implement only DC-088 after harness and specification prerequisites pass.

### DC-RELEASE — Installed package qualification

Title: Enforce expanded compatibility on the exact final release candidate.
Description: Run selected release profile, retained 71-case gate, package checks and comparative benchmarks against exact optimized artifacts.
Is blocked by task: All cases required by the reviewed release scope; DC-INFRA; DC-SPEC.
Acceptance Criteria: No required skip, missing, unsupported or failed case; evidence bound to package hashes and manifest hash; cleanup verified; benchmark errors retained separately; required CI/review/signing checks pass.
Problem and Evidence: Inventory validation and placeholder tests cannot qualify a release.
Approach: Add receipt verification and release-workflow gating after real fixtures exist; run final installed package from ExternalSSD with production fingerprints before/after.
Evidence: Pending.
Source: installed-native-compatibility.md; docker-benchmark-results.md.
Review: Pending.
Next Action: Define strict receipt schema and tests for forged/mismatched/missing evidence.
