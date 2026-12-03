# Conjet 3.2.1

Patch release preparation; not yet published.

- Fix repeated Native Docker builds failing with `ExternalSSD OCI image capacity exceeded` after the image store accumulated 16 manifests. Disk-backed stores now admit content against available space on their actual host filesystem instead of fixed image-count and aggregate-byte ceilings. Saved image metadata also survives reopening beyond 16 manifests.
- Fix Buildx worker discovery failing immediately when the lazily started worker disconnects before its HTTP/2 preface. Read-only `Info` and `ListWorkers` wait up to five seconds for a ready transport, honoring earlier caller cancellation. Build execution is not replayed.

Existing per-image, request, tag and metadata safety limits remain. This patch does not change the guest kernel, Core dynamic-memory policy, stored image formats, or production data.

[Verification and limitations](../qa/native-image-capacity-buildkit/README.md). Developer ID signing, notarization, exact-package checks and publication remain pending until the patch lands on main.
