# PR55 release preparation

## Maintainer decision, 2026-12-03

The maintainer accepts the measured memory peaks for this release. The retained
six unique-workload cases and earlier mixed results remain unchanged. This accepts
the observed release risk; it does not relabel the broader peak non-regression
claim as proven, remove failed samples, or authorize changing memory policy.
Historical EOF causation remains unknown. The ACK regression demonstrates its
specific deadline mechanism; the 16-create soak demonstrates only its declared
coverage. The 8.580-second observation is creation-only, not full startup.

Target **3.2.0**: authoritative `main` at `48e3d4d` has VERSION 3.1.3 and
[versioning policy](../release.md#versioning) requires a minor version for new
commands/backward-compatible features. PR55 adds profile-share commands and UI.
The prior packaging/reliability head `734845f` has green CI; preparation changes
require their own final-head checks. Native kernel and Core versions stay pinned.

## Gates and authorized scope

1. Run and review the full existing Native/Kiri comparison and actual
   `/Users/sly/Workspace/Org/chum-mem` Compose workload. This is a newly required
   merge prerequisite, not reopening the accepted peak-memory gate. Freeze exact
   runtime/harness revisions, optimized binaries, kernel, Kiri, clients and images.
   Use the frozen sample counts and retain incomplete/failed runs. Explicit budgets:
   600 seconds per build case/engine; 180 seconds for other benchmark cases,
   including setup and cleanup. Focused tests otherwise retain 15 seconds.
2. Obtain submitted independent approval and final-head green CI. Main protection
   currently requires one approving review, code-owner review and last-push
   approval. An agent's read-only review is not GitHub approval. No self-approval,
   admin bypass or merge before comparison review.
3. After eligible merge, record the exact reviewed main SHA in a clean isolated
   checkout. Dispatch `release-candidate.yml --ref main`, verify its successful
   workflow/branch/head SHA, and download `candidate-SHA`. The workflow has a
   main-only build guard. Its Linux-target LLVM compiler setup now matches CI.
4. Use existing `cloud-sign-macos-app.py` with explicit ExternalSSD output,
   then `create-macos-dmg.sh`. Use local `NOTARYTOOL_KEYCHAIN_PROFILE=conjet-notary`
   with `notarize-macos-dmg.sh`; verify Developer ID identity, hardened runtime,
   entitlements, stapling, Gatekeeper, payload identity and final DMG checksum.
   Generate or print no credentials. A missing Xcode login/cloud-sign entitlement
   or existing Keychain profile is a manual prerequisite, not permission to create
   credentials or weaken signing.
5. Qualify those exact bytes. Installed qualification in the release runbook is
   **not authorized** by this preparation task: do not replace or restart the
   user's production app/VM/socket. Report any qualification requiring that step.
   No signed tag, GHCR publication, release workflow publication or tap update
   occurs before qualification and explicit publication authorization.

Main and PR release scripts were compared directly from Git, preserving the
user's dirty/stale checkout. The storage/EROFS/concurrency work remains in the
separate [post-merge plan](post-pr55-storage-plan.md).
