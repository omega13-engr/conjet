# FIX-001–009 execution disposition — 2026-12-01

New worker authorized for this finite batch; old workers remain paused. Actual model and reasoning effort are not observable through available session metadata. No new worker, production runtime, production installation, release, Terminal window or persistent service was started. Dynamic-memory implementation is unchanged. The batch is **incomplete**, with the blockers below; no universal compatibility claim is made.

## Issue dispositions

| Issue | Disposition | Evidence and remaining requirement |
|---|---|---|
| FIX-001 | Closed: retain reference behavior, as requested | User selected “Retain Docker reference behavior” after receipt verification. Docker 29.10.1 historically returns `Platforms: null` for this OCI manifest. No registry change is needed for that behavior. OCI flat-index and invalid-descriptor coverage are not newly qualified. |
| FIX-002 | Fixed and verified | Atomic guest overlay DNS updates, generated-name handling and existing host rename transaction now preserve aliases/address/process. The bounded native regression passed in 4.811 seconds, including teardown. |
| FIX-003 | Implemented and locally verified; live account verification pending | Fixed-authority Hub username/token login and authenticated pull routing. Fourteen focused local tests pass; no live credential exchange was attempted. |
| FIX-004 | Blocked: independent LAN peer | No authorized second peer or successful peer-to-host control was supplied. The same-host control was not rerun. No firewall, VPN or permission changes were made. |
| FIX-005 | Closed: defect not reproduced | Shared-relay half-close tests and bounded native host-first-close E2E pass. Close-delimited HTTP proves guest EOF and exact buffered bytes; the VMM socket disappears while the container stays running. See final runtime evidence below. |
| FIX-006 | Fixed and verified on the patched kernel | Native raw-watch test passes in 5.134 seconds including cleanup: old inode receives DELETE_SELF/IGNORED, explicit reattachment sees the subsequent write and current content. Host/guest transport and a minimal bundled Linux patch are implemented; no production installation. |
| FIX-007 | Blocked: VPN prerequisites | Read-only `scutil --nc list` listed no connection services; `scutil --dns` contained zero Supplemental markers. No authorized VPN-only hostname was supplied. No private DNS names were recorded and no network configuration was changed. |
| FIX-008 | Fixed and verified for the bounded Compose-file Bake batch | Seventeen independent local exports passed in 15.005 seconds under the approved 60-second budget. Transport capacity, status/Solve starvation and local-export routing are corrected; runtime cleanup passed. |
| FIX-009 | Existing historical backing evidence sufficient; no demonstrated new defect | The September backing regression checks original nonreusable VM-object pages, live canaries and entitled guest reuse, beyond target/RSS accounting. Historical workload receipts also preserve live data and guest execution. These are historical evidence, not fresh qualification of the current package; applicability limits below remain explicit. No new soak or memory change. |

## FIX-001 reference identity

Receipts under `/Volumes/ExternalSSD/dev_workspace/tmp/conjet-command-compat-receipts/package-880de9b-sweep/`:

- `publish-trust-04-reference.json`: Docker 29.10.1, DC-098 passed, fixture elapsed 7.644990790984593 seconds; VM removed, children reaped, production unchanged.
- `publish-trust-04-candidate.json`: DC-098 passed, fixture elapsed 2.983538916974794 seconds, runtime cleanup true.
- Both record fixture hash `c874fb0001f69def78cd74ba6e27b126a5a2a51ae9a388789faaace940844f91`. Recomputing the composite fixture hash at commit `af48682` exactly matches. The current composite hash differs, so these are explicitly historical receipts.
- That historical fixture asserts OCI manifest `Platforms: null` by tag and digest, then Docker manifest/list platform arrays. It does not establish OCI flat-index behavior or invalid descriptor handling.
- Historical configured budget was 270 seconds; the reported fixture durations do not establish the current end-to-end 15-second budget. Nothing was rerun to upgrade that claim.

## FIX-005 checks and review

Added only two regression tests to `guest/launch-service/src/relay.rs`; product behavior is unchanged. The half-close test sends more than four relay buffers, reads host EOF, then sends reverse data. The TCP-close test uses a loopback TCP host connection and a Unix guest-side connection, closes the host, verifies all bytes and EOF, closes the guest and joins the worker. Moving relay sockets into the worker makes its return release its descriptors. This does not assert immediate cleanup while the guest legitimately retains a write half.

Receipts are retained at `/Volumes/ExternalSSD/dev_workspace/tmp/conjet-command-compat-receipts/fix-001-009-20261201/`:

- `fix005-relay.json`: half-close test, 3.033 seconds including compilation, exit 0, no timeout, process group gone.
- `fix005-host-tcp-close.json`: TCP full-close test, 1.293 seconds including compilation, exit 0, no timeout, process group gone.
- `fix005-host-close.json`: preserved failed preliminary Unix-host fixture, 1.485 seconds, exit 101. Data/EOF and worker join completed, but unwrapping the worker result encountered `ENOTCONN` on shutdown of an already-disconnected Unix socket. Replaced that host fixture with TCP to match the actual host-gateway transport; no product error was suppressed.

Each invocation starts a monotonic deadline before spawning Cargo, kills its process group at 13 seconds if needed, reserves the remainder for reaping, and verifies the process group is gone. No timeout occurred. Existing external Cargo cache was reused. Scratch directory was removed after retaining receipts. No screenshot target exists for these socket-level tests; container/UI E2E is not claimed.

## FIX-009 evidence applicability

`docs/qa/jetstream-backing-2026-09-11/` contains `hvf-regressions.log` (two entitled tests passed in 0.10 seconds), `rust-tests.log` (partial original-backing regression passed), `regression-before-fix.log` (counterfactual retained 512 nonreusable pages), `results.json` (workload canaries and source hashes), and `cleanup.json` (QA VMM exited and temporary root removed). The README records continued guest execution, demand-zero reuse, live canaries and workload data persistence.

The recorded `macos_memory.rs` and Docker-memory-runner hashes still match current source. The recorded `memory.rs` matches commit `fe3820c`; current source adds bounded retry of retained-page discard and adjusts the rollback test while retaining verification-before-replacement and ownership gates. `hvf/boot.rs` has changed for Native runtime integration. Thus these receipts prove the established backing-release mechanism, not a fresh current-package integration pass. Clean reusable backing can remain physically resident until macOS reuses it. A lower guest target or cumulative decommit counter alone is not the evidence used here. No new long-duration acceptance was claimed.

## Final validation

`rustfmt --check --edition 2024 guest/launch-service/src/relay.rs` passed. `cargo clippy -p conjet-launch-service --lib --tests --no-deps` passed using the external target directory, with pre-existing deprecation/dead-code/style warnings. The two focused tests compile the changed test module and each passed within the enforced deadline. No broad suite was run. Diff review found only socket-level test additions; production relay, memory, authentication and network behavior are unchanged.

## Continuation audit: native runner correction

The initial blanket claim that the native cold launcher cannot enforce the deadline was incorrect. `native_cold.qualify` starts its monotonic deadline before package setup, reserves four seconds for teardown, and verifies owned-session/process cleanup. `native-fresh-buildx.py` uses it for explicitly admitted `NATIVE_CASES`; unsupported profiles take the generic deferral route. The existing native admission set excludes the requested overlay, raw-watch, host-first-EOF and 17-target scenarios. Their absence from that set is not proof that a scoped fixture cannot fit. FIX-005 runtime fixture integration is the next independent action; no unchanged tests were rerun during this audit.

The worktree still has the preserved unrelated dirty files. A fresh process inventory found no Conjet daemon, app or Jetstream runtime. No peer/account/VPN prerequisites were supplied. This continuation changed the next action and corrects the earlier blocker assessment rather than claiming qualification.

## FIX-005 bounded runtime completion

`benchmarks/compatibility/cases/test_host_first_eof.py` is admitted as the single FIX-005 native image case. It starts a unique loopback HTTP origin, consumes the request, sends 33,792 unique payload bytes without Content-Length or chunk framing, and closes first. Guest BusyBox wget must observe network EOF to finish. The fixture verifies exact bytes, checks the authenticated VMM owns no TCP descriptor to that unique port, and verifies the container remains running before removing it. The server thread is joined. Combined with the existing reverse-half-close unit evidence and socket ownership in `forward`, this reproduces the requested boundary without finding retained resources. No product code changed.

The existing `platform-delete-final-49/Conjet.app` package was used; its host relay implementation is unchanged by this batch. The final receipt retains executable/kernel/guest hashes and fixture identity. `fix005-native-eof-final.json` passed in 3.983 seconds including setup and verified teardown, below the 15-second deadline. It reports children reaped, isolated processes gone, scratch removed, production unchanged, guest cleanup complete, and zero reclaim failures. Dynamic memory remained enabled. This API/socket scenario has no meaningful visual screenshot surface; the structured E2E receipt is the evidence.

Attempts are retained: `fix005-native-eof-01.json` failed because ordinary nc duplex mode awaited local stdin (not sufficient proof of lost network EOF); `fix005-native-eof-02.json` rejected nc exec mode, unavailable in this BusyBox build. Both cleaned up within their deadlines. The close-delimited HTTP fixture passed in `fix005-native-eof-03.json` (4.022 seconds); a final run after narrowing server exception handling passed with the final fixture hash. No full sweep was run. Ruff passes for the new fixture; checking the existing native runner additionally reports pre-existing import-order and broad-exception diagnostics, which this one-line admission change does not modify.

## FIX-008 bounded attempt

`fix008-native-seventeen-01.json` retains the unsuccessful 17-target attempt against the same isolated package. Each Compose service had its own scratch Dockerfile, unique marker and local export directory. `docker buildx bake --builder default --file compose.yaml` submitted all 17 targets together. This exercises Compose-file targets through Bake, not a completed `docker compose build` qualification. Local exports avoid the separate 16-image store capacity; no image-limit change was made.

The CLI work allowance expired after roughly 7.225 seconds. The receipt marks the case timed out and incomplete; no output verification or connection-draining result is available. Case inventory still contained the runtime-owned BuildKit worker/image before daemon teardown, so fixture cleanup was not claimed passed. The enclosing native runner completed guest shutdown and removed the runtime in 11.962 seconds: runtime cleanup true, children reaped, isolated processes gone, scratch removed, production unchanged, zero reclaim failures. A follow-up scoped process audit is in `fix008-cleanup-audit.json`.

The exact exploratory fixture and admitted matrix/runner snapshot are preserved in `fix008-fixture/` alongside the receipt. Its temporary admission was removed from the normal matrix; no shortened assertion or passing result replaced it. Ruff passed for the fixture before execution. No repeat or general harness optimization was attempted. `GatewayLease::drop` decrements shared active connections, and `Gateway::expire` checks zero connections plus three seconds idle; source inspection alone cannot establish the requested concurrency contract.

## Authorized continuation and FIX-002 completion

The user explicitly resumed work and allowed 60 seconds only for FIX-008, including setup/retries/cleanup. `get_goal` still reported saved status `blocked`; no goal storage was changed. Missing fixture work is now explicitly implementation work, not an external blocker. Closed FIX-001/FIX-005/FIX-009 dispositions remain preserved.

FIX-002 uses the existing private three-member overlay fabric inside one VM, not a new Swarm topology. Initial fixture setup exposed the existing AutoRemove requirement and absence of generated names with explicit overlay aliases; those receipts are preserved. `fix002-overlay-before-03.json` reproduces the exact `400 overlay endpoint rename is unsupported` after successful alias-based traffic, with cleanup verified in 4.107 seconds.

The fix removes both explicit rejections only after extending the guest transaction to shared overlay zones. All local tables are validated and held locked, then distinct overlay zones are locked in stable order and all expected names/conflicts validated before any zone is updated. Existing shared service aliases remain shared. Generated names cannot capture another endpoint. Infallible local updates follow the shared-zone commit; the existing host acknowledgment and metadata rollback remain intact. The pure DNS state was extracted from the Linux-only module to permit actual host unit execution of the same implementation. Overlay generated names now accompany explicit aliases as they already do on custom bridges.

`fix002-zone-unit-02.json` records three actual DNS tests passing in 2.161 seconds including compilation; the initial command selected zero Linux-gated tests and is not counted. `fix002-host-network-unit.json` records all ten focused network tests passing in 4.711 seconds. The guest cross-release build and host release build succeeded. The initial cross-build used Homebrew rustc without its target; selecting the already-installed Rust toolchain fixed the build without an installation.

`fix002-overlay-after.json` passed in 4.811 seconds on a temporary app copy containing both candidate binaries: old and new generated names behave correctly, explicit alias traffic survives, address and process PID remain unchanged, the process continues serving, and a name conflict leaves the renamed endpoint intact. Runtime cleanup, scratch removal and production unchanged are true. No UI surface exists for this API/DNS transaction; structured socket-backed E2E evidence is retained. Dynamic-memory source is unchanged. Earlier statements in this document that no product code changed describe the earlier FIX-005-only stage, not this fix.

FIX-002 formatting, Ruff and guest-library Clippy completed successfully (warnings retained). Host Clippy is blocked by 12 pre-existing `enum_clike_unportable_variant` errors in `jetstream/src/devices/psci.rs` and one raw-pointer lint error in `jetstream/src/hvf/ffi.rs`, both files verified byte-identical to HEAD. Those unrelated lints were not disabled or edited. Host compilation and focused tests passed as recorded above.

## FIX-003 local implementation

The synthetic pre-change admission reproduction passed in 3.230 seconds, confirming the private-origin rejection. Login now accepts exact Docker Hub aliases, uses Basic credentials only at the fixed HTTPS auth.docker.io issuer, and verifies the resulting bearer token at registry-1.docker.io. Authenticated pulls request repository-scoped tokens. Public-source enablement remains required; private-registry routing is unchanged. Device/refresh-token login is not newly supported. The exchange disables redirects, ambient curl configuration and proxies, bounds responses and elapsed time, passes authorization through stdin rather than argv, and returns generic errors without response bodies or secrets.

`fix003-route-02.json` records the success/401/transport-error/origin/disabled-source routing test passing in 2.302 seconds. `fix003-public.json` records seven public-registry tests passing in 0.113 seconds, including authority, redirects, status and token validation. `fix003-auth.json` records six existing private-auth tests passing in 0.071 seconds. All process groups were reaped. The first route test failed because the test opened an already-owned store; the corrected fixture drops that store before testing disabled access. It is retained as `fix003-route.json`. No account secrets were read or sent. These are local synthetic checks, not live Docker Hub qualification. No meaningful screenshot surface exists for this protocol change.

## FIX-006 raw-watch reproduction

`fix006-before-04.json` records the actual failure in 5.888 seconds, including successful runtime cleanup, removed scratch and unchanged production. The standalone ARM64 Rust probe registers both a file and parent watch, signals readiness, then waits for the Mac to rename a temporary file over the watched path. Old-file events are zero; the parent control mask is 298 (guest-generated access/write events, not proof of host rename delivery). The fixture preserves the explicit reattach and subsequent-write assertions; they are not reached after the old-watch failure. This is a confirmed implementation gap, not an external prerequisite or a passing directory-watch substitute.

Earlier setup attempts are retained: unsigned C-char type mismatch on ARM64 (`before-01`), bounded staging rejection for the probe binary (`before-02`), and the intentional noexec bind mount (`before-03`). The final probe is built inside the case deadline, stages the small data file, and copies its executable from the native bind into container /tmp before running. This fixture currently targets the native lane; it does not claim Docker reference qualification. Ruff passes. There is no UI screenshot surface.

The host bind server currently responds only to FUSE requests and has no host event source. The guest relay accepts only correlated replies and a stop frame. Further implementation must add a bounded host-event path plus guest inode notifications without synthesizing content writes or weakening noexec. Linux 6.12's FUSE inode invalidation clears cache state rather than emitting IN_MODIFY; cache invalidation alone cannot satisfy the second assertion. Relevant primary source: https://raw.githubusercontent.com/torvalds/linux/v6.12/fs/fuse/inode.c (`fuse_reverse_inval_inode`). No speculative kernel ABI change is included in this regression-fixture commit; implementation remains open while the independently ready FIX-008 runs.

## FIX-008 completed under the 60-second exception

The native launcher applies 60 seconds only to FIX-008, measured from before setup through cleanup; other profiles remain at 15 seconds. The fixture owns one 17-target Compose-file Bake invocation using the default Docker driver, distinct scratch contexts/markers and local outputs. No image-store limit was changed and no cold image download was introduced. Cleanup waits for the default worker's normal idle expiry, removes only this private engine's newly created cache volume/pinned worker image, and verifies the original inventory.

`fix008-sixty-01.json` reproduced HTTP 503 from the eight-connection gateway cap in 21.008 seconds. Increasing the finite connection capacity exposed a second failure, status streams waiting for jobs that could not register under the 16-stream cap. `fix008-status-before.json` reproduces that starvation with an in-process gRPC worker in 4.842 seconds. The final capacity derives from the requested 17-target contract: 34 target/session transports, 51 control streams for concurrent status/Solve/frontend work, and 42 native handlers including eight ordinary API operations. Capacity remains finite; overflow is rejected and HTTP/2 retains stream backpressure. An experimental separate Solve queue was removed because it delayed job registration; its passing unit/race receipts are not evidence for the final implementation.

`fix008-transport-after.json` passes the starvation and bounded-capacity/independent-close regressions under the race detector in 3.670 seconds. The capacity regression admits 17 pairs, rejects overflow and verifies other transports remain usable after one closes. The next runtime attempt reached all targets but exposed the reverse session's rejection of local export (`fix008-sixty-04.json`). Explicit single-local-export solves now route filesystem packets to their original advertised client session and selected exporter ID. Default Docker image loads still use the bounded archive sink; conflicting exports on one session are rejected. No host path is accepted from the worker by this forwarding layer.

`fix008-local-export.json` passes local/context/archive transfer and default-import acknowledgment regressions with the race detector in 7.867 seconds. Existing image-import behavior remains covered. The final native `fix008-sixty-05.json` passes in **15.005446 seconds**, including startup and teardown. All 17 exported markers match their own unique inputs. Retained progress shows target05 export completed while later targets still transferred inputs, and all subsequently completed without connection draining. This is Compose-file Bake on the built-in Docker driver, not a claim that every `docker compose build` mode is qualified. The receipt includes the signed Core, guest and BuildKit bridge hashes. Guest cleanup, children reaped, scratch removal, production unchanged and zero reclaim failures all pass. No UI screenshot target exists for this CLI/protocol case.

Failed attempts `sixty-01` through `sixty-04` remain retained, each with successful runtime cleanup and below 60 seconds. No unchanged full batch was repeated: each rerun followed a diagnosed product or fixture correction. The shared image/guest store and dynamic-memory behavior were not changed.

## Earlier batch review and remaining scope

At the earlier batch checkpoint, FIX-006 remained open pending authorization for a host/guest/kernel notification extension. The user subsequently authorized that focused implementation, including an isolated Linux builder with disposable build dependencies. Production installation remains prohibited. See the resumed implementation evidence below. The watcher fixture was subsequently corrected to emit its observation once via cleanup, so a future passing reattach path can add its result without violating the harness's one-observation rule. The failing runtime receipt still identifies the prior fixture hash; the product was not changed or rerun for this bookkeeping correction.

FIX-003 still needs an already authorized account for live valid/invalid login and authenticated pull. FIX-004 still needs an independent authorized LAN peer; FIX-007 still needs configured supplemental VPN DNS and an authorized name. FIX-001/FIX-005/FIX-009 retain their closed dispositions and applicability limits. The saved goal remains blocked and was not rewritten or marked complete. Final model/effort remain unobservable. Local commits and receipts do not imply installation, release or universal Docker compatibility.

`final-cleanup-audit.json` verifies the task-owned candidate app scratch was removed and no Conjet daemon, Core, BuildKit companion or installed app process remained. Production is stopped. Source review found no dynamic-memory changes. Final `get_goal` reports `blocked`; it was not marked complete. The task/status boards were updated in place while preserving their pre-existing dirty edits. All product changes and focused regression fixtures are committed; unrelated DC-143/schema/archive/skill/graph work remains preserved.


## FIX-006 resumed implementation

The user authorized bounded host/guest transport and a minimal bundled Linux
patch, then explicitly authorized disposable build dependencies in an isolated
ExternalSSD Linux builder. The saved goal still reports `blocked`; this is
separate from authorization to continue the active turn. Model/effort remain
unobservable.

The host watches admitted regular-file descriptors with a bounded kqueue and
connection-local node IDs. Replacement invalidates the old inode before a new
lookup reply; a reattached node receives subsequent modifications. The guest
probes the kernel capability, validates unsolicited frames and forwards them
through its owned FUSE descriptor. Linux 6.12.86 receives a small private FUSE
notification handler; no global pathname injector, synthetic writes, ownership
changes, noexec relaxation or memory changes are included. Older kernels keep
their prior bind behavior. Kiri's patch was reviewed as a reference, not copied
or treated as proof that its open atomic-save issue was resolved.

Focused source evidence:

- `fix006-host-watch-unit-04.json`: seven bind/event tests pass in 4.468 seconds,
  including replacement/reattach, subsequent writes, multi-batch coalescing,
  guest-write duplicate suppression and existing ownership/read-only checks.
- `fix006-wire-unit.json`: the private notification parser rejects probes,
  root/invalid nodes, malformed kinds, reserved fields and malformed frames;
  pass in 1.478 seconds.
- `fix006-kernel-patch-test-03.json`: final exact-source application, idempotence
  and rejection checks pass in 0.067 seconds. The patch uses zero context
  because its exact input/output hashes already enforce applicability; the
  resulting source matches the built kernel. Each test invocation includes setup
  and descendant cleanup inside 15 seconds; no timeout occurred.
- Host and ARM64 musl guest release builds pass. Rustfmt, Bash syntax and
  `git diff --check` pass. `graphify update .` completed.
- `fix006-clippy.log`: Clippy is blocked by 13 existing denied
  `enum_clike_unportable_variant` diagnostics in unchanged `devices/psci.rs`.
  These are not reported as passing lint.

The exploratory `host-watch-unit-03` unreadable-file assertion failed because
lookup already required readable host files before this change. That unrelated
experiment was removed; no permission contract was widened. Other earlier
passing receipts remain retained rather than rerunning unchanged tests.

Kernel builder attempts preserve failure evidence: guest DNS fetch failure
(`02`), slow guest mirror transfers stopped with cleanup (`03`), and execution
of generated helpers rejected by the intentionally noexec volume (`04`). The
next build (`05`) uses signed Alpine packages and kernel.org inputs downloaded
on the host, the existing project kernel script/configuration, executable
container scratch, and a task-owned output volume. No production or host
toolchain installation was used.

The offline native build completed successfully: `fix006-kernel-build-05/`
retains the kernel Image, build manifest, resolved configuration, dependency
versions/input hashes, toolchain details and cleanup receipt. Clang 20.1.8 and
GNU Make 4.4.1 compiled the existing Docker profile and both Conjet patches.
Image SHA-256 is
`07afcf622f6389423b6190c76ea68b217de637dd8ad08b3d5625cff16dc6d022`.
The builder's children were reaped and its scratch removed.

`fix006-after-01.json` is the booted-kernel proof: **5.133907 seconds** including
package setup, boot, watcher compilation, observations and teardown. Old-file
mask **33792 (`0x8400`, IN_DELETE_SELF | IN_IGNORED)** replaces the previous zero.
Explicit reattachment receives IN_MODIFY and reads `third`. Parent-watch events
are only a control and do not determine the pass. Guest cleanup, child reaping,
owned scratch removal and production-unchanged checks pass; no timeout.
Free-page reporting remains active and reclaim failures are zero. This is
focused native qualification, not a new Docker-reference or full-matrix sweep.
No meaningful UI screenshot target exists for the inode/transport change.

The reviewed source fix is complete and locally qualified with its built kernel.
It was not installed or released; the existing production kernel asset pin is
unchanged. A future authorized package build must include the patched kernel
together with the host and guest binaries to provide this capability.

`fix006-cleanup-audit.json` verifies no production Conjet processes remain.
The candidate app, downloaded build inputs, patch scratch and temporary builder
script were removed after preserving receipts and the built kernel. All builder
VM scratch roots are gone. The task/status boards were updated in place without
staging their pre-existing unrelated edits. Final saved goal status remains
`blocked` for the unfinished finite batch; FIX-006 is now closed. FIX-003 live
account verification and FIX-004/007 peer/VPN prerequisites remain pending.


## PSCI / HVF Clippy blocker follow-up

The historical Clippy failures above are now resolved in the worktree. PSCI
function IDs use `#[repr(u32)]`; `Vm::map_memory` now exposes its unsafe backing
memory contract on both platform implementations, with explicit unsafe calls at
all seven mapping sites. No lint allowances or VM behavior changes were added.

`cargo clippy --workspace --all-targets` passed (existing warnings remain).
`cargo fmt --all --check` and `git diff --check` passed. All seven `device_models`
tests passed in 0.541 seconds including runner cleanup, under the 15-second cap;
no descendants remained. Evidence is in the existing FIX-001–009 receipt directory:
`psci-clippy-fixed.log`, `psci-test-build.jsonl`, `psci-device-model-tests.log`, and
`psci-device-model-tests.json`. These are source/compile checks, not a new entitled
HVF runtime qualification. No production runtime, package or installation changed.
There is no meaningful UI screenshot surface for this Rust type/FFI correction.


## FIX-007 live VPN reproduction

The user authorized portal.codechum.com. OpenVPN routing is active through utun6;
macOS system resolution and a direct query to VPN DNS 172.16.200.254 return
10.11.11.104. The direct public resolver control timed out (inconclusive).
A new opt-in `test_vpn_dns.py` fixture accepts the authorized hostname and expected
address via environment variables, checks the host result, and tests private,
public and negative answers inside an isolated bridge container. Its cold lane
retains the 15-second setup-to-cleanup cap and seeds the existing offline Alpine.

`fix007-vpn-native-01.json` records the reproduced failure: container DNS
127.0.0.11 returned NXDOMAIN for the private hostname. The public and negative
container assertions were not reached. Total elapsed time was 5.190 seconds;
cleanup, child reaping, scratch removal and unchanged production all passed.
Host evidence: `fix007-portal-host-dns.json`. The full native receipt captures
package hashes; this is not a new build or release qualification. No resolver
configuration was modified. FIX-007 remains open with a confirmed defect.


## FIX-007 resolution while OpenVPN is connected

Root cause: the workload resolver answered every local-name miss with NXDOMAIN;
it never consulted the host DNS path. Routed workloads now forward only misses
through the supervisor's virtual DNS socket to the existing conjet-network
helper. That helper uses the macOS system resolver (CGO), so the VPN-selected
resolver is respected without a public-DNS fallback or a hardcoded VPN address.
The supervisor uses reserved virtual address 172.31.64.253; no external route is
added to a container. Local aliases remain authoritative, and internal-only
network attachments cannot forward external queries. Lookup permission is checked
against current network membership, rather than captured at container creation.

Forwarding is bounded by 500 ms socket timeouts, uses a new connected socket for
each request, validates the transaction and question, and converts transport or
invalid-reply failures to SERVFAIL rather than fabricated NXDOMAIN. Eight focused
DNS tests passed in 0.517 seconds including cleanup; Linux ARM64 release compilation,
guest-library Clippy (existing warnings retained), rustfmt and diff checks passed.

`fix007-vpn-native-03.json` passes the private hostname (10.11.11.104), public npm
registry resolution and negative NXDOMAIN checks in 4.279 seconds including setup
and cleanup. Children were reaped, scratch removed, and production fingerprints
matched. `fix007-vpn-native-02.json` retains an intermediate test bookkeeping error
after private DNS succeeded; the fixture now records its observation once during
cleanup. The original failing receipt remains preserved. No assertions were weakened.

Scope: live OpenVPN IPv4 DNS resolution through a default bridge, with the rebuilt
guest in a disposable staged app. No new installed/signed release, BuildKit RUN,
VPN reconnect transition, supplemental-domain routing, TCP DNS, or IPv6 DNS
qualification is claimed. Upstream helper AAAA handling and broader DNS transport
coverage remain outside this focused fix. No UI surface changed; machine-readable
runtime receipts are the relevant evidence. Disposable staging was removed.
