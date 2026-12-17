//! Intake profiles for verified Linux ARM64 BuildKit workers.

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Snapshot, Snapshotter, valid_id};
use crate::handshake::hex;
use crate::spec::{LaunchSpec, NATIVE_LIMITS, ResourceLimits, WORKLOAD_GID, WORKLOAD_UID};

pub(super) const EXECUTOR: &str = "/run/conjet/buildkit/worker/runc-native/executor";
pub(crate) const LIVE_GROUPS: &[u32] = &[0, 1, 2, 3, 4, 6, 10, 11, 20, 26, 27];
pub(crate) const MAX_CONFIG_BYTES: u64 = 128 * 1024;

// Canonical policy shared by three independently generated pinned bundles.
// Dynamic process fields and validated worker-owned paths are excluded.
const POLICY: &str = "65a0504290aa0fed601cf5f19b860b77d1ba682595b92c69b8909bfc4cfd4224";
const LIVE_POLICY: &str = "90e0f262862d2b34e3cf86f74011abeec843b7f2ed2552d77ef2ac4d16913dd6";
const DEFAULT_LIVE_POLICY: &str =
    "47faf84bdade57af612fcc50749e81b4517080601894497e8080a64a4c9a3050";

fn live_policy(worker_image: &str) -> Result<&'static str, &'static str> {
    match worker_image {
        crate::spec::BUILDKIT_CONFIG => Ok(LIVE_POLICY),
        crate::spec::BUILDKIT_DEFAULT_CONFIG => Ok(DEFAULT_LIVE_POLICY),
        _ => Err("unknown live BuildKit worker image"),
    }
}

#[derive(Serialize)]
pub(crate) struct BundleWitness {
    snapshot: Snapshot,
    policy_sha256: &'static str,
    mount_count: usize,
}

pub(crate) struct WorkerBundle {
    pub(crate) witness: BundleWitness,
    pub(crate) spec: LaunchSpec,
    pub(crate) hosts_file: String,
}

pub(crate) const MAX_SESSION_MOUNTS: usize = 8;

#[derive(Clone, Copy)]
pub(super) enum SessionKind {
    Secret,
    SshAgent,
}

#[derive(Clone, serde::Deserialize, Serialize)]
#[serde(transparent)]
pub(super) struct SessionTarget(String);

impl SessionTarget {
    pub(super) fn kind(&self) -> Option<SessionKind> {
        if self.0.strip_prefix("run/secrets/").is_some_and(|id| {
            !id.is_empty()
                && id.len() <= 128
                && id.as_bytes()[0].is_ascii_alphanumeric()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        }) {
            Some(SessionKind::Secret)
        } else if self
            .0
            .strip_prefix("run/buildkit/ssh_agent.")
            .is_some_and(decimal)
        {
            Some(SessionKind::SshAgent)
        } else {
            None
        }
    }

    pub(super) fn path(&self) -> &str {
        &self.0
    }
}

pub(super) struct SessionMount {
    pub(super) target: SessionTarget,
    pub(super) directory: String,
    pub(super) file: String,
    pub(super) kind: SessionKind,
}

pub(super) const MAX_DATA_MOUNTS: usize = 8;

pub(super) struct DataMount {
    pub(super) target: String,
    pub(super) source: DataSource,
    pub(super) read_only: bool,
    pub(super) no_exec: bool,
}

pub(super) const QEMU_TARGET: &str = "/dev/.buildkit_qemu_emulator";

pub(super) enum DataSource {
    Emulator(String),
    Snapshot(String),
    Temporary(String),
    Tmpfs(Option<u64>),
}

pub(crate) struct LiveBundleSpec {
    pub(crate) spec: LaunchSpec,
    pub(crate) hosts: String,
    pub(crate) resolver: &'static std::ffi::CStr,
    pub(crate) inherit_worker_network: bool,
    pub(crate) metadata: Option<String>,
    pub(super) session: Vec<SessionMount>,
    pub(super) data: Vec<DataMount>,
}

pub(crate) fn parse(
    bytes: &[u8],
    snapshot: Snapshot,
    image_digest: &str,
) -> Result<WorkerBundle, &'static str> {
    if bytes.len() as u64 > MAX_CONFIG_BYTES || !valid_id(&snapshot.id) {
        return Err("invalid build bundle bounds");
    }
    let mut bundle: Value =
        serde_json::from_slice(bytes).map_err(|_| "invalid build bundle JSON")?;
    let root = format!("{EXECUTOR}/{}/rootfs", snapshot.id);
    if bundle["root"]["path"].as_str() != Some(root.as_str())
        || bundle["linux"]["cgroupsPath"].as_str() != Some(&format!("/buildkit/{}", snapshot.id))
    {
        return Err("build bundle paths do not match the snapshot");
    }
    bundle["root"]["path"] = "".into();
    bundle["linux"]["cgroupsPath"] = "".into();

    let mounts = bundle["mounts"]
        .as_array_mut()
        .ok_or("missing build mounts")?;
    let mut hosts_file = None;
    for mount in mounts.iter_mut() {
        if mount["destination"] == "/etc/hosts" {
            let suffix = mount["source"]
                .as_str()
                .and_then(|source| source.strip_prefix(EXECUTOR))
                .and_then(|name| name.strip_prefix("/hosts."))
                .filter(|suffix| valid_id(suffix));
            if suffix.is_none() {
                return Err("hosts file is outside the pinned worker");
            }
            hosts_file = mount["source"].as_str().map(str::to_owned);
            mount["source"] = "".into();
        }
    }
    let mount_count = mounts.len();
    let mut selected = snapshot.clone();
    selected.bundle_policy = true;
    let spec = process_spec(
        &mut bundle,
        selected,
        image_digest,
        (WORKLOAD_UID, WORKLOAD_GID),
    )?;

    // The pinned preset includes user credentials, namespaces, device rules,
    // seccomp, capabilities, and the complete ordered mount contract.
    if policy_sha256(&mut bundle)? != POLICY {
        return Err("unsupported BuildKit OCI preset");
    }
    Ok(WorkerBundle {
        witness: BundleWitness {
            snapshot,
            policy_sha256: POLICY,
            mount_count,
        },
        spec,
        hosts_file: hosts_file.ok_or("missing worker hosts file")?,
    })
}

fn mapped_live_user(bundle: &Value, snapshot: &mut Snapshot) -> Result<(u32, u32), &'static str> {
    let user = bundle
        .get("process")
        .and_then(|process| process.get("user"))
        .and_then(Value::as_object)
        .ok_or("missing live BuildKit user")?;
    let mapped_id = |id: &Value| {
        id.as_u64()
            .filter(|id| *id < u64::from(crate::spec::ID_MAP_WIDTH))
            .map(|id| id as u32)
    };
    let uid = user
        .get("uid")
        .and_then(mapped_id)
        .ok_or("invalid build UID")?;
    let gid = user
        .get("gid")
        .and_then(mapped_id)
        .ok_or("invalid build GID")?;
    let mut groups = user
        .get("additionalGids")
        .and_then(Value::as_array)
        .filter(|groups| groups.len() <= 128)
        .and_then(|groups| groups.iter().map(mapped_id).collect::<Option<Vec<_>>>())
        .ok_or("invalid build supplementary groups")?;
    groups.sort_unstable();
    groups.dedup();
    snapshot.supplementary_groups = Some(groups);
    Ok((uid, gid))
}

pub(crate) fn parse_live(
    bytes: &[u8],
    mut snapshot: Snapshot,
    image_digest: &str,
    worker_image: &str,
    snapshotter: Snapshotter,
) -> Result<LiveBundleSpec, &'static str> {
    if bytes.len() as u64 > MAX_CONFIG_BYTES || !snapshot.live_worker || !valid_id(&snapshot.id) {
        return Err("invalid live build bundle bounds");
    }
    let mut bundle: Value =
        serde_json::from_slice(bytes).map_err(|_| "invalid live BuildKit bundle JSON")?;
    let identity = mapped_live_user(&bundle, &mut snapshot)?;
    let session = session_mounts(&mut bundle)?;
    let data = data_mounts(&mut bundle, snapshotter, &session)?;
    let network = live_network_namespace(&bundle)?;
    let metadata = frontend(&mut bundle, network)?;
    if metadata.is_some() && !data.is_empty() {
        return Err("the frontend request cannot borrow RUN data mounts");
    }
    // Compare the same pinned policy after validating the mapped identity.
    // Unknown fields remain in the policy comparison.
    bundle["process"]["user"]["uid"] = 0.into();
    bundle["process"]["user"]["gid"] = 0.into();
    bundle["process"]["user"]["additionalGids"] = serde_json::json!(LIVE_GROUPS);

    let executor = snapshotter.executor();
    let root = format!("{executor}/{}/rootfs", snapshot.id);
    if bundle["root"]["path"].as_str() != Some(root.as_str()) {
        return Err("live BuildKit root does not match the snapshot");
    }
    let hosts = bundle["mounts"][6]["source"]
        .as_str()
        .and_then(|source| source.strip_prefix(executor))
        .and_then(|name| name.strip_prefix("/hosts."))
        .filter(|suffix| valid_id(suffix))
        .ok_or("live BuildKit hosts source changed")?;
    let hosts = format!("hosts.{hosts}");
    let mut spec = process_spec(&mut bundle, snapshot, image_digest, identity)?;
    spec.open_stdin = metadata.is_some();
    let resolver = match bundle["mounts"][5]["source"]
        .as_str()
        .and_then(|source| source.strip_prefix(executor)?.strip_prefix('/'))
    {
        Some("resolv.conf") => c"resolv.conf",
        // BuildKit admits network.host with its entitlement. Its two
        // resolver files are bound to the same verified worker lease.
        Some("resolv-host.conf") if network.is_none() => c"resolv-host.conf",
        _ => return Err("live BuildKit resolver source changed"),
    };
    // Bind the dynamic paths to the verified lease before comparing all
    // remaining requested OCI semantics against the pinned rootless preset.
    bundle["root"]["path"] = "<root>".into();
    bundle["mounts"][6]["source"] = "<hosts>".into();
    bundle["mounts"][5]["source"] =
        format!("{}/resolv.conf", Snapshotter::Native.executor()).into();
    // BuildKit appends the bind flags by iterating a Go map. The accepted
    // flags only add restrictions, so their order does not affect the mount.
    for index in [5, 6, 7] {
        let options = bundle["mounts"]
            .get_mut(index)
            .and_then(|mount| mount.get_mut("options"))
            .and_then(Value::as_array_mut)
            .ok_or("missing live BuildKit bind flags")?;
        options.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
    }
    let expected = live_policy(worker_image)?;
    if policy_sha256(&mut bundle)? != expected {
        // The pinned providers differ only by a fresh network namespace.
        // Keep that intent for launch and compare the remaining OCI policy.
        let namespaces = bundle["linux"]["namespaces"]
            .as_array_mut()
            .ok_or("missing live BuildKit namespaces")?;
        if let Some(index) = network.filter(|_| metadata.is_none()) {
            namespaces.remove(index);
        } else if let Some(index) = namespaces.iter().position(|n| n["type"] == "cgroup") {
            namespaces.insert(index, serde_json::json!({"type":"network"}));
        }
        if policy_sha256(&mut bundle)? != expected {
            return Err("unsupported live BuildKit OCI preset");
        }
    }
    Ok(LiveBundleSpec {
        spec,
        hosts,
        resolver,
        inherit_worker_network: network.is_none(),
        metadata,
        session,
        data,
    })
}

pub(super) fn valid_data_target(target: &str) -> bool {
    crate::spec::valid_bind_target(target)
        && [
            "/etc/hosts",
            "/etc/resolv.conf",
            "/run/config/buildkit/metadata",
            "/run/secrets",
            "/run/buildkit",
        ]
        .into_iter()
        .all(|other| !crate::spec::mount_paths_overlap(target, other))
}

fn data_mounts(
    bundle: &mut Value,
    snapshotter: Snapshotter,
    session: &[SessionMount],
) -> Result<Vec<DataMount>, &'static str> {
    use crate::spec::mount_paths_overlap;
    use std::collections::BTreeSet;

    let emulated = bundle["process"]["args"].as_array().is_some_and(|args| {
        args.len() >= 2
            && args[0] == QEMU_TARGET
            && args[1].as_str().is_some_and(|arg| !arg.is_empty())
    });
    let mounts = bundle["mounts"]
        .as_array_mut()
        .ok_or("missing build mounts")?;
    let mut data: Vec<DataMount> = Vec::new();
    let cache = format!("{}/snapshots/snapshots/", snapshotter.worker_directory());
    let mut index = 7;
    while index < mounts.len() {
        let mount = &mounts[index];
        let Some(target) = mount["destination"].as_str() else {
            index += 1;
            continue;
        };
        if matches!(
            target,
            "/dev/otel-grpc.sock" | "/run/config/buildkit/metadata"
        ) {
            index += 1;
            continue;
        }
        if data.len() >= MAX_DATA_MOUNTS
            || !(valid_data_target(target) || (emulated && target == QEMU_TARGET))
            || data
                .iter()
                .any(|other| mount_paths_overlap(&other.target, target))
            || session
                .iter()
                .any(|other| mount_paths_overlap(&format!("/{}", other.target.path()), target))
            || mount.as_object().is_none_or(|fields| fields.len() != 4)
        {
            return Err("invalid BuildKit RUN mount destination");
        }
        let source = mount["source"]
            .as_str()
            .ok_or("missing BuildKit RUN mount source")?;
        let options = mount["options"]
            .as_array()
            .ok_or("missing BuildKit RUN mount options")?;
        let flags: BTreeSet<_> = options.iter().filter_map(Value::as_str).collect();
        if flags.len() != options.len() || (flags.contains("ro") && flags.contains("rw")) {
            return Err("invalid BuildKit RUN mount flags");
        }
        let source = match mount["type"].as_str() {
            // BuildKit copies its emulator into a per-exec directory. Never
            // grant ordinary RUN binds or tmpfs access to the device tree.
            _ if target == QEMU_TARGET => {
                let directory = source
                    .strip_prefix("/tmp/")
                    .and_then(|path| path.strip_suffix(QEMU_TARGET))
                    .filter(|dir| {
                        dir.strip_prefix("buildkit-qemu-emulator")
                            .is_some_and(decimal)
                    })
                    .ok_or("invalid BuildKit emulator source")?;
                if mount["type"] != "bind"
                    || !flags.contains("ro")
                    || flags.contains("bind") == flags.contains("rbind")
                    || !flags.iter().all(|flag| {
                        matches!(
                            *flag,
                            "bind"
                                | "rbind"
                                | "ro"
                                | "nosuid"
                                | "nodev"
                                | "relatime"
                                | "noatime"
                                | "nodiratime"
                        )
                    })
                {
                    return Err("invalid BuildKit emulator bind");
                }
                DataSource::Emulator(directory.to_owned())
            }
            Some("bind") => {
                let bind_count =
                    usize::from(flags.contains("bind")) + usize::from(flags.contains("rbind"));
                if bind_count != 1
                    || flags.iter().any(|flag| {
                        !matches!(
                            *flag,
                            "bind"
                                | "rbind"
                                | "ro"
                                | "rw"
                                | "nodev"
                                | "nosuid"
                                | "noexec"
                                | "relatime"
                                | "noatime"
                                | "nodiratime"
                                | "rprivate"
                                | "private"
                        )
                    })
                {
                    return Err("unsupported BuildKit RUN bind flags");
                }
                parse_data_source(source, &cache)?
            }
            Some("tmpfs") if source == "tmpfs" => {
                let mut size = None;
                for flag in flags.iter().copied() {
                    if matches!(flag, "nosuid" | "nodev" | "noexec" | "ro" | "rw") {
                        continue;
                    }
                    let bytes = flag
                        .strip_prefix("size=")
                        .and_then(|value| value.parse::<u64>().ok())
                        .filter(|value| (1..=crate::spec::MAX_MEMORY_BYTES).contains(value))
                        .ok_or("invalid BuildKit RUN tmpfs size or flags")?;
                    if size.replace(bytes).is_some() {
                        return Err("duplicate BuildKit RUN tmpfs size");
                    }
                }
                DataSource::Tmpfs(size)
            }
            _ => return Err("unsupported BuildKit RUN mount type"),
        };
        data.push(DataMount {
            target: target.to_owned(),
            source,
            read_only: flags.contains("ro"),
            no_exec: flags.contains("noexec"),
        });
        mounts.remove(index);
    }
    Ok(data)
}

fn parse_data_source(source: &str, cache: &str) -> Result<DataSource, &'static str> {
    let valid_path = |value: &str| {
        value.len() <= 4096
            && value.split('/').all(|part| {
                !matches!(part, "" | "." | "..")
                    && !part.bytes().any(|byte| byte.is_ascii_control())
            })
    };
    if let Some(relative) = source
        .strip_prefix("/var/lib/buildkit/")
        .or_else(|| source.strip_prefix("/run/conjet/buildkit/worker/"))
        .filter(|relative| valid_path(relative))
        .filter(|relative| {
            relative
                .strip_prefix(cache)
                .and_then(|path| path.split('/').next())
                .is_some_and(decimal)
        })
    {
        return Ok(DataSource::Snapshot(relative.to_owned()));
    }
    if let Some(relative) = source
        .strip_prefix("/tmp/")
        .filter(|relative| valid_path(relative))
        .filter(|relative| {
            relative
                .split('/')
                .next()
                .and_then(|part| part.strip_prefix("buildkit-mount"))
                .is_some_and(decimal)
        })
    {
        return Ok(DataSource::Temporary(relative.to_owned()));
    }
    Err("BuildKit RUN bind source is outside its owned snapshots")
}

fn decimal(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit())
}

fn session_mounts(bundle: &mut Value) -> Result<Vec<SessionMount>, &'static str> {
    let mounts = bundle["mounts"]
        .as_array_mut()
        .ok_or("missing build mounts")?;
    let mut captured: Vec<SessionMount> = Vec::new();
    let mut index = 0;
    while index < mounts.len() {
        let mount = &mounts[index];
        let Some(path) = mount["destination"]
            .as_str()
            .and_then(|path| path.strip_prefix('/'))
        else {
            index += 1;
            continue;
        };
        let target = SessionTarget(path.to_owned());
        let Some(kind) = target.kind() else {
            index += 1;
            continue;
        };
        if captured.len() == MAX_SESSION_MOUNTS
            || captured
                .iter()
                .any(|other| other.target.path() == target.path())
            || mount["type"] != "bind"
            || mount.as_object().is_none_or(|fields| fields.len() != 4)
        {
            return Err("invalid BuildKit session mount layout");
        }
        let (directory, file) = mount["source"]
            .as_str()
            .and_then(|source| source.strip_prefix("/tmp/"))
            .and_then(|relative| relative.split_once('/'))
            .ok_or("invalid BuildKit session mount source")?;
        let source_valid = match kind {
            SessionKind::Secret => {
                directory
                    .strip_prefix("buildkit-secrets")
                    .is_some_and(decimal)
                    && file.len() == 25
                    && file
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            }
            SessionKind::SshAgent => {
                directory
                    .strip_prefix(".buildkit-ssh-sock")
                    .is_some_and(decimal)
                    && file == "ssh_auth_sock"
            }
        };
        let options = mount["options"]
            .as_array()
            .ok_or("missing BuildKit session flags")?;
        let flags: std::collections::BTreeSet<_> =
            options.iter().filter_map(Value::as_str).collect();
        let bind_count = usize::from(flags.contains("bind")) + usize::from(flags.contains("rbind"));
        if !source_valid
            || options.len() != flags.len()
            || bind_count != 1
            || flags.iter().any(|flag| {
                !matches!(
                    *flag,
                    "bind"
                        | "rbind"
                        | "ro"
                        | "nodev"
                        | "nosuid"
                        | "noexec"
                        | "relatime"
                        | "noatime"
                        | "nodiratime"
                )
            })
            || matches!(kind, SessionKind::Secret)
                && !["ro", "nodev", "nosuid", "noexec"]
                    .iter()
                    .all(|flag| flags.contains(flag))
        {
            return Err("unsupported BuildKit session mount");
        }
        captured.push(SessionMount {
            target,
            directory: directory.to_owned(),
            file: file.to_owned(),
            kind,
        });
        mounts.remove(index);
    }
    Ok(captured)
}

fn live_network_namespace(bundle: &Value) -> Result<Option<usize>, &'static str> {
    let namespaces = bundle["linux"]["namespaces"]
        .as_array()
        .ok_or("missing live BuildKit namespaces")?;
    let mut network = None;
    for (index, namespace) in namespaces.iter().enumerate() {
        if namespace["type"] == "network"
            && (*namespace != serde_json::json!({"type":"network"})
                || network.replace(index).is_some())
        {
            return Err("live BuildKit cannot join a specified network namespace");
        }
    }
    Ok(network)
}

// Interpret only the frontend differences whose semantics the launcher enforces.
// The remaining policy must still match the verified worker generation exactly.
fn frontend(bundle: &mut Value, network: Option<usize>) -> Result<Option<String>, &'static str> {
    let Some(mounts) = bundle["mounts"].as_array_mut() else {
        return Err("missing build mounts");
    };
    if !mounts
        .iter()
        .any(|m| m["destination"] == "/run/config/buildkit/metadata")
    {
        return Ok(None);
    }
    if mounts.len() != 9 || mounts[7]["destination"] != "/run/config/buildkit/metadata" {
        return Err("unexpected frontend metadata mount layout");
    }
    let source = mounts[7]["source"]
        .as_str()
        .and_then(|s| s.strip_prefix("/tmp/buildkit-metadata"))
        .filter(|s| !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("invalid frontend metadata source")?;
    let source = format!("buildkit-metadata{source}");
    let mut expected = serde_json::json!({
        "destination":"/run/config/buildkit/metadata", "source":format!("/tmp/{source}"),
        "type":"bind", "options":["bind","nodev","noexec","nosuid","ro"]
    });
    let options = mounts[7]["options"]
        .as_array_mut()
        .ok_or("invalid frontend mount flags")?;
    options.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    expected.sort_all_objects();
    if mounts[7] != expected {
        return Err("unsupported frontend metadata mount");
    }
    mounts.remove(7);
    if bundle["process"]["user"] != serde_json::json!({"uid":0,"gid":0,"additionalGids":[0]}) {
        return Err("unsupported frontend identity");
    }
    let namespaces = bundle["linux"]["namespaces"]
        .as_array_mut()
        .ok_or("missing frontend namespaces")?;
    namespaces.remove(network.ok_or("missing isolated frontend network")?);
    Ok(Some(source))
}

fn policy_sha256(bundle: &mut Value) -> Result<String, &'static str> {
    bundle.sort_all_objects();
    let policy = serde_json::to_vec(bundle).map_err(|_| "invalid build policy")?;
    Ok(hex(&Sha256::digest(policy)))
}

fn process_spec(
    bundle: &mut Value,
    snapshot: Snapshot,
    image_digest: &str,
    (uid, gid): (u32, u32),
) -> Result<LaunchSpec, &'static str> {
    let process = bundle["process"]
        .as_object_mut()
        .ok_or("missing build process")?;
    let mut field = |name| process.remove(name).ok_or("missing build process field");
    let live = snapshot.live_worker;
    let spec = LaunchSpec {
        retained_layer: None,
        rootfs_read_only: false,
        shm_size_bytes: None,
        container_init: false,
        docker_resource_defaults: live,
        service_cgroup: false,
        docker_default_capabilities: false,
        docker_net_admin: false,
        syscall_denials: Vec::new(),
        memory_swap_disabled: false,
        open_files_limit: None,
        open_stdin: false,
        tty: false,
        redis_bootstrap: false,
        buildkit_worker: false,
        image_digest: image_digest.to_owned(),
        argv: serde_json::from_value(field("args")?).map_err(|_| "invalid build argv")?,
        env: serde_json::from_value(field("env")?).map_err(|_| "invalid build environment")?,
        cwd: serde_json::from_value(field("cwd")?)
            .map_err(|_| "invalid build working directory")?,
        uid,
        gid,
        account: None,
        namespaces: Default::default(),
        network: "none".into(),
        network_alias: None,
        secondary_network_alias: None,
        tertiary_network_alias: None,
        network_alias_project: None,
        bridge_ipam: None,
        additional_networks: Vec::new(),
        volume: None,
        volumes: Vec::new(),
        bind: None,
        binds: Vec::new(),
        tmpfs: Vec::new(),
        device_aliases: Vec::new(),
        build_snapshot: Some(snapshot),
        limits: if live {
            ResourceLimits::UNBOUNDED
        } else {
            NATIVE_LIMITS
        },
    };
    spec.validate()
        .map_err(|_| "build process violates native launch limits")?;

    Ok(spec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_bundle_rejects_missing_or_malformed_bind_flags() {
        let executor = Snapshotter::Native.executor();
        let snapshot = Snapshot {
            id: "nativeRun".into(),
            device: 1,
            inode: 1,
            bundle_policy: true,
            live_worker: true,
            supplementary_groups: None,
        };
        let mut bundle = serde_json::json!({
            "root": {"path": format!("{executor}/nativeRun/rootfs")},
            "linux": {"namespaces": []},
            "process": {
                "args": ["/bin/true"], "env": [], "cwd": "/",
                "user": {"uid":0, "gid":0, "additionalGids":[0]},
            },
            "mounts": [
                null, null, null, null, null,
                {"source": format!("{executor}/resolv.conf"), "options": ["ro"]},
                {"source": format!("{executor}/hosts.test"), "options": ["ro"]}
            ]
        });
        let error = |bundle: &Value| match parse_live(
            &serde_json::to_vec(bundle).unwrap(),
            snapshot.clone(),
            crate::spec::BUILDKIT_CONFIG,
            crate::spec::BUILDKIT_CONFIG,
            Snapshotter::Native,
        ) {
            Ok(_) => panic!("invalid bind flags were accepted"),
            Err(error) => error,
        };
        assert_eq!(error(&bundle), "missing live BuildKit bind flags");
        bundle["mounts"].as_array_mut().unwrap().push(0.into());
        assert_eq!(error(&bundle), "missing live BuildKit bind flags");
    }
    fn frontend_bundle() -> (Value, Snapshot) {
        let mut value: Value =
            serde_json::from_str(include_str!("fixtures/frontend-policy.json")).unwrap();
        value["root"]["path"] =
            format!("{}/nativeRun/rootfs", Snapshotter::Native.executor()).into();
        value["mounts"][6]["source"] =
            format!("{}/hosts.test", Snapshotter::Native.executor()).into();
        value["process"]["args"] = serde_json::json!(["/bin/true"]);
        value["process"]["env"] = serde_json::json!([]);
        value["process"]["cwd"] = "/".into();
        (
            value,
            Snapshot {
                id: "nativeRun".into(),
                device: 1,
                inode: 1,
                bundle_policy: true,
                live_worker: true,
                supplementary_groups: None,
            },
        )
    }

    #[test]
    fn frontend_requires_verified_mount_identity_and_isolation() {
        let (value, snapshot) = frontend_bundle();
        let parse = |value: &Value| {
            parse_live(
                &serde_json::to_vec(value).unwrap(),
                snapshot.clone(),
                crate::spec::BUILDKIT_CONFIG,
                crate::spec::BUILDKIT_DEFAULT_CONFIG,
                Snapshotter::Native,
            )
        };
        let LiveBundleSpec {
            spec,
            hosts,
            resolver,
            inherit_worker_network,
            metadata,
            session,
            data,
        } = parse(&value).unwrap();
        assert!(spec.open_stdin);
        assert!(!inherit_worker_network);
        assert_eq!(spec.network, "none");
        assert_eq!(hosts, "hosts.test");
        assert_eq!(resolver, c"resolv.conf");
        assert_eq!(metadata.as_deref(), Some("buildkit-metadata1778057692"));
        assert!(session.is_empty());
        assert!(data.is_empty());
        spec.validate_exec().unwrap();
        for pointer in [
            "/mounts/7/source",
            "/mounts/7/options",
            "/process/user/additionalGids",
            "/linux/namespaces/4",
            "/process/capabilities",
        ] {
            let mut invalid = value.clone();
            *invalid.pointer_mut(pointer).unwrap() = serde_json::json!(null);
            assert!(parse(&invalid).is_err(), "accepted {pointer}");
        }
        let mut invalid = value.clone();
        invalid["mounts"][7]["source"] = "/tmp/buildkit-metadata1/../secret".into();
        assert!(parse(&invalid).is_err());
        let mut invalid = value.clone();
        invalid["linux"]["namespaces"][4]["path"] = "/proc/1/ns/net".into();
        assert!(parse(&invalid).is_err());
    }

    #[test]
    fn live_run_preserves_only_the_pinned_worker_or_a_fresh_network() {
        let (mut value, snapshot) = frontend_bundle();
        value["mounts"].as_array_mut().unwrap().remove(7);
        let parse = |value: &Value| {
            parse_live(
                &serde_json::to_vec(value).unwrap(),
                snapshot.clone(),
                crate::spec::BUILDKIT_CONFIG,
                crate::spec::BUILDKIT_DEFAULT_CONFIG,
                Snapshotter::Native,
            )
        };
        assert!(!parse(&value).unwrap().inherit_worker_network);
        let mut inherited = value.clone();
        inherited["linux"]["namespaces"]
            .as_array_mut()
            .unwrap()
            .remove(4);
        assert!(parse(&inherited).unwrap().inherit_worker_network);
        inherited["mounts"][5]["source"] =
            format!("{}/resolv-host.conf", Snapshotter::Native.executor()).into();
        assert_eq!(parse(&inherited).unwrap().resolver, c"resolv-host.conf");
        let mut isolated_with_host_resolver = value.clone();
        isolated_with_host_resolver["mounts"][5]["source"] =
            inherited["mounts"][5]["source"].clone();
        assert!(parse(&isolated_with_host_resolver).is_err());
        inherited["mounts"][5]["source"] = "/etc/resolv.conf".into();
        assert!(parse(&inherited).is_err());

        let mut duplicate = value.clone();
        duplicate["linux"]["namespaces"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"type":"network"}));
        assert!(parse(&duplicate).is_err());
        value["linux"]["namespaces"][4]["path"] = "/proc/1/ns/net".into();
        assert!(parse(&value).is_err());
    }

    #[test]
    fn live_session_mounts_preserve_the_pinned_policy() {
        let (mut value, snapshot) = frontend_bundle();
        value["mounts"].as_array_mut().unwrap().extend([
            serde_json::json!({
                "destination": "/run/secrets/task-token", "type": "bind",
                "source": "/tmp/buildkit-secrets123/0123456789012345678901234",
                "options": ["rbind", "ro", "nosuid", "nodev", "noexec", "relatime"]
            }),
            serde_json::json!({
                "destination": "/run/buildkit/ssh_agent.0", "type": "bind",
                "source": "/tmp/.buildkit-ssh-sock456/ssh_auth_sock",
                "options": ["rbind", "nosuid"]
            }),
        ]);
        let parse = |value: &Value| {
            parse_live(
                &serde_json::to_vec(value).unwrap(),
                snapshot.clone(),
                crate::spec::BUILDKIT_CONFIG,
                crate::spec::BUILDKIT_DEFAULT_CONFIG,
                Snapshotter::Native,
            )
        };
        let intake = parse(&value).unwrap();
        assert_eq!(intake.session.len(), 2);
        assert!(matches!(intake.session[0].kind, SessionKind::Secret));
        assert!(matches!(intake.session[1].kind, SessionKind::SshAgent));
        assert!(intake.metadata.is_some());
        for (pointer, replacement) in [
            (
                "/mounts/9/destination",
                serde_json::json!("/run/secrets/../sibling"),
            ),
            (
                "/mounts/9/source",
                serde_json::json!("/tmp/buildkit-secrets123/../private"),
            ),
            ("/mounts/9/options/1", serde_json::json!("rw")),
            (
                "/mounts/10/source",
                serde_json::json!("/tmp/other/ssh_auth_sock"),
            ),
        ] {
            let mut invalid = value.clone();
            *invalid.pointer_mut(pointer).unwrap() = replacement;
            assert!(parse(&invalid).is_err(), "accepted {pointer}");
        }
        let duplicate = value["mounts"][9].clone();
        value["mounts"].as_array_mut().unwrap().push(duplicate);
        assert!(parse(&value).is_err());
    }

    #[test]
    fn buildkit_qemu_requires_a_read_only_worker_bind_and_emulated_command() {
        use serde_json::json;
        let (mut bundle, snapshot) = frontend_bundle();
        bundle["mounts"].as_array_mut().unwrap().remove(7);
        bundle["linux"]["namespaces"]
            .as_array_mut()
            .unwrap()
            .remove(4);
        bundle["process"]["user"]["additionalGids"] = json!([0]);
        let target = "/dev/.buildkit_qemu_emulator";
        bundle["process"]["args"] = json!([target, "/bin/sh", "-c", "apt-get update"]);
        let mount = json!({
            "type":"bind", "destination":target,
            "source":"/tmp/buildkit-qemu-emulator123/dev/.buildkit_qemu_emulator",
            "options":["ro","bind"]
        });
        bundle["mounts"].as_array_mut().unwrap().push(mount.clone());
        let parse = |value: &Value| {
            parse_live(
                &serde_json::to_vec(value).unwrap(),
                snapshot.clone(),
                crate::spec::BUILDKIT_CONFIG,
                crate::spec::BUILDKIT_DEFAULT_CONFIG,
                Snapshotter::Native,
            )
        };
        let run = parse(&bundle).unwrap();
        assert_eq!(run.spec.argv[0], target);
        assert_eq!(run.data.len(), 1);
        assert!(run.data[0].read_only && !run.data[0].no_exec);
        for (key, value) in [
            ("destination", json!("/dev/other")),
            (
                "source",
                json!("/tmp/buildkit-qemu-emulator../dev/.buildkit_qemu_emulator"),
            ),
            ("source", json!("/tmp/buildkit-mount123/payload")),
            ("type", json!("tmpfs")),
            ("options", json!(["bind", "rw"])),
            ("options", json!(["bind", "ro", "noexec"])),
        ] {
            let mut invalid = bundle.clone();
            invalid["mounts"]
                .as_array_mut()
                .unwrap()
                .last_mut()
                .unwrap()[key] = value;
            assert!(parse(&invalid).is_err(), "{key}");
        }
        let mut duplicate = bundle.clone();
        duplicate["mounts"].as_array_mut().unwrap().push(mount);
        assert!(parse(&duplicate).is_err());
        bundle["process"]["args"] = json!(["/bin/sh"]);
        assert!(parse(&bundle).is_err());
    }

    #[test]
    fn run_mounts_require_owned_sources_and_nonoverlapping_workload_paths() {
        let (mut bundle, snapshot) = frontend_bundle();
        bundle["mounts"].as_array_mut().unwrap().remove(7);
        bundle["linux"]["namespaces"]
            .as_array_mut()
            .unwrap()
            .remove(4);
        bundle["process"]["user"]["additionalGids"] = serde_json::json!([0]);
        bundle["mounts"].as_array_mut().unwrap().extend([
            serde_json::json!({
                "type":"bind", "destination":"/input", "source":"/tmp/buildkit-mount765/payload",
                "options":["rbind","ro","nosuid","nodev"],
            }),
            serde_json::json!({
                "type":"bind", "destination":"/cache",
                "source":"/var/lib/buildkit/runc-native/snapshots/snapshots/42",
                "options":["rbind","rw"],
            }),
            serde_json::json!({
                "type":"tmpfs", "destination":"/volatile", "source":"tmpfs",
                "options":["nosuid","size=65536"],
            }),
        ]);
        let parse = |bundle: &Value| {
            parse_live(
                &serde_json::to_vec(bundle).unwrap(),
                snapshot.clone(),
                crate::spec::BUILDKIT_CONFIG,
                crate::spec::BUILDKIT_DEFAULT_CONFIG,
                Snapshotter::Native,
            )
        };
        let LiveBundleSpec { data, .. } = parse(&bundle).unwrap();
        assert!(
            matches!(&data[0].source, DataSource::Temporary(path) if path == "buildkit-mount765/payload")
        );
        assert!(data[0].read_only);
        assert!(
            matches!(&data[1].source, DataSource::Snapshot(path) if path == "runc-native/snapshots/snapshots/42")
        );
        assert!(!data[1].read_only);
        assert!(matches!(data[2].source, DataSource::Tmpfs(Some(65536))));
        for (pointer, changed) in [
            ("/mounts/8/source", serde_json::json!("/proc/1/root/etc")),
            (
                "/mounts/8/source",
                serde_json::json!("/tmp/buildkit-mount765/../outside"),
            ),
            ("/mounts/8/destination", serde_json::json!("/run")),
            ("/mounts/9/destination", serde_json::json!("/input/nested")),
            ("/mounts/10/options/1", serde_json::json!("size=4294967296")),
        ] {
            let mut invalid = bundle.clone();
            *invalid.pointer_mut(pointer).unwrap() = changed;
            assert!(parse(&invalid).is_err(), "accepted {pointer}");
        }
    }

    #[test]
    fn live_run_preserves_the_mapped_user_and_image_groups() {
        let (mut value, snapshot) = frontend_bundle();
        value["mounts"].as_array_mut().unwrap().remove(7);
        value["linux"]["namespaces"]
            .as_array_mut()
            .unwrap()
            .remove(4);
        for (uid, gid, groups) in [
            (0, 0, serde_json::json!([0])),
            (0, 0, serde_json::json!([0, 42, 65534])),
            (1234, 2345, serde_json::json!([42, 2345])),
        ] {
            value["process"]["user"] =
                serde_json::json!({"uid":uid,"gid":gid,"additionalGids":groups});
            let LiveBundleSpec { spec, metadata, .. } = parse_live(
                &serde_json::to_vec(&value).unwrap(),
                snapshot.clone(),
                crate::spec::BUILDKIT_CONFIG,
                crate::spec::BUILDKIT_DEFAULT_CONFIG,
                Snapshotter::Native,
            )
            .unwrap();
            assert_eq!((spec.uid, spec.gid), (uid, gid));
            assert!(!spec.open_stdin);
            assert!(metadata.is_none());
            assert_eq!(
                serde_json::to_value(spec.build_snapshot.unwrap().supplementary_groups.unwrap())
                    .unwrap(),
                groups
            );
        }
        value["process"]["user"]["additionalGids"] = serde_json::json!([65536]);
        assert!(
            parse_live(
                &serde_json::to_vec(&value).unwrap(),
                snapshot,
                crate::spec::BUILDKIT_CONFIG,
                crate::spec::BUILDKIT_DEFAULT_CONFIG,
                Snapshotter::Native
            )
            .is_err()
        );
    }
}
