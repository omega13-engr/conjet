# CC-005: persisted-index integrity contract and defer decision

Decision: retain ancestry validation. No persisted fast index is enabled, and the
proposed no-replay reuse acceptance criterion remains unmet. CC-004's bounded
call-local cache is the selected implementation. This is an explicit integrity
gate, not a completed persistent-index implementation.

The current chain identity binds parent, DiffID and extraction policy. It does not
independently authenticate a new derived final metadata index. Receipts and roots
are ordinary owned filesystem objects. A new index plus a checksum stored beside
it would detect a one-sided accidental change, but would not establish equivalence
to the validated history. Storing dependency hashes in that same index does not
solve the trust problem: an altered index can retain correct dependency hashes
while supplying a different final tree. Revalidating those hashes is not replay
validation. Signing with a key stored beside mutable data is not an independent
trust boundary either.

## Required publication and reuse contract

A future index must bind the final chain, config-policy class, format/schema and
extractor semantics version, all dependency identities, canonical final metadata
(including hardlink alias groups), and the complete required lower-root closure.
Its expected commitment must come from independently verified immutable backing
or be recomputed from verified history. Until that backing is implemented and
qualified, retain all necessary replay, path/type/mode, extent and alias checks.
Do not silently trust a marker, a self-reported checksum, ownership alone or a
successful previous lookup.

Publication order must remain: durable dependencies and data, durable index in
private staging, atomic publication, durable containing directory, then ACK.
Missing/partial/version-incompatible indexes must fall back safely. Corrupt indexes
must not turn into accepted content. Existing receipts remain readable; no silent
migration. Dependency leases must cover validation through binding so prune cannot
remove a checked lower. Cancellation and duplicates must use existing transaction
ownership and never publish partial state.

## Why no write-only index in this increment

Replaying all ancestors to validate a newly persisted index retains the measured
cost and adds writes/syncs. Removing replay has no demonstrated equivalent trust
basis in the selected ordinary-directory backend. Introducing a new immutable
artifact, new trust-key lifecycle, or moving reconstruction into host import is
not an established performance solution. No format is shipped merely to check an
implementation box. Reuse and VM-restart reuse will still be profiled separately
with the necessary checks intact; any remaining metadata cost stays visible.

Prior corruption, cancellation, duplicate/prune and durability evidence remains
applicable to the unchanged receipt format. Hardware power loss and in-sync
interruption remain open. This decision does not claim the proposed prepared-image
attachment target is met.

## Separate reuse diagnostics

The create-only harness now prepares the same four images outside the measured
reuse phase, removes created containers, verifies four persisted layer bindings,
and creates new stopped containers. Restart mode additionally replaces the owned
VM/adapter, verifies a changed guest boot ID and identical persisted bindings, and
retains preparation and measurement traces as distinct clock epochs. Import and
preparation remain recorded separately; they are not hidden from end-to-end costs.

[Same-VM reuse](reuse/shared.json) and [restart reuse](restart/shared.json) passed
on shared images with cleanup and production unchanged. These are initial single
diagnostics; final repeated statistics are separate. Both paths used the existing
in-memory installed-image map (reloaded from persisted bindings after boot), so
there were no correlated guest preparation requests in the measured create phase.
That is not a guest CPU/disk/memory measurement. The host owner spans still omit
HTTP parsing/response boundaries; client timing is separately captured. Binding
identity must match both inspected containers and the inspected guest snapshot.

![Same-VM reuse, 0.5-second host axis](reuse/shared.png)
![Restart reuse, 0.5-second host axis](restart/shared.png)

The original [restart analyzer failure](failed-restart-analyzer.json) is preserved:
container creation/cleanup passed but the old analyzer rejected a timing-only epoch
without host/guest detailed-operation rows. The corrected validator permits that
explicit reuse-only shape only with complete trace/footer counts, owner spans and
persisted bindings; cold detail requirements are unchanged. It reports absent guest
observations as unmeasured. The failed receipt is not relabeled PASS. Eleven
attribution tests, six detail-validator tests and three create-only harness tests
pass, including missing bindings, trace loss and no import/start in measured reuse.
