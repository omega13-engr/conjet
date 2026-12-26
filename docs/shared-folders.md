# Shared folders

## Automatic project mounts

Starting with Conjet 3.2.18, run Docker or Compose from your project root
with Profile Bind Mounts enabled (the default). On both ARM64 Native Docker
and full AMD64 QEMU, Conjet attaches eligible sources when Docker creates
the container. You can add a bind or switch projects while the VM is
running. No folder approval or profile restart is needed for these binds.

For example, this PostgreSQL mount gives the container read-only access to
the existing migrations directory.

```yaml
services:
  postgres:
    image: pgvector/pgvector:pg18
    volumes:
      - ./infra/migrations:/docker-entrypoint-initdb.d:ro
```

Run `docker compose up -d postgres` from the directory containing the
Compose file. The following checks apply.

- Conjet obtains the local Docker socket client's user and working directory
  from macOS. The directory must contain an owned `compose.yaml`, `compose.yml`,
  `docker-compose.yaml`, `docker-compose.yml`, `Dockerfile` or `.git` entry.
  Compose labels and the path passed with `-f` cannot grant access.
- Only the requested file or directory within that project is mounted.
  The project and mount source must be owned by the current user and must
  disallow group and public writes. Paths must already exist. Symlinks,
  traversal, and filesystem crossings below the project are rejected.
  Use an existing directory for read-write access or `:ro` for a single file.
- Existing explicit shares keep their permissions. An automatic parent
  mount cannot enclose a configured share. Projects under `/Volumes` still
  require Removable Mounts. Prefer narrowly scoped, read-only sources when
  running third-party projects. A directory bind includes its contents.
- Each container can request up to eight automatic sources. On AMD64,
  the proxy recognizes Mac paths under `/Users`, `/Volumes`, `/private`,
  `/tmp` and `/var/folders`. Use the physical project path. Other absolute
  paths keep their guest semantics. Named Docker volumes stay in the VM.
- Automatic mounts do not add entries to `conjet profile share list`.
  For a retained container, Conjet saves the exact source identity and mode
  with the container in the private profile. If the source is replaced,
  recreate the container from the project to authorize the new source.

Use an explicit share for sources outside the client's working directory,
for projects without a marker, or for tools that connect from another
working directory.

See the [Compose checks and timing results](qa/automatic-project-binds.md).

## Explicit shares

Both profiles accept folder approvals saved per profile. Native Docker also
recognizes its profile-owned `run/native-data/binds` directory.

```sh
conjet profile share add /absolute/project/infra/migrations --read-only
conjet profile share list --json
conjet profile share remove /absolute/project/infra/migrations
```

Use the existing `CONJET_PROFILE` selection to target another profile. Use
`--read-write` when the container needs to modify a folder. The Profiles settings
screen provides the same approvals through Add Folder, Permission, and Remove.
Saving does not restart workloads. Restart the profile when convenient to apply
the changes; the UI keeps the restart notice until they are active.

The profile TOML stores approvals as array tables:

```toml
[[shared_directories]]
path = "/absolute/project/infra/migrations"
read_only = true
```

Saving resolves symlinks and rejects missing folders, duplicate canonical paths,
the filesystem root, and inaccessible permissions. Loading retains unavailable
folders so they can be inspected and removed. Native mount roots must be owned by
the current user and not group/world writable. Descendant traversal uses directory
file descriptors, rejects symlink escapes and sibling prefixes, and does not cross
into another filesystem below an approved root. A separately approved root can
reside on a different filesystem from the profile. Paths under `/Volumes` also
require the Removable Mounts setting. Profile Bind Mounts must remain enabled.

The most specific approved root determines permissions. A read-only approval
rejects a Docker read-write mount request; overlapping broader approvals do not
weaken it. File bindings remain restricted to owned, single-link regular files
within the existing size limit.

`CONJET_READ_ONLY_BIND_DIRECTORY` remains a deprecated process-only compatibility
input. It is validated as a read-only approval and never copied into profile
configuration. Remove that workaround after saving the equivalent folder approval.

For startup diagnostics, launch an isolated daemon with `CONJET_TRACE_STARTUP=1`.
Its Native Docker stderr log contains at most 4,096 JSON timing records per process,
with container ID, generation, host-monotonic stage durations, and host load.
Records omit command arguments, environment values, and file contents. Docker
`StartedAt` remains the submission timestamp; execution-confirmation and network
readiness have separate diagnostic spans. Do not subtract guest timestamps from
host-monotonic timestamps.
