# Expanded Docker compatibility tests

See the [plan](../../docs/engineering/docker-compatibility-matrix-plan.md) and
[task board](../../docs/engineering/docker-compatibility-task-board.md).

`matrix.json` keeps the original 88 case IDs and maps additional contracts to
Python fixtures. An executable mapping alone does not qualify a contract.
`run.py --check` validates the mapping without accessing an engine.

## Run compatibility checks together

From the repository root on Apple Silicon with ExternalSSD mounted, Homebrew
Docker, Compose and Buildx installed, and Conjet.app in Applications, run

```sh
python3 -B benchmarks/docker-compatibility.py
```

This runs compatibility checks only. Each enabled runtime case gets a fresh
private Conjet VM and Docker socket, with a default 15-second limit including cleanup.
The runner stops if cleanup or the unchanged production state cannot be verified.
The CLI phase checks command help and tries each advertised long and short
option with sample input and a deliberately unknown trailing flag against
an unused socket. Reaching that flag proves parsing only. It does not test
all option combinations or execute destructive commands.

The CLI report groups unavailable help by command family and reason. A command
that returns parent help does not count as available. The gate also checks for
missing long options and removed or reassigned short options against the frozen
inventory. See `cli.json` for the missing spellings.

The default private config links only Compose and Buildx. To include an
additional trusted local executable for a missing top-level family, repeat
`--cli-plugin /path/to/docker-scout` with `--suite cli` or `--suite all`.
The CLI executes these binaries with your user permissions. The runner links
them only into the disposable config, records their SHA-256 hashes in
`cli.json`, and applies the same help and flag checks. It does not install
plugins, substitute commands for obsolete spellings, or grant runtime credit.

Use `--suite cli` or `--suite runtime` for one phase. Repeat `--case` to run
specific runtime checks, for example `--case compose-amd64 --case DC-133`.

Use `--suite extended` to select DC-014, DC-032, DC-033, DC-034, DC-056,
DC-079, DC-081, DC-084, DC-090, DC-105 and FIX-007. With explicit approval
for extended deadlines, `--matrix-timeouts` uses each of these cases' original
matrix budgets (at most 300 seconds including setup and teardown). All other
cases retain the 15-second limit. Without the flag, the 35–150 second
observation contracts are reported as blocked. No observation is shortened.

For the extended suite on a slow connection, prepare the pinned PostgreSQL,
Redis and registry service images once. Provide a new scratch directory and
an existing pinned release baseline in ExternalSSD scratch.

```sh
assets=/Volumes/ExternalSSD/dev_workspace/tmp/conjet-extended-inputs
python3 -B benchmarks/docker-compatibility.py --suite extended --prepare-fixtures "$assets"
python3 -B benchmarks/docker-compatibility.py --suite extended --matrix-timeouts \
  --fixtures "$assets" --upgrade-baseline "$baseline"
```

Repeat the second command for an independent run. DC-090 always pulls both
images from Docker Hub into an empty engine. Each report records the selected
budget, outcome and cleanup status. A timeout or blocked case prevents a
successful suite result.

The default run includes destructive CLI checks in disposable VMs. Run just
these checks with `python3 -B benchmarks/docker-compatibility.py --suite cleanup`.
They use the verified private socket for `docker rmi`, `image rm`, and the
`container`, `network`, `volume`, `image`, `system`, `builder` and `buildx` prune
commands. The global Docker command is `docker system prune`. The checks seed
resources, verify deletion and filter behavior, repeat prune, and check that
live data survives. Both builder tests verify cache IDs using `buildx du`.

The same script can prepare reusable service images and probe binaries.
Use a new directory under ExternalSSD scratch. Preparation needs network access,
Homebrew Go and OpenJDK 25. It builds inputs only and records no test results.

```sh
assets=/Volumes/ExternalSSD/dev_workspace/tmp/conjet-compat-inputs
python3 -B benchmarks/docker-compatibility.py --prepare-fixtures "$assets"
python3 -B benchmarks/docker-compatibility.py --fixtures "$assets"
```

For a subset, supply the same repeated `--case` arguments to both commands.
The runner loads pinned dependencies into each disposable engine within its
deadline. Pull targets for cold registry tests stay cold. Without `--fixtures`,
the cases use their original service pulls and probe setup. SDKs are separate.

Use `--sdk-root PATH` or `CONJET_COMPAT_SDK_ROOT` for a private, preprovisioned
ExternalSSD scratch directory containing `classpath`, `python/bin/python`,
`node/node_modules/testcontainers`, `dc074-sdk` and `dc075/node_modules/@devcontainers/cli`.
Individual SDK environment overrides take precedence. Set `CONJET_COMPAT_TRIVY`
to a binary matching the DC-039 checksum if the installed version differs.
DC-079 accepts `--upgrade-witness FILE` from an installed upgrade rehearsal for
the same candidate. Alternatively, `--upgrade-baseline PATH` with
`--matrix-timeouts` verifies the published release files and rehearses the
upgrade and rollback on private copies within the same 300-second budget. FIX-007 needs `CONJET_VPN_TEST_HOST` and
`CONJET_VPN_TEST_ADDRESS` on a VPN-connected host.

The `stop-timeout` case exercises stop and restart with a zero-second container
timeout. Native Docker accepts integer values from 0 to 30 seconds. An explicit
command timeout takes precedence, with a 10-second default if neither is set.

The `ubuntu-metadata` check contacts Docker Hub for the pinned Ubuntu 24.04
AMD64 base and uses a cache-only Buildx output. It requires outbound network
access. The `docker-build-metadata` and `compose-build-metadata` checks each
resolve a mutable Alpine tag with `--pull` and inspect the exported image label.
Run all three using `--case ubuntu-metadata --case docker-build-metadata --case compose-build-metadata`.
Each starts with an isolated engine and needs live Docker Hub access. The
reported wall time includes VM startup and teardown. In each case receipt,
`compatibility.cases[case].buildkit_metadata_seconds` records the matching
BuildKit step's duration, or `null` when no matching completion time was printed.

Use `--case compose-shared-context` to time a cold, registry-free Compose build
with three services sharing one local directory and two Dockerfiles. The case
checks the exported image labels. Its receipt records wall time from the CLI
invocation to the first visible Dockerfile line (`first_definition_seconds`),
the web service’s line (`web_definition_seconds`), BuildKit’s per-step timings
(`definition_seconds`) and CLI time through build
completion (`build_seconds`). Overlapping steps can finish together.

The separate `compose-amd64` check uses a local executable to exercise
emulated RUN and image export without downloading the application dependencies.
Use `--case DC-089` for concurrent detached PTYs, stdin EOF and stream separation,
`--case DC-071` for scale and recreation with an init process, and
`--case FIX-008` for a single 17-target Compose Bake invocation. The Bake case
requires all outputs and the normal idle cleanup to finish inside the same
15-second deadline.

Use `--app` to test a staged bundle under `/Volumes/ExternalSSD/dev_workspace/tmp`.
Some fixtures require the frozen Docker 29.10.1 client. If Homebrew differs,
the runner searches existing `conjet-speedup-evidence/*/*/clients-29.10.1/docker`
files in that scratch directory. Use `--matrix-docker PATH` for an explicit copy
there. Overrides must match the pinned SHA-256. CLI discovery and smoke tests
use the installed clients.

The printed report directory contains `summary.json`, individual runtime
receipts and, for the CLI phase, `cli.json`. Missing prerequisites and required
observations longer than 15 seconds (DC-032, DC-033, DC-056 and DC-105) are
reported as `blocked` with the reason. They receive no passing credit.
Exit 0 means the selected checks passed, 1 indicates failure, interruption
or timeout, and 2 indicates incomplete coverage or invalid arguments.

## Reference comparisons

The current policy allows 15 seconds per case per engine, including VM
setup and verified teardown. For a cold comparison, select one ID shared
by `NATIVE_CASES` in `native_cold.py` and `REFERENCE_CASES` in
`reference_cold.py`, with the default two vCPUs and 2 GiB. The reference
launcher needs both prepared disks. Receipts record total and fixture-only
timings, runtime cleanup and production state.
Historical comparisons retain their original budgets and fixture hashes.

Build the two reference disks offline from the pinned Debian cloud disk
and Docker 29.10.1 archive. The boot builder verifies the sparse raw
disk against the source. The engine builder verifies every extracted
Docker binary. Each case clones both disks into a fresh private Lima
instance, checks the boot disk identity and verifies the Docker
binaries before starting the daemon. The reference uses a Unix socket
over foreground SSH and terminates its VM and SSH processes before
crediting a pass.

```sh
PYTHONPATH=benchmarks python3 -B -m compatibility.reference_cold boot \
  "$reference_disk" "$prepared_boot_disk"
PYTHONPATH=benchmarks python3 -B -m compatibility.reference_cold engine \
  "$reference_archive" "$prepared_engine_disk"
python3 -B benchmarks/compatibility-reference.py --disk "$reference_disk" \
  --docker-archive "$reference_archive" --boot-disk "$prepared_boot_disk" \
  --engine-seed "$prepared_engine_disk" --profile DC-001 --evidence "$reference_receipt"
```

For the four volume cases, also pass `--alpine-layout` with the
qualified app's `NativeCore/BootOCI` directory. The reference
verifies its pinned manifest, config and layer bytes, loads the
archive over the private Docker socket and checks the resulting
digest before the fixture. Setup is part of the same 15-second
window. The three API cases do not load Alpine.

Run reference and candidate batches separately. The reference launcher takes
the pinned aarch64 Debian 12 cloud disk and Docker 29.10.1 Linux aarch64 archive.
The candidate launcher takes the signed app and explicit Docker, Buildx and
Compose executables. Two functional reference shards can use distinct private
Lima homes in parallel. Use `compatibility-parallel-candidate.py --lane
NAME=CASE_IDS --lane NAME=CASE_IDS` for two independent candidate shards.
It synchronizes the full production checks before either VM starts and
after both private runtimes verify cleanup. Memory pressure, published-port
replays, multi-node Swarm, upgrade, and capacity cases use solo sessions.
Use new receipt paths under ExternalSSD. Each launcher and the comparison
accept an individual case ID in the profile argument, such as `DC-001`,
for a focused runtime check.

```sh
python3 -B benchmarks/compatibility-reference.py --disk "$reference_disk" \
  --docker-archive "$reference_archive" --profile all --evidence "$reference_receipt"
python3 -B benchmarks/native-fresh-buildx.py --app "$app" --docker "$docker" \
  --buildx "$buildx" --compose "$compose" --compatibility-profile all \
  --evidence "$candidate_receipt"
python3 -B benchmarks/compatibility/run.py --profile all \
  --candidate "$candidate_receipt" --reference "$reference_receipt" --evidence "$comparison"
```

Both launchers record failed cases before stopping their own runtime. The comparison
requires the expected cases and fixture hashes, distinct live endpoint identities,
engine and kernel hashes, verified launcher cleanup and matching observations.
Each fixture uses `self.compatibility.request()` for bounded Docker API calls
and records its normalized observation with `self.compatibility.record()`.
Fixture code owns resource removal. The runner checks that container, image,
network and volume inventories return to their starting state. Cases exercising
other resources must verify those explicitly before recording observations.
Both launchers and the comparison accept a comma-separated list of distinct
case IDs such as `DC-032,DC-033,DC-034`. Every selected case keeps its own
deadline, fixture hash and cleanup result. Use the same selection in all
three commands.

Build a package ledger from comparisons in execution order. Each included
receipt is checked against the current fixture code and the exact app
artifacts. Replays retain earlier attempts. The ledger keeps every baseline
and expanded case visible and fails the gate while any case remains open.
Pass current unstarted receipts as `--deferral` arguments. The ledger
retains comparison attempts and their recorded budgets alongside the
current incomplete status. A deferral supplies no runtime credit.

```sh
python3 -B benchmarks/compatibility/qualification_ledger.py --app "$app" \
  --comparison "$first_comparison" --comparison "$replay_comparison" \
  --evidence "$ledger"
```

Document an external prerequisite with `--blocked CASE=REASON`. A blocked
annotation preserves recorded attempts and cannot override a verified pass.

The launchers also accept `--direct-egress-ip` in place of a profile. Give both
lanes the same current public IPv4 address for `example.com`. The diagnostic
runs the same pinned Alpine image on `bridge` and `none`. It records DNS
resolution and direct HTTP by address separately, with an in-container exit
marker for each observation. Its receipt does not qualify TLS or proxy behavior.

The frozen macOS command inventory records installed client hashes, the
documented command paths and discovered options. Download the Docker CLI
reference to ExternalSSD, then check for inventory drift and missing case
mappings with these independent commands.

```sh
python3 -B benchmarks/compatibility/command_inventory.py --reference-html "$cli_reference" --check
python3 -B benchmarks/compatibility/command_inventory.py --check-coverage "$coverage_receipt"
```

The mapping check reports incomplete coverage while a discovered command or
option is unmapped or blocked. Mapped rows still require matching runtime
receipts before they qualify.

Supply the optimized app and paired comparisons to add runtime status to
mapped rows. The coverage check re-verifies both launcher receipts, the
current fixture and harness hashes, and the app, engine, guest and kernel
checksums. With multiple comparisons, supply them in observation order.
When a mapped fixture fails, its rows retain a failing qualification gate.
The receipt identifies the assertion that ran and where the fixture stopped.

```sh
python3 -B benchmarks/compatibility/command_inventory.py --check-coverage "$coverage_receipt" \
  --app "$app" --comparison "$older_comparison" --comparison "$latest_comparison"
```

The protocol inventory uses the [BuildKit 0.35.1 session
declarations](https://github.com/moby/buildkit/tree/412cc86ad3c4252b82e929f9b1b1ad167376ded8/session)
and the [OCI Distribution 1.1.1 endpoint
table](https://github.com/opencontainers/distribution-spec/blob/a139cc423184af6078077b9b7ee336eddbd03f8f/spec.md#endpoints).
Download the inputs named in `protocol-sources.json` to ExternalSSD using the
recorded filenames and URLs. A checksum mismatch or an unmapped operation
leaves the inventory incomplete.

```sh
python3 -B benchmarks/compatibility/protocol_inventory.py --inputs "$protocol_inputs" --evidence "$protocol_receipt"
```

For protocol runtime coverage, pass the exact optimized `--app` and the
`--comparison` receipts in chronological order. The report distinguishes a
mapped OCI operation from one with verified matching evidence. BuildKit
session declarations remain untested until both engines identify the
version and record the protocol operation itself.

The pinned Engine and Compose schema sources are in `schema-sources.json`.
Download those files to a private scratch directory and pass that directory to
`schema_inventory.py --inputs` with a new `--evidence` path. The inventory uses
`yq` to parse the Engine YAML and fails while any discovered field lacks a planned
case or documented platform exclusion. Runtime compatibility requires a passing
fixture for each in-scope contract. Engine rows include response statuses and
headers. The receipt lists the operations that use each inline or referenced
field so shared fields can be mapped to the correct tests. These associations
do not satisfy any coverage gate by themselves.

Pass `--app` and its chronological `--comparison` receipts for runtime
coverage. Each mapped row records the result and latest receipt for its
cases. A row passes when all mapped cases pass. Engine cases default to
API 1.44. An explicit newer version requires the fixture's declared
`engine_api` and the same `engine_api_version` observation in both
verified lanes. A result only contributes to its own Engine API version.

Run with `PYTHONDONTWRITEBYTECODE=1`; keep generated artifacts on ExternalSSD.
Never run runtime fixtures against a default or production Docker endpoint.

DC-004 uses stock docker-py 7.1.0 and docker-java 3.7.1. Run both
launchers with Python from an ExternalSSD virtual environment containing
`docker==7.1.0` and Java 11 or later on `PATH`. Resolve the Java fixture's
dependencies into a scratch Maven repository with the classpath beside it.

```sh
mvn -f benchmarks/compatibility/clients/java/pom.xml \
  -Dmaven.repo.local="$sdk_root/m2" -Dmdep.outputFile="$sdk_root/classpath" \
  org.apache.maven.plugins:maven-dependency-plugin:3.9.0:build-classpath
export CONJET_COMPAT_DOCKER_JAVA_CLASSPATH="$sdk_root/classpath"
```

Each SDK receives only the authenticated lane's Unix socket and a private,
empty Docker configuration directory.

DC-005 uses Node.js with Testcontainers 12.2.2. Install it in the private
scratch directory and point the harness to that installation.

```sh
npm install --prefix "$sdk_root/node" --cache "$sdk_root/npm-cache" \
  --ignore-scripts --save-exact testcontainers@12.2.2
export CONJET_COMPAT_TESTCONTAINERS_PACKAGE="$sdk_root/node/node_modules/testcontainers/package.json"
```

The fixture limits Node socket connections to the verified lane endpoint.
The harness owns cleanup of the named containers and network.

DC-074 exercises Testcontainers for Java 2.0.2, Node 12.2.2, Python 4.13.2,
Go 0.40.0, and .NET 4.9.0. Both launchers use the same SDKs and execute
the checked-in clients under a sandbox that allows only the launcher's
private Docker Unix socket. The clients verify readiness, a real private
network request, the exec result, and SDK-owned resource removal.

Use a private directory with mode 0700 under the existing ExternalSSD SDK
root. Set `CONJET_COMPAT_TESTCONTAINERS_SDK_ROOT` to that directory.
Keep the Node installation described above in the same ExternalSSD SDK
root. Prepare the remaining dependencies with the following layout.

- Resolve `clients/dc074/pom.xml` using Maven with
  `-Dmaven.repo.local=$sdk/java-repository` and write the classpath to
  `$sdk/java/classpath`.
- Install `testcontainers==4.13.2` and `docker==7.1.0` into
  `$sdk/python` with the same Python interpreter used for the launchers.
- Resolve the checked-in Go module and checksum files with
  `GOPATH=$sdk/go-path`. The live fixture builds with the locked module
  checksums and uses only the cached dependencies.
- Extract the verified macOS arm64 .NET 8 SDK into `$sdk/dotnet`.
  Restore `clients/dc074/NetworkProbe.csproj` with the checked-in lockfile
  and `NUGET_PACKAGES=$sdk/nuget`. The fixture restores from that local
  cache and disables build servers.

DC-075 uses Dev Container CLI 0.80.3. Install the pinned client under
the same private ExternalSSD SDK root and point the harness at its
entry point.

```sh
npm install --prefix "$sdk_root/devcontainer" --ignore-scripts --save-exact @devcontainers/cli@0.80.3
export CONJET_COMPAT_DEVCONTAINER_CLI="$sdk_root/devcontainer/node_modules/@devcontainers/cli/dist/spec-node/devContainersSpecCLI.js"
```

The fixture checks the entry point digest, builds against the locally
verified arm64 base and limits the CLI to the isolated Docker socket.
It exercises build, up and exec as UID 1234 and GID 2345 and checks
that the workspace edit survives a new image and container.

### ChumMem running services

Use the actual ChumMem checkout and an optimized app with the native runtime
changes. Ports 63000, 63001 and 65432 must be free. The fixture requires the
PostgreSQL `psql` client on PATH and a new evidence path under ExternalSSD.
Source-based runtime checks also use Node for the checkout's Codex importer
and Obscura for the populated Sessions view.

```sh
python3 -B benchmarks/native-fresh-buildx.py \
  --chum-mem-project "$chum_mem_checkout" \
  --app "$app" --docker "$docker" --buildx "$buildx" --compose "$compose" \
  --cpus 4 --memory-mib 4096 --evidence "$receipt"
```

The launcher snapshots the required build context, excludes local credential
files, verifies that all four service images are absent, builds the three
application images, and pulls the database image. The Compose stack uses
fresh volumes, disposable credentials and a read-only bind of the staged
migrations. An explicit `--service-images` archive runs the preloaded-image
variant. The two runs provide different startup evidence.

When source builds and runtime checks need separate cases, use the same app,
clients, CPU count, memory and source checkout for each invocation. Use
`--chum-mem-build-service api --chum-mem-build-service worker
--export-chum-mem-images` for the shared Rust build stage, and
`--chum-mem-build-service web --export-chum-mem-images` for the web image.
Each launches a fresh engine and writes an image archive beside its receipt.

For a separate runtime case, pass both receipt paths using
`--chum-mem-service-receipt` twice. The launcher checks the source and
package hashes, archive checksums, successful cleanup, and loaded image
IDs before pulling PostgreSQL and starting the stack. Record the
end-to-end cold attempt and the separate cases independently.

The fixture exercises dashboard and API HTTP, PostgreSQL over its published
port, a session write, background processing, MCP retrieval, and Compose
recreation with retained volume data. The cold and verified source-image cases
also exercise interactive exec and run the checkout's importer on a generated
Codex JSONL file. After restarting the native VM and recreating the stack, the
fixture verifies both sessions and captures the populated Sessions view. It
removes the test stack, volumes, and runtime after collecting observations.

## Local Docker CLI audit

Run from the checkout root. Set `app` to a staged Conjet.app under
`/Volumes/ExternalSSD/dev_workspace/tmp`. Use a new report path each time.

```sh
qa_root="$(mktemp -d /Volumes/ExternalSSD/dev_workspace/tmp/cli-audit.XXXXXX)"
PYTHONPATH=benchmarks python3 -B -m compatibility.command_inventory \
  --local-audit "$qa_root/report.json" --app "$app"
```

Omit `--app` for help discovery alone. The audit reads the installed Homebrew
Docker, Buildx and Compose help with a private config and an unused socket.
It records versions, command paths, aliases, flags and coverage gaps.
The exit code stays nonzero while coverage is incomplete. Help availability
alone never earns a behavioral pass.

With `--app`, inspect the separate `smoke` results for ARM64 run options,
container lifecycle, bridge and volume persistence, and an AMD64 Compose
build with image inspection. Each uses a disposable copy of the app and
a fresh private VM with a 15-second deadline including cleanup. The offline
Compose fixture uses Homebrew LLVM and the stable Apple Silicon Rustup
toolchain to build a static Linux AMD64 executable. It checks emulation
during RUN and preservation of the output architecture. Running a standalone
AMD64 container still requires runtime emulation outside BuildKit.
