use std::collections::BTreeMap;

use anyhow::{ensure, Context};
use conjet_launch_service::handshake::unhex;
use conjet_launch_service::spec::{
    parse_cpu_set, Account, CpuBandwidth, LaunchSpec, OpenFilesLimit, ResourceLimits,
    CPU_PERIOD_US, WORKLOAD_GID, WORKLOAD_UID,
};
use conjet_launch_service::spec::{DeniedSyscall, SyscallDenial, MAX_SYSCALL_DENIALS};
use conjet_launch_service::spec::{DeviceAlias, StandardDevice, TmpfsMount};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::Rejected;

pub(super) struct Image {
    pub(super) reference: String,
    pub(super) config_digest: String,
    pub(super) defaults: Value,
    pub(super) diff_ids: Option<Vec<String>>,
}

// Compose labels select an accounting group only. Never interpolate them
// into a cgroup path or replace a user-specified parent.
pub(super) fn default_service_parent(config: &mut Value) {
    let labels = &config["Labels"];
    let service = ["com.docker.compose.project", "com.docker.compose.service"]
        .iter()
        .all(|key| labels[*key].as_str().is_some_and(|s| !s.trim().is_empty()));
    let regular = match &labels["com.docker.compose.oneoff"] {
        Value::Null => true,
        Value::String(value) => value.eq_ignore_ascii_case("false"),
        _ => false,
    };
    if !service || !regular {
        return;
    }
    let Some(host) = config["HostConfig"].as_object() else {
        return;
    };
    if host.get("Privileged") == Some(&Value::Bool(true))
        || host.get("AutoRemove") == Some(&Value::Bool(true))
        || host
            .get("CgroupParent")
            .is_some_and(|v| !v.is_null() && v != "")
    {
        return;
    }
    config["HostConfig"]["CgroupParent"] = json!(conjet_launch_service::spec::SERVICE_CGROUP);
}

pub(super) fn stop_grace(config: &Value, timeout: Option<&str>) -> Result<u64, Rejected> {
    let seconds = match timeout {
        Some(value) => value.parse::<u64>().ok(),
        None if config["StopTimeout"].is_null() => Some(10),
        None => config["StopTimeout"].as_u64(),
    };
    seconds
        .filter(|seconds| *seconds <= 30)
        .ok_or_else(|| Rejected::bad("stop timeout must be between 0 and 30 seconds"))
}

pub(super) fn stop_signal(value: Option<&str>) -> Result<u8, Rejected> {
    // These are Linux signal numbers. The macOS host uses different values
    // for several of the names, including SIGUSR1.
    const NAMES: [&str; 32] = [
        "", "HUP", "INT", "QUIT", "ILL", "TRAP", "ABRT", "BUS", "FPE", "KILL", "USR1", "SEGV",
        "USR2", "PIPE", "ALRM", "TERM", "STKFLT", "CHLD", "CONT", "STOP", "TSTP", "TTIN", "TTOU",
        "URG", "XCPU", "XFSZ", "VTALRM", "PROF", "WINCH", "IO", "PWR", "SYS",
    ];
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(super::TERM);
    };
    let value = value.to_ascii_uppercase();
    let name = value.strip_prefix("SIG").unwrap_or(value.as_str());
    name.parse::<u8>()
        .ok()
        .or_else(|| {
            NAMES
                .iter()
                .position(|signal| *signal == name)
                .map(|index| index as u8)
        })
        .filter(|signal| conjet_launch_service::spec::valid_workload_signal(*signal))
        .ok_or_else(|| Rejected::bad("invalid Docker stop signal"))
}

pub(super) fn digest(value: &str) -> bool {
    value
        .strip_prefix("sha256:")
        .is_some_and(|value| unhex::<32>(value).is_ok())
}

pub(super) fn name(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= 64
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

pub(super) fn falsey(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(value) => !value,
        Value::Number(value) => value.as_f64() == Some(0.0),
        Value::String(value) => value.is_empty(),
        Value::Array(values) => values.is_empty(),
        Value::Object(values) => values.is_empty(),
    }
}

pub(super) fn object<'a>(
    value: &'a Value,
    name: &str,
) -> Result<Option<&'a Map<String, Value>>, Rejected> {
    if value.is_null() {
        Ok(None)
    } else {
        value
            .as_object()
            .map(Some)
            .ok_or_else(|| Rejected::bad(format!("invalid {name}")))
    }
}

pub(super) fn options(
    value: &Map<String, Value>,
    allow: &[&str],
    label: &str,
) -> Result<(), Rejected> {
    for (key, value) in value {
        if !allow.contains(&key.as_str()) && !falsey(value) {
            return Err(Rejected::bad(format!(
                "unsupported Docker {label}option {key}"
            )));
        }
    }
    Ok(())
}

pub(super) fn strings(value: &Value) -> Result<Vec<String>, Rejected> {
    bounded_strings(value, 32)
}

fn bounded_strings(value: &Value, limit: usize) -> Result<Vec<String>, Rejected> {
    let values = value
        .as_array()
        .ok_or_else(|| Rejected::bad("expected an array of strings"))?;
    if values.len() > limit {
        return Err(Rejected::bad("array exceeds the supported bound"));
    }
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| Rejected::bad("expected a string"))
        })
        .collect()
}

fn env(value: &Value) -> Result<BTreeMap<String, String>, Rejected> {
    let mut entries = BTreeMap::new();
    for line in strings(value)? {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| Rejected::bad("environment requires explicit unique keys"))?;
        if entries.insert(key.to_owned(), value.to_owned()).is_some() {
            return Err(Rejected::bad("environment requires explicit unique keys"));
        }
    }
    Ok(entries)
}

fn identity(
    request: &Value,
    image: &Value,
    mapped_ids: bool,
) -> Result<(u32, u32, Option<Account>), Rejected> {
    let value = match request {
        Value::Null => image.as_str().or(image.is_null().then_some("")),
        Value::String(value) if value.is_empty() => {
            image.as_str().or(image.is_null().then_some(""))
        }
        _ => request.as_str(),
    }
    .ok_or_else(|| Rejected::bad("expected a Docker user string"))?;
    if value == "65532:65532" {
        return Ok((WORKLOAD_UID, WORKLOAD_GID, None));
    }
    if !mapped_ids {
        return Err(Rejected::bad("guest requires UID and GID 65532"));
    }
    if value.is_empty() {
        return Ok((0, 0, None));
    }
    let account = Account::parse(value).ok_or_else(|| {
        Rejected::bad("native credentials require mapped IDs or image account names")
    })?;
    if let (Ok(uid), Some(gid)) = (
        account.user.parse::<u32>(),
        account
            .group
            .as_ref()
            .and_then(|group| group.parse::<u32>().ok()),
    ) {
        return Ok((uid, gid, None));
    }
    Ok((0, 0, Some(account)))
}

impl Image {
    pub(super) fn new(reference: String, metadata: &Value) -> anyhow::Result<Self> {
        let (name, pinned) = reference
            .rsplit_once('@')
            .context("image reference must be pinned")?;
        ensure!(
            !name.is_empty() && !name.contains('@') && digest(pinned),
            "image reference must be pinned"
        );
        ensure!(
            metadata["manifest_digest"].is_null() || metadata["manifest_digest"] == pinned,
            "image manifest differs from the staging receipt"
        );
        let config_digest = metadata["config_digest"]
            .as_str()
            .filter(|value| digest(value))
            .context("missing OCI config digest")?
            .to_owned();
        let defaults = metadata["process"].clone();
        ensure!(defaults.is_object(), "missing OCI process defaults");
        let diff_ids = Option::<Vec<String>>::deserialize(&metadata["diff_ids"])
            .context("invalid staged rootfs diff IDs")?;
        ensure!(
            diff_ids.as_ref().is_none_or(|ids| {
                ids.len() <= super::super::oci_stage::LAYERS_LIMIT
                    && ids.iter().all(|id| digest(id))
            }),
            "invalid staged rootfs diff IDs"
        );
        Ok(Self {
            reference,
            config_digest,
            defaults,
            diff_ids,
        })
    }

    pub(super) fn process(
        &self,
        data: &Value,
        mapped_ids: bool,
        vcpu_count: u8,
    ) -> Result<Value, Rejected> {
        let config = object(data, "Docker request")?
            .ok_or_else(|| Rejected::bad("expected a Docker request object"))?;
        let host = &data["HostConfig"];
        let host_options = object(host, "Docker HostConfig")?
            .ok_or_else(|| Rejected::bad("expected Docker HostConfig"))?;
        if data["Image"] != self.reference || host["NetworkMode"] != "none" {
            return Err(Rejected::bad(
                "invalid staged image or normalized network mode",
            ));
        }
        options(
            config,
            &[
                "Image",
                "User",
                "Cmd",
                "Entrypoint",
                "Env",
                "WorkingDir",
                "HostConfig",
                "AttachStdout",
                "AttachStderr",
                "AttachStdin",
                "OpenStdin",
                "StdinOnce",
                "Tty",
                "StopSignal",
                "StopTimeout",
                "Labels",
                "Healthcheck",
                "NetworkingConfig",
            ],
            "",
        )?;
        options(
            host_options,
            &[
                "NetworkMode",
                "PidMode",
                "IpcMode",
                "ShmSize",
                "Memory",
                "MemorySwap",
                "MemoryReservation",
                "NanoCpus",
                "CpuPeriod",
                "CpuQuota",
                "CpusetCpus",
                "PidsLimit",
                "Ulimits",
                "AutoRemove",
                "ConsoleSize",
                "RestartPolicy",
                "LogConfig",
                "MemorySwappiness",
                "CapDrop",
                "CgroupParent",
                "CapAdd",
                "SecurityOpt",
                "ReadonlyRootfs",
                "Tmpfs",
                "Devices",
                "Init",
            ],
            "HostConfig ",
        )?;
        if !data["StopSignal"].is_null() && !data["StopSignal"].is_string() {
            return Err(Rejected::bad("invalid Docker StopSignal"));
        }
        stop_signal(data["StopSignal"].as_str())?;
        stop_grace(data, None)?;
        if !host["Init"].is_null() && !host["Init"].is_boolean() {
            return Err(Rejected::bad("invalid Docker Init"));
        }
        if !host["AutoRemove"].is_null() && !host["AutoRemove"].is_boolean() {
            return Err(Rejected::bad("invalid AutoRemove"));
        }
        if !host["ReadonlyRootfs"].is_null() && !host["ReadonlyRootfs"].is_boolean() {
            return Err(Rejected::bad("invalid ReadonlyRootfs"));
        }
        if !(host["CapDrop"].is_null()
            || host["CapDrop"] == json!([])
            || host["CapDrop"] == json!(["ALL"]))
        {
            return Err(Rejected::bad("only dropping all capabilities is supported"));
        }
        let docker_net_admin = match &host["CapAdd"] {
            value if value.is_null() || value == &json!([]) => false,
            value if value == &json!(["NET_ADMIN"]) || value == &json!(["CAP_NET_ADMIN"]) => true,
            _ => {
                return Err(Rejected::bad(
                    "only NET_ADMIN can be added to native Docker workloads",
                ))
            }
        };
        let syscall_denials = security_options(&host["SecurityOpt"])?;
        if !host["MemorySwappiness"].is_null() && host["MemorySwappiness"].as_i64() != Some(-1) {
            return Err(Rejected::bad("explicit memory swappiness is unsupported"));
        }
        super::restart_policy::Policy::parse(&host["RestartPolicy"])?;
        let log = &host["LogConfig"];
        if object(log, "log configuration")?.is_some()
            && ((!log["Type"].is_null() && log["Type"] != "") || !falsey(&log["Config"]))
        {
            return Err(Rejected::bad("explicit log drivers are unsupported"));
        }
        let network = &data["NetworkingConfig"];
        if let Some(config) = object(network, "networking configuration")? {
            options(config, &["EndpointsConfig"], "networking ")?;
        }
        if let Some(endpoints) = object(&network["EndpointsConfig"], "network endpoints")? {
            if endpoints.iter().any(|(name, value)| {
                name != "none"
                    || !value
                        .as_object()
                        .is_some_and(|fields| fields.values().all(falsey))
            }) {
                return Err(Rejected::bad("only the no-network endpoint is supported"));
            }
        }
        let values = |key| {
            if data[key].is_null() {
                &self.defaults[key]
            } else {
                &data[key]
            }
        };
        let mut argv = bounded_strings(
            values("Entrypoint"),
            conjet_launch_service::spec::MAX_OCI_ARGUMENTS,
        )?;
        argv.extend(bounded_strings(
            values("Cmd"),
            conjet_launch_service::spec::MAX_OCI_ARGUMENTS,
        )?);
        let mut environment = env(&self.defaults["Env"])?;
        if !data["Env"].is_null() {
            environment.extend(env(&data["Env"])?);
        }
        let working_directory = match data["WorkingDir"].as_str() {
            Some("") | None if data["WorkingDir"].is_null() || data["WorkingDir"] == "" => {
                &self.defaults["WorkingDir"]
            }
            _ => &data["WorkingDir"],
        };
        let cwd = working_directory
            .as_str()
            .ok_or_else(|| Rejected::bad("invalid working directory"))?;
        let (uid, gid, account) = identity(&data["User"], &self.defaults["User"], mapped_ids)?;
        let flags = ["AttachStdin", "OpenStdin", "StdinOnce"];
        if !data["Tty"].is_null() && !data["Tty"].is_boolean() {
            return Err(Rejected::bad("invalid Docker Tty setting"));
        }
        let open_stdin = data["OpenStdin"] == true;
        if flags
            .iter()
            .any(|name| !data[name].is_null() && !data[name].is_boolean())
            || (["AttachStdin", "StdinOnce"]
                .iter()
                .any(|name| data[name] == true)
                && !open_stdin)
        {
            return Err(Rejected::bad("invalid native stdin options"));
        }
        let namespaces = super::namespace::Request::parse(host)?;
        if (!namespaces.is_default() && !mapped_ids)
            || (host["Init"] == true && !namespaces.requires_private_pid())
        {
            return Err(Rejected::bad("invalid native namespace configuration"));
        }
        let service_cgroup = match &host["CgroupParent"] {
            Value::Null => false,
            Value::String(name) if name.is_empty() => false,
            Value::String(name) if name == conjet_launch_service::spec::SERVICE_CGROUP => true,
            _ => return Err(Rejected::bad("unsupported Docker cgroup parent")),
        };
        let limits = resource_limits(host, vcpu_count)?;
        let spec = LaunchSpec {
            retained_layer: None,
            rootfs_read_only: host["ReadonlyRootfs"] == true,
            shm_size_bytes: match &host["ShmSize"] {
                Value::Null => None,
                size => match size.as_i64() {
                    Some(0) => None,
                    Some(bytes) if bytes > 0 => Some(bytes as u64),
                    _ => return Err(Rejected::bad("ShmSize requires a nonnegative byte count")),
                },
            },
            container_init: host["Init"] == true,
            image_digest: self.config_digest.clone(),
            argv,
            env: environment
                .into_iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect(),
            cwd: cwd.into(),
            uid,
            gid,
            account,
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
            tmpfs: tmpfs_mounts(&host["Tmpfs"])?,
            device_aliases: device_aliases(&host["Devices"])?,
            build_snapshot: None,
            limits,
            docker_resource_defaults: limits.has_unlimited(),
            service_cgroup,
            docker_default_capabilities: host["CapDrop"] != json!(["ALL"]),
            docker_net_admin,
            syscall_denials,
            memory_swap_disabled: false,
            open_files_limit: open_files_limit(&host["Ulimits"])?,
            open_stdin,
            tty: data["Tty"] == true,
            redis_bootstrap: false,
            buildkit_worker: false,
        };
        spec.validate_exec()
            .map_err(|error| Rejected::bad(error.to_string()))?;
        serde_json::to_value(spec)
            .map_err(|_| Rejected::internal("cannot encode native process spec"))
    }
}

fn device_aliases(value: &Value) -> Result<Vec<DeviceAlias>, Rejected> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let entries = value
        .as_array()
        .filter(|entries| entries.len() <= DeviceAlias::MAX)
        .ok_or_else(|| Rejected::bad("invalid Docker device mappings"))?;
    entries
        .iter()
        .map(|entry| {
            let fields = object(entry, "device mapping")?
                .ok_or_else(|| Rejected::bad("invalid Docker device mapping"))?;
            options(
                fields,
                &["PathOnHost", "PathInContainer", "CgroupPermissions"],
                "device ",
            )?;
            let source = entry["PathOnHost"]
                .as_str()
                .and_then(StandardDevice::from_path)
                .ok_or_else(|| Rejected::bad("unsupported native device source"))?;
            let name = entry["PathInContainer"]
                .as_str()
                .and_then(|path| path.strip_prefix("/dev/"))
                .filter(|name| DeviceAlias::valid_name(name))
                .ok_or_else(|| Rejected::bad("unsupported native device alias target"))?;
            if entry["CgroupPermissions"] != "rw" {
                return Err(Rejected::bad(
                    "native device aliases require rw permissions",
                ));
            }
            Ok(DeviceAlias {
                source,
                name: name.into(),
            })
        })
        .collect()
}

fn tmpfs_mounts(value: &Value) -> Result<Vec<TmpfsMount>, Rejected> {
    let Some(mounts) = object(value, "Docker Tmpfs map")? else {
        return Ok(Vec::new());
    };
    if mounts.len() > TmpfsMount::MAX_MOUNTS {
        return Err(Rejected::bad("too many native tmpfs mounts"));
    }
    mounts
        .iter()
        .map(|(target, value)| {
            let value = value
                .as_str()
                .ok_or_else(|| Rejected::bad("invalid Docker tmpfs options"))?;
            let mut mount = TmpfsMount {
                target: target.clone(),
                size_bytes: None,
                mode: 0o1777,
                uid: 0,
                gid: 0,
                read_only: false,
            };
            let mut keys = std::collections::BTreeSet::new();
            for option in value.split(',').filter(|item| !item.is_empty()) {
                let (key, data) = option.split_once('=').unwrap_or((option, ""));
                let kind = match key {
                    "ro" | "rw" => "access",
                    _ => key,
                };
                if !keys.insert(kind) {
                    return Err(Rejected::bad("duplicate Docker tmpfs option"));
                }
                let invalid = || Rejected::bad("invalid Docker tmpfs option value");
                match key {
                    "size" => {
                        let (digits, scale) = match data.as_bytes().last() {
                            Some(b'k' | b'K') => (&data[..data.len() - 1], 1024),
                            Some(b'm' | b'M') => (&data[..data.len() - 1], 1024 * 1024),
                            Some(b'g' | b'G') => (&data[..data.len() - 1], 1024 * 1024 * 1024),
                            _ => (data, 1),
                        };
                        mount.size_bytes = Some(
                            digits
                                .parse::<u64>()
                                .ok()
                                .and_then(|size| size.checked_mul(scale))
                                .ok_or_else(invalid)?,
                        );
                    }
                    "mode" => mount.mode = u32::from_str_radix(data, 8).map_err(|_| invalid())?,
                    "uid" => mount.uid = data.parse().map_err(|_| invalid())?,
                    "gid" => mount.gid = data.parse().map_err(|_| invalid())?,
                    "ro" if data.is_empty() => mount.read_only = true,
                    "rw" | "nosuid" | "nodev" | "noexec" if data.is_empty() => {}
                    _ => return Err(Rejected::bad("unsupported Docker tmpfs option")),
                }
            }
            if !mount.valid() {
                return Err(Rejected::bad(
                    "native Docker tmpfs options are outside their bounds",
                ));
            }
            Ok(mount)
        })
        .collect()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SeccompProfile {
    default_action: String,
    #[serde(default)]
    architectures: Vec<String>,
    #[serde(default)]
    syscalls: Vec<SeccompRule>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SeccompRule {
    names: Vec<DeniedSyscall>,
    action: String,
    errno_ret: Option<u16>,
}

fn security_options(data: &Value) -> Result<Vec<SyscallDenial>, Rejected> {
    if data.is_null() {
        return Ok(Vec::new());
    }
    let options = strings(data)?;
    if options.len() > 2 {
        return Err(Rejected::bad("too many native Docker security options"));
    }
    let mut no_new_privileges = false;
    let mut seccomp = None;
    for option in &options {
        match option.as_str() {
            "no-new-privileges" | "no-new-privileges=true" | "no-new-privileges:true"
                if !no_new_privileges =>
            {
                no_new_privileges = true
            }
            option if seccomp.is_none() => {
                let json = option
                    .strip_prefix("seccomp=")
                    .or_else(|| option.strip_prefix("seccomp:"))
                    .filter(|value| value.len() <= 8192)
                    .ok_or_else(|| Rejected::bad("unsupported native Docker security option"))?;
                seccomp = Some(
                    serde_json::from_str::<SeccompProfile>(json)
                        .map_err(|_| Rejected::bad("invalid or unsupported seccomp profile"))?,
                );
            }
            _ => {
                return Err(Rejected::bad(
                    "duplicate or unsupported native Docker security option",
                ))
            }
        }
    }
    let Some(profile) = seccomp else {
        return Ok(Vec::new());
    };
    if profile.default_action != "SCMP_ACT_ALLOW"
        || !matches!(profile.architectures.as_slice(), [] | [_])
        || profile
            .architectures
            .iter()
            .any(|arch| arch != "SCMP_ARCH_AARCH64")
    {
        return Err(Rejected::bad(
            "native seccomp profiles must add Linux ARM64 syscall denials",
        ));
    }
    let mut denials = Vec::<SyscallDenial>::new();
    for rule in profile.syscalls {
        let errno = rule.errno_ret.unwrap_or(1);
        if rule.action != "SCMP_ACT_ERRNO" || !(1..=4095).contains(&errno) || rule.names.is_empty()
        {
            return Err(Rejected::bad("invalid or unsupported native seccomp rule"));
        }
        for name in rule.names {
            if denials.len() >= MAX_SYSCALL_DENIALS || denials.iter().any(|rule| rule.name == name)
            {
                return Err(Rejected::bad("duplicate or excessive native seccomp rules"));
            }
            denials.push(SyscallDenial { name, errno });
        }
    }
    Ok(denials)
}

pub(super) fn default_memory_swap(host: &mut Value) {
    if !host["MemorySwap"].is_null() && host["MemorySwap"] != 0 {
        return;
    }
    if let Some(total) = host["Memory"]
        .as_i64()
        .filter(|bytes| *bytes > 0)
        .and_then(|bytes| bytes.checked_mul(2))
    {
        host["MemorySwap"] = json!(total);
    }
}

pub(super) fn resource_limits(host: &Value, vcpu_count: u8) -> Result<ResourceLimits, Rejected> {
    let limits = resources(host, vcpu_count)?;
    if !limits.valid_docker() {
        return Err(Rejected::bad(
            "native Docker resource limits are outside their bounds",
        ));
    }
    Ok(limits)
}

fn open_files_limit(value: &Value) -> Result<Option<OpenFilesLimit>, Rejected> {
    if value.is_null() {
        return Ok(None);
    }
    let options = value
        .as_array()
        .ok_or_else(|| Rejected::bad("expected a Docker Ulimits array"))?;
    let option = match options.as_slice() {
        [] => return Ok(None),
        [option] if option["Name"] == "nofile" => option,
        _ => return Err(Rejected::bad("only a single nofile ulimit is supported")),
    };
    let limit = OpenFilesLimit {
        soft: option["Soft"]
            .as_u64()
            .ok_or_else(|| Rejected::bad("invalid nofile soft limit"))?,
        hard: option["Hard"]
            .as_u64()
            .ok_or_else(|| Rejected::bad("invalid nofile hard limit"))?,
    };
    if !limit.valid() {
        return Err(Rejected::bad("invalid nofile bounds"));
    }
    Ok(Some(limit))
}

fn resources(host: &Value, vcpu_count: u8) -> Result<ResourceLimits, Rejected> {
    let read = |key| match &host[key] {
        Value::Null => Ok(0),
        value => value
            .as_u64()
            .ok_or_else(|| Rejected::bad(format!("invalid native Docker {key}"))),
    };
    let nano_cpus = read("NanoCpus")?;
    if nano_cpus % 1_000_000 != 0 {
        return Err(Rejected::bad("native CPU limits must use whole millicores"));
    }
    let cpu_millicores = u32::try_from(nano_cpus / 1_000_000)
        .map_err(|_| Rejected::bad("native CPU limit exceeds its bound"))?;
    let period = read("CpuPeriod")?;
    let quota = match &host["CpuQuota"] {
        Value::Null => 0,
        value => value
            .as_i64()
            .filter(|quota| *quota >= -1)
            .ok_or_else(|| Rejected::bad("invalid native Docker CpuQuota"))?,
    };
    let cpu_bandwidth = if period != 0 || quota != 0 {
        if nano_cpus != 0 {
            return Err(Rejected::bad("NanoCpus conflicts with CPU period or quota"));
        }
        Some(CpuBandwidth {
            period_us: if period == 0 {
                CPU_PERIOD_US
            } else {
                u32::try_from(period).map_err(|_| Rejected::bad("invalid CPU period"))?
            },
            quota_us: u32::try_from(quota.max(0))
                .map_err(|_| Rejected::bad("invalid CPU quota"))?,
        })
    } else {
        None
    };
    let cpu_affinity = match &host["CpusetCpus"] {
        Value::Null => None,
        Value::String(value) if value.is_empty() => None,
        Value::String(value) => Some(
            parse_cpu_set(value)
                .filter(|mask| mask.checked_shr(u32::from(vcpu_count)).unwrap_or(0) == 0)
                .ok_or_else(|| Rejected::bad("CpusetCpus requests an unavailable guest CPU"))?,
        ),
        _ => return Err(Rejected::bad("invalid native Docker CpusetCpus")),
    };
    let pids = if host["PidsLimit"].as_i64() == Some(-1) {
        0
    } else {
        u32::try_from(read("PidsLimit")?)
            .map_err(|_| Rejected::bad("native PID limit exceeds its bound"))?
    };
    let memory_bytes = read("Memory")?;
    let memory_swap_bytes = match &host["MemorySwap"] {
        Value::Null => None,
        value if value.as_i64() == Some(-1) => None,
        value if value.as_i64() == Some(0) => None,
        value => Some(
            value
                .as_u64()
                .filter(|total| *total <= i64::MAX as u64 && memory_bytes > 0)
                .and_then(|total| total.checked_sub(memory_bytes))
                .ok_or_else(|| {
                    Rejected::bad("MemorySwap requires a valid memory-plus-swap total")
                })?,
        ),
    };
    Ok(ResourceLimits {
        memory_bytes,
        memory_reservation_bytes: read("MemoryReservation")?,
        memory_swap_bytes,
        pids,
        cpu_millicores,
        cpu_bandwidth,
        cpu_affinity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_timeout_respects_container_defaults_and_request_overrides() {
        assert_eq!(stop_grace(&json!({}), None).unwrap(), 10);
        assert_eq!(stop_grace(&json!({"StopTimeout":null}), None).unwrap(), 10);
        let config = json!({"StopTimeout":0});
        assert_eq!(stop_grace(&config, None).unwrap(), 0);
        assert_eq!(stop_grace(&config, Some("30")).unwrap(), 30);
        assert!(stop_grace(&config, Some("31")).is_err());
        for bad in [json!(-1), json!(31), json!("1"), json!(false), json!(1.5)] {
            assert!(stop_grace(&json!({"StopTimeout":bad}), None).is_err());
        }
    }

    #[test]
    fn aliases_are_limited_to_verified_guest_pseudo_devices() {
        let mut mapping = json!([{
            "PathOnHost":"/dev/null", "PathInContainer":"/dev/fixture", "CgroupPermissions":"rw"
        }]);
        let aliases = device_aliases(&mapping).unwrap();
        assert_eq!(aliases[0].source.name(), "null");
        assert_eq!(aliases[0].name, "fixture");
        for (key, invalid) in [
            ("PathOnHost", "/tmp/regular-file"),
            ("PathOnHost", "/dev/unknown"),
            ("PathInContainer", "/etc/fixture"),
            ("PathInContainer", "/dev/../fixture"),
            ("PathInContainer", "/dev/pts"),
            ("PathInContainer", "/dev/zero"),
            ("CgroupPermissions", "rwm"),
        ] {
            let original = std::mem::replace(&mut mapping[0][key], json!(invalid));
            assert!(device_aliases(&mapping).is_err(), "{key}={invalid}");
            mapping[0][key] = original;
        }
    }

    #[test]
    fn parses_explicit_and_omitted_docker_limits_without_clamping() {
        let control = resources(&json!({}), 2).unwrap();
        assert_eq!(
            control,
            ResourceLimits {
                memory_bytes: 0,
                pids: 0,
                cpu_millicores: 0,
                cpu_bandwidth: None,
                cpu_affinity: None,
                memory_reservation_bytes: 0,
                memory_swap_bytes: None,
            }
        );
        let service = resources(
            &json!({"Memory":134217728, "PidsLimit":64,
            "NanoCpus":500000000}),
            2,
        )
        .unwrap();
        assert_eq!(
            service,
            ResourceLimits {
                memory_bytes: 134217728,
                pids: 64,
                cpu_millicores: 500,
                cpu_bandwidth: None,
                cpu_affinity: None,
                memory_reservation_bytes: 0,
                memory_swap_bytes: None,
            }
        );
        assert_eq!(resources(&json!({"PidsLimit":-1}), 2).unwrap().pids, 0);
        assert!(resources(&json!({"NanoCpus":500000001}), 2).is_err());
        assert!(resources(&json!({"PidsLimit":-2}), 2).is_err());
        assert!(resources(&json!({"Memory":-1}), 2).is_err());
        let cpu = json!({"CpusetCpus":"3"});
        assert!(resource_limits(&cpu, 2).is_err());
        assert_eq!(resource_limits(&cpu, 4).unwrap().cpu_affinity, Some(1 << 3));
        let last = json!({"CpusetCpus":"63"});
        assert!(resource_limits(&last, 63).is_err());
        assert_eq!(
            resource_limits(&last, 64).unwrap().cpu_affinity,
            Some(1 << 63)
        );
        assert!(resource_limits(&json!({"CpusetCpus":"64"}), 64).is_err());
    }

    #[test]
    fn compose_services_use_core_accounting_without_reclassifying_jobs() {
        let base = json!({"HostConfig":{}, "Labels":{"com.docker.compose.project":"qa",
            "com.docker.compose.service":"web", "com.docker.compose.oneoff":"False"}});
        for parent in [Value::Null, json!("")] {
            let mut config = base.clone();
            config["HostConfig"]["CgroupParent"] = parent;
            default_service_parent(&mut config);
            assert_eq!(
                config["HostConfig"]["CgroupParent"],
                "conjet-services.slice"
            );
        }
        for (field, key, value) in [
            ("Labels", "com.docker.compose.oneoff", json!("True")),
            ("Labels", "com.docker.compose.service", json!("")),
            ("Labels", "com.docker.compose.project", Value::Null),
            ("HostConfig", "AutoRemove", json!(true)),
            ("HostConfig", "Privileged", json!(true)),
            ("HostConfig", "CgroupParent", json!("custom")),
            ("HostConfig", "CgroupParent", json!(1)),
        ] {
            let mut config = base.clone();
            config[field][key] = value;
            let expected = config.clone();
            default_service_parent(&mut config);
            assert_eq!(config, expected);
        }
    }

    #[test]
    fn image_reads_layer_ids_from_the_shared_receipt() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let read = |receipt: &Value| Image::new(format!("boot@{digest}"), receipt);
        let mut receipt = json!({"config_digest":digest, "process":{}});
        assert_eq!(read(&receipt).unwrap().diff_ids, None);
        receipt["diff_ids"] = json!([digest]);
        let image = read(&receipt).unwrap();
        assert_eq!(receipt["diff_ids"][0], digest);
        assert_eq!(image.diff_ids, Some(vec![digest.clone()]));
        for invalid in [json!([42]), json!(["bad"]), json!(digest)] {
            receipt["diff_ids"] = invalid;
            assert!(read(&receipt).is_err());
        }
    }

    #[test]
    fn docker_default_capabilities_respect_drop_all_and_no_new_privileges() {
        let reference = format!("docker.io/library/alpine@sha256:{}", "a".repeat(64));
        let image = Image::new(
            reference.clone(),
            &json!({"config_digest":format!("sha256:{}", "b".repeat(64)),
            "process":{"Cmd":["/bin/true"],"Entrypoint":[],"Env":[],"WorkingDir":"/","User":""}}),
        )
        .unwrap();
        let mut input = json!({"Image":reference, "HostConfig":{"NetworkMode":"none", "SecurityOpt":["no-new-privileges:true"]}});
        let defaults: LaunchSpec =
            serde_json::from_value(image.process(&input, true, 2).unwrap()).unwrap();
        assert!(defaults.docker_default_capabilities);
        input["HostConfig"]["CapDrop"] = json!(["ALL"]);
        let dropped: LaunchSpec =
            serde_json::from_value(image.process(&input, true, 2).unwrap()).unwrap();
        assert!(!dropped.docker_default_capabilities);
        input["HostConfig"]["CapAdd"] = json!(["SYS_ADMIN"]);
        assert!(image.process(&input, true, 2).is_err());
    }

    #[test]
    fn resolves_the_requested_pair_before_the_image_default() {
        assert_eq!(
            identity(&Value::Null, &json!(""), true).unwrap(),
            (0, 0, None)
        );
        assert_eq!(
            identity(&json!(""), &json!("12:34"), true).unwrap(),
            (12, 34, None)
        );
        assert_eq!(
            identity(&json!("0:1"), &json!("12:34"), true).unwrap(),
            (0, 1, None)
        );
        assert_eq!(
            identity(&json!("65532:65532"), &json!(""), false).unwrap(),
            (65532, 65532, None)
        );
    }

    #[test]
    fn rejects_unmapped_ambiguous_and_unnegotiated_identities() {
        for value in ["65536:0", "0:65536", "1:", "+1:2", "1:2:3"] {
            assert!(identity(&json!(value), &Value::Null, true).is_err());
        }
        assert!(identity(&Value::Null, &json!(""), false).is_err());
        assert!(identity(&json!(123), &json!(""), true).is_err());
        assert_eq!(
            identity(&json!(""), &json!("node:node"), true).unwrap().2,
            Account::parse("node:node")
        );
    }
}
