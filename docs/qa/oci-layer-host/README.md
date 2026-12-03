# LAYER-002: host layer preservation

Disk-store imports now retain validated original OCI blobs and publish a versioned image receipt without eagerly serializing a whole-image package. Docker archives, OCI imports, registry pulls and BuildKit export imports use the existing common publication interface. Config identities and original blob exports remain unchanged. Compressed blob digests, uncompressed DiffIDs, bounded tar parsing and filesystem-history validation precede receipt publication. Metadata and one decoded layer are held at a time; complete archives are not buffered.

Existing whole-image receipts remain readable. A legacy package is generated under an immutable `fallback` directory only when a whole-image guest launch needs it. Recovery removes interrupted fallback staging. Inventory and prune retain shared blobs.

Release workspace test compilation passed. All 154 native unit tests passed in 1.121 seconds including runner setup/cleanup, with no timeout or remaining process group. New regressions cover shared blob counts, absent eager packages, save/load, metadata inspection, fallback contents and reuse, interrupted staging recovery, shared-content retention during prune, and invalid-DiffID rollback. Existing archive/parser regressions remain passing. See native-tests.log.

There is no changed graphical surface to screenshot. These focused storage tests do not establish guest snapshot functionality, end-to-end reusable-layer readiness or a performance improvement. Live qualification follows guest integration. Original guest publication still lacks durability synchronization; LAYER-003 is pending.
