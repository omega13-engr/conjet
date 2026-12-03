# OCI layer integration increment

The approved reusable-layer plan is **not complete**. This increment integrates
`origin/main` at `48e3d4d` into `feat/persistent-host-shares-compose` at `8543a71`,
without rewriting either history. PR #55 remains draft.

The ten conflict resolutions preserve persistent host shares, binary transfer,
CPU configuration, released kernel/assets, DNS, memory behavior, newer image
identity handling, health output, and the newer compatibility harness cleanup.

## Protocol compatibility

Released main uses wire IDs 41–43 for ProcessList, ContainerExport and ImageCopy.
The feature branch previously used 41 for ImageUpload. ImageUpload now uses 44
and advertises `native_image_binary_4m_v2`. Host selection checks that exact
capability. Either older peer therefore falls back to the existing bounded JSON
image writes instead of interpreting a binary-upload header as ProcessList.
The new regression pins all four IDs and the capability version. The old v1
benchmark report is historical and has not been rewritten.

## Checks

- Release Rust workspace test compilation passed. 374 unit cases passed:
  84 guest library, 138 host library, 152 native host binary. Each case ran in its
  own process group with a 13-second execution cutoff and 2 seconds reserved for
  termination/reaping. The three listing invocations also passed.
- 24 focused Swift cases passed individually under the same deadline: shared
  directories, profile configuration, VM controller and the shared-folders view.
- The packaged-probe Python regression passed under the same runner.
- Release ARM64 Linux guest compilation passed with the explicit rustup stable
  compiler/linker. The default Homebrew compiler cannot see rustup's Linux stdlib.
- Swift release build and debug test compilation passed using `--build-system
  native`. Default SwiftBuild failed compiling SwiftTerm's Metal shader; release
  test compilation also rejected modules without testing enabled. Neither failed
  build is counted as a passing check.
- Staging the release app with the freshly built host/guest, verified installed
  NativeCore assets, and ad-hoc signing passed. `codesign --verify --deep --strict`
  passed. Nothing was installed or launched as a production replacement.
- `cargo fmt --all -- --check`, Ruff for the two conflicted Python files, Python
  AST parsing, and `git diff --check` passed. `graphify update .` completed.
- Strict workspace Clippy failed on existing deprecated `fetch_update`, constant
  `chunks_exact`, and macOS-only dead-code diagnostics. See [diagnostics](clippy.log).
  The implicated helper modules are unchanged against main; server changes only
  advertise/dispatch binary upload. Lints were not weakened.

[Per-case results](checks.json) record elapsed time, exits, timeouts and process-group
cleanup. The [shared-folders screenshot](shared-folders.png) was visually inspected:
read-only/read-write approvals, unavailable-folder error, and restart notice remain.
This is an isolated view fixture, **not live end-to-end VM qualification**.

## Remaining acceptance

LAYER-001 remains in progress: live integrated share/binary-fallback checks,
complete import/preparation attribution and a reproducible measured baseline are
still required. Current main defers cold ChumMem qualification; the approved
180-second startup lane must be implemented with an end-to-end deadline before
running it. No runtime benchmark was attempted in this increment.

LAYER-002 through LAYER-005 are not implemented: import still flattens images,
guest storage still prepares whole images, and global preparation serialization
remains. Durable reusable layers, reservations, worker admission, immutable lower
snapshots, pin-aware prune, fault/restart coverage, real ChumMem integration and
matched Kiri qualification are outstanding. No performance improvement or
superiority is claimed from integration or unit tests.
