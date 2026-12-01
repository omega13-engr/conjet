# Shared folders

Native Docker accepts explicit host folder approvals saved per Conjet profile,
plus the existing profile-owned `run/native-data/binds` directory.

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
