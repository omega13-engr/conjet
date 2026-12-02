# Conjet 3.2.0 — release candidate notes

Preparation only; this version has not been published or package-qualified.
The minor version follows repository policy because this release adds persistent
profile-share commands and settings controls.

- Persist explicit shared-folder authorizations across daemon restarts and edit
  them through profile commands and the macOS settings interface.
- Reuse verified durable OCI layer snapshots and bounded multi-layer ancestry
  during container creation, preserving whiteout, hardlink, identity and durable
  publication checks. Linux guest SHA acceleration is selected at runtime.
- Fix the demonstrated legacy completion-reply deadline defect and improve
  partial-frame EOF diagnostics. The historical EOF cause remains unproven.
- Retry transient DMG resource-busy failures with bounded attempts and diagnostics.

The maintainer accepts the measured memory peaks for this release. This does not
establish broad peak-memory non-regression. Actual idle convergence, scoped
post-pressure recovery, fault recovery and a 16-create soak have retained evidence.
Physical power-loss durability and universal reliability are not established.

The 8.580-second result is one creation-only observation; it excludes process start
and readiness. Sub-five-second startup and superiority to Kiri are not claimed.
A new full Native/Kiri benchmark and real ChumMem Compose comparison are required
before merge and release preparation can advance to package qualification.

The native kernel pin remains unchanged; no new Core or native-kernel release is
proposed. Existing compatibility limitations remain. Developer ID signing,
notarization, stapling, exact-package qualification and release authorization
must complete before publication. See the [release preparation record](../engineering/pr55-release-preparation.md)
and [reliability evidence](../qa/pr55-reliability/README.md).
