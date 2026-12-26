<img src="docs/assets/Conjet.png" width="150">

**Super Sonic Speed containers for macOS developers.**

Conjet is an open-source, Docker-friendly container runtime for macOS. It is
designed to make local container development feel fast, simple, and natural.

Use Conjet when you want a lightweight macOS container workflow with quick
startup, responsive project loops, Compose support, and clean command-line
tools.

---

## Features

- Fast macOS container runtime
- Docker-compatible developer workflow
- Compose support for local projects
- Secure localhost Docker TCP/UDP port publishing
- Simple profiles for separate workspaces
- Project sync commands for local development
- Smart storage behavior for dependency and build-heavy projects
- Benchmark tooling for comparing Conjet, ReferenceRuntime, and Colima
- Energy benchmark path when macOS power metrics are available
- User-selectable energy modes: `performance`, `balanced`, and `eco`

Kubernetes is not supported yet. It is planned for a later iteration.

---

## Install

### Homebrew

```sh
brew tap omega13-engr/conjet https://github.com/omega13-engr/conjet.git
brew trust omega13-engr/conjet
brew install conjet
```

### From Source

```sh
git clone https://github.com/omega13-engr/conjet.git
cd conjet
swift build
swift test
```

Run the CLI from source:

```sh
swift run conjet --help
```

---

## Quick Start

Check your setup:

```sh
conjet doctor
```

Start Conjet:

```sh
conjet start
```

Fresh profiles from the Apple Silicon app or DMG use Native Docker.
Existing profiles continue to use their configured engine. Native Docker
runs ARM64 directly and translates Linux AMD64 processes with QEMU on
demand. A separate QEMU profile can also boot an x86_64 Linux kernel.
Neither mode needs Rosetta. See [x86_64 setup and limits](docs/x86_64.md).
[Native Docker scope and rollback](docs/release.md#native-docker-default)

To set resources for a stopped profile, use the CLI or the app's Profiles view.

```sh
conjet start --cpu 4 --memory 16G
```

Conjet checks CPU count and physical RAM against the current Mac and its
hypervisor before saving changes. Memory is a ceiling. Core grows and
reclaims memory with demand. Leave headroom for macOS and other apps.

Native Docker checks how much memory Linux can spare at idle and limits
the memory balloon to 2 GiB. This bounds how much RAM Conjet must return
to Linux before starting a build. Linux also reports free pages across the
entire VM so macOS can reclaim memory beyond that limit.

Native Docker starts with a 16 GiB sparse disk. Use `--disk 32G` to grow
it. The maximum is the total size of the volume holding the profile.
Actual writes still need free space. Conjet preserves existing data and
rejects requests to shrink the disk. For an active profile, use
`conjet restart` with the same options to apply changes.

On APFS volumes with 4 KiB blocks, Native Docker keeps full blocks of
zeroes sparse. When an idle BuildKit worker exits and no other workloads
are active, Linux reports large free ranges so macOS can reclaim their
storage. Conjet also checks for free space during a clean shutdown.
Reclamation preserves the disk capacity, named volumes, images, and build
cache. It cannot free space occupied by files still in use inside the VM.

Check status:

```sh
conjet status
```

Restart the runtime:

```sh
conjet restart
```

Restart prunes runtime cache before shutdown when Conjet Core is already running.

Use the app or Homebrew to update bundled Native Docker assets. For an
appliance profile, update its separate Conjet Core image with:

```sh
conjet update
```

Run a container:

```sh
conjet run docker.io/library/alpine@sha256:e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e /bin/echo 'Hello from Conjet'
```

Use Compose:

```sh
conjet compose up
```

Repair stale Docker metadata:

```sh
conjet docker repair --project my-compose-project
conjet docker repair --project my-compose-project --apply --restart
```

Use this when Docker lists stopped Compose containers but `inspect`, `rm`, or
`compose up` fails with `No such container`. The repair command defaults to a
dry run, verifies containerd has no matching object or task, and backs up stale
metadata before removal.

Inspect published ports:

```sh
conjet port list
conjet port diagnose 3000/tcp
conjet network status
```

Conjet publishes Docker ports to localhost by default. Use `conjet port list`
and `conjet port diagnose` when you need to inspect a local service.

Open a shell:

```sh
conjet shell
```

Stop Conjet:

```sh
conjet stop
```

See all commands:

```sh
conjet --help
```

---

## Profiles

The CLI and the app share the active profile. Selecting a profile leaves
existing VMs running and does not start the selected VM.

Run Docker Compose from your project root to [mount project files on
demand](docs/shared-folders.md#automatic-project-mounts) on ARM64 or AMD64.
You can add eligible bind mounts while the VM is running.

```sh
conjet profile use work
conjet status
conjet profile use default
```

`--profile` takes precedence over `CONJET_PROFILE`, which takes precedence over
the saved selection.

```sh
conjet --profile work start
conjet --profile work status
conjet --profile work stop
```

Set `CONJET_HOME` to keep all profiles under a specific root. The `default`
profile uses that directory directly. Named profiles use
`$CONJET_HOME/profiles/<name>`. Switching profiles keeps the configured root
and ignores selections saved for a different root.

```sh
export CONJET_HOME=/path/to/conjet-home
```

---

## Project Workflow

Initialize a project:

```sh
conjet project init .
```

Attach it to Conjet:

```sh
conjet project attach .
```

Push source into the Conjet workspace:

```sh
conjet sync push .
```

Watch for changes:

```sh
conjet sync watch .
```

Run a command in the project:

```sh
conjet project run --path . node:22-alpine npm install
```

Export generated output:

```sh
conjet sync export dist --to ./exported --path .
```

---

## Build

```sh
swift build
swift test
```

Release build:

```sh
swift build -c release
```

---

## AI Agent Workflows

Project-local Claude Code and Codex CLI agents and skills live in this repo for
release, runtime debugging, and macOS packaging work. See
[`docs/ai-agents-and-skills.md`](docs/ai-agents-and-skills.md).

---

## Releases

Conjet and Conjet Core images are released separately:

- `conjet-vX.Y.Z` for the CLI and daemon
- `conjet-core-vX.Y.Z` for the VM image

Both release lanes use semantic versioning.

---

## Benchmarks

Conjet includes a separate benchmark package for local comparisons.

The benchmark runner can compare:

- Conjet
- ReferenceRuntime
- Colima

It reports timing, failures, topology labels, and energy data when power
measurement is available. The benchmark output is comparison data, not a global
performance claim.

Current benchmark positioning: Conjet can be described as faster than ReferenceRuntime
on the measured warm, cold/no-cache, topology, and most cross-language local
Docker workflow gates. Conjet has shown very low idle power in directional
measurements, but active energy optimization is still ongoing.

Build the benchmark package:

```sh
swift build --package-path benchmarks
```

Run benchmark tests:

```sh
swift test --package-path benchmarks
```

Run the local comparison:

```sh
swift run --package-path benchmarks conjet-bench run \
  --contexts conjet,reference-runtime,colima \
  --samples 10 \
  --output-dir benchmarks/reports/run-all-local
```

Run only the energy benchmark:

```sh
swift run --package-path benchmarks conjet-bench energy-gate \
  --contexts conjet,reference-runtime,colima \
  --workloads idle,container-start-loop,hot-reload-loop,compose-loop,npm-install,pnpm-install,cargo-build \
  --samples 10 \
  --require-power \
  --output-dir benchmarks/reports/energy-gate-local
```

Energy measurements may require `sudo` because macOS power metrics are
privileged.

Energy modes are selected on start:

```sh
conjet start --energy-mode balanced
conjet start --energy-mode performance
conjet start --energy-mode eco
```

`balanced` is the default. `performance` preserves the most aggressive latency
posture, while `eco` backs off background reconciliation and persistence and
can cap VM CPU allocation.

Run only the networking benchmark:

```sh
swift run --package-path benchmarks conjet-bench network-gate \
  --contexts conjet,reference-runtime,colima \
  --samples 10 \
  --output-dir benchmarks/reports/network-gate-local
```

---

## Status

Conjet is under active development.

Current focus:

- faster local container workflows
- better project sync behavior
- broader benchmark comparisons
- active energy optimization
- production-ready macOS developer experience

---

## License

Conjet is free and open source.
