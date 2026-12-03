# PR55 release comparison protocol

[Completed three-pair results and raw receipts](up-results.md): six cases passed, zero failures,
all scoped runtime cleanup and production checks passed. Results await release review.

Status: the user stopped the full matrix and build tests. They are **deferred,
not passed**. Current work is only the prebuilt ChumMem Compose-up comparison.
Merge/publication wait for its results review, independent GitHub approval and
green head CI. Release-scoped peak acceptance and historical EOF uncertainty stay
unchanged.

Predeclared plan: three serial pairs in Native/Kiri, Kiri/Native, Native/Kiri order.
Each fresh isolated engine has two CPUs/4,096 MiB, one first up with empty disposable
volumes after image import, then one warm up with the same engine/cache and retained
initialized volumes. `down` between samples preserves volumes. Host page cache is
uncontrolled and never globally flushed. Time `compose up -d --no-build --pull never`
completion without `--wait`; verify declared health, `SELECT 1`, API/web HTTP and
read-only migration bytes separately. Image import is separately reported setup.
Each case has 180 seconds total, including setup and verified cleanup. These small
samples support descriptive comparisons, not a full-suite performance claim.

The prebuilt archive is reconstructed from 34 SHA-verified existing blobs; no build
or pull is needed. Archive SHA-256 is
`569cf040ff26764d095a484cb1f1e913097ebfcdc9a8eb38d7703a333fcdce35`.
Verify identical archive bytes and each service tag's config ID on both engines.
The optional `startup-prebuilt` mode accepts this explicit provenance while the
original build-gated startup mode retains its qualified-build requirement.

Runtime source is `e2c9f8f0e37b3b878bc52e9df77d49e35ad8c0dd`, locally staged as
3.2.0 with its freshly compiled guest and ad-hoc signatures for isolated QA.
This is not a qualified Developer ID release candidate. The required candidate
must later come from the exact reviewed merged main revision.

## Earlier full comparison — deferred, not passed

Reuse `benchmarks/scenarios/docker-comparison-v1.json` unchanged (SHA-256
`2c0875bcd984e256ba25717455ed50360bc7902ed1aa4f7e42794e5279048f68`).
The plan is 91 pairs: one pilot, twelve lifecycle groups with five sessions each,
and six extended suites with five sessions each. Preserve 2,000 lifecycle samples
and ten warmups per session; all other counts and workloads remain in the manifest.
Follow its alternating engine order serially. No historical timings substitute
for this run. Native uses the optimized Native OCI backend, not legacy baseline.
Both use two CPUs and 2,048 MiB. Both perform the same untimed kernel probe before
checking running resources. Native additionally uses the existing untimed lifecycle
completion witness. Kiri is pinned 0.2.2; CLI/plugins match the manifest hashes.
The installed Compose differs, so use the retained verified frozen binary instead.

User-authorized total deadlines are 600 seconds per build case/engine and 180
seconds for each other case/engine, including setup and cleanup. Reserve twenty
seconds for cleanup. Do not reduce counts or chain windows. Record incomplete
cases and halt if owned cleanup or unchanged-production verification fails.
The wrapper retains exited process leaders with `waitid(WNOWAIT)` until their
process groups are terminated, avoiding signals to recycled PIDs. These checks
are common to both engines and may contribute to CLI elapsed times.

Use private ExternalSSD homes/configs, explicit endpoints and disposable disks;
no global context change, installation or production restart. Bind fixtures are
approved only in the isolated Native profile. Resource samples cover the owned
engine tree during suite setup/workload/cleanup, excluding launcher bootstrap.
Retain sampled RSS, physical footprint, CPU, missing-sample counts and raw data;
never interpret RSS alone as physical footprint. Sample storage is bounded at
2,048 observations, sufficient for the authorized windows at 0.5-second intervals.

The separate real ChumMem comparison must retain its Compose configuration and
mount semantics with disposable volumes, a read-only source project and staged
ExternalSSD build contexts. Use two CPUs/4,096 MiB for that stack on both engines.
Report cold/cached builds, same-image import, create, up-to-healthy, HTTP/DB readiness,
warm restarts and cleanup separately. Release remains held until those results
are reviewed too.

## Runner admission evidence

The first Native pilot stopped before samples because removable host mounts were
not enabled in its private profile. The first Kiri pilot stopped before samples
because the capacity check preceded VM startup. Both cleaned up and left production
unchanged. These attempts are retained; neither is a performance result.
Subsequent Native and Kiri pilots passed all twelve groups at 20 samples plus ten
warmups and all pilot probes. Their elapsed totals were 64.550 and 45.308 seconds;
these are runner admission observations, not the full-suite comparison.

Focused cancellation checks cover setup expiry, live-child termination and a
background child surviving its shell leader. They passed in 2.184 seconds with
verified process cleanup. Ruff and `git diff --check` passed. No user-visible app
surface changed in this benchmark harness; screenshots would not verify its
process ownership or timing semantics.

## First full attempt: cancellation defect, retained incomplete

The initial full attempt passed its pilot pair, then the first Native
`alpine-true/none/api` lifecycle case stopped after 1,822 of 2,000 samples
(ten warmups). Total parent-observed duration was 180.330 seconds, violating the
180-second budget. Its final cleanup/production receipt was interrupted and the
orchestrator halted. Recovery verified no owned processes, sockets or temporary
runtime directory remained. That recovery does not retroactively establish
`production_unchanged` for this failed case. All raw receipts and partial samples
remain under `checks/full-attempt1/`; none qualify the lifecycle contract.

Cause: the work deadline raised `TimeoutError`, an `OSError` subtype that the
frozen lifecycle sample handler catches. The handler could continue consuming
its cleanup reserve. Work cancellation now uses the existing `CleanupDeadline`
(`KeyboardInterrupt` subtype), bypassing ordinary per-sample error handlers.
A regression checks that an `OSError` handler cannot swallow cancellation.
The focused cancellation checks pass in 3.229 seconds. One second of the
approved total is reserved for interpreter setup; parent-observed elapsed time
still determines budget violations. The next full attempt uses a separately
frozen harness and retains the original sample counts.

## Real ChumMem protocol

`checks/chum-pins.json` freezes the actual project's source snapshot and ARM64
Rust, Debian, Node, PostgreSQL and Dockerfile frontend digests. The source project
remains read-only. Only base/syntax references are pinned in the disposable copied
Dockerfiles; Compose settings and migration mount semantics remain unchanged.
Run five alternating pairs. Each build case requests one cold and one unchanged
cached build, then exports four service images within the single 600-second
budget. Each startup case requests one cold startup and five warm restarts in a
single 180-second budget. A timeout leaves that case incomplete; counts do not
shrink. Both engines use two CPUs and 4,096 MiB.

Startup must use an archive from a successful isolated build and cleanup receipt,
with the same source and pinned bases. Verify identical archive bytes and each
service tag's image config ID. Record import, create, up-to-healthy, HTTP readiness,
actual `SELECT 1`, warm restart and cleanup separately. Warm restarts must preserve
container IDs and advance each start timestamp; recreation or a no-op cannot pass.
Verify the read-only migration mount and file digest. HTTP readiness ignores host
proxy configuration. No old timing or successful image build is substituted for
the requested new measurements.

## User-directed build cancellation

The first isolated Native ChumMem build was canceled at the user's direction.
Total time was 69.089 seconds. Intermediate Compose cleanup found builder
resources still present, so the measurement remains failed. Subsequent daemon
teardown reported complete guest cleanup and zero reclaim failures; runtime
cleanup and unchanged-production checks passed, and no owned process remained.
No cached-build or startup result is inferred from this canceled attempt.

## Final local cleanup and asset inventory

[Cleanup receipt](checks/up/cleanup-and-assets.json): the task's staging app,
Swift/Rust build trees, copied clients, reconstructed archive and staged project
copies were removed after retaining evidence. Native assets still matched all
pre-run hashes. Kiri's executable matched the predeclared pin; its guest asset
hashes are explicitly a post-run inventory, not a retroactive pre-run assertion.
All six benchmark cases had already verified runtime teardown and production
preservation. The shared worktree and unrelated user changes were preserved.
