use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{build_snapshot::Snapshotter, handshake};

pub const WORKLOAD_UID: u32 = 65_532;
pub const WORKLOAD_GID: u32 = 65_532;
pub const UID_BASE: u32 = 100_000;
pub const GID_BASE: u32 = 100_000;
pub const ID_MAP_WIDTH: u32 = 65_536;
pub const SERVICE_CGROUP: &str = "conjet-services.slice";
pub const MAPPED_IDS_CAPABILITY: &str = "native_oci_mapped_ids_v1";
pub const VOLUME_TARGET: &str = "/data";

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExecOverrides {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
}

impl ExecOverrides {
    pub fn is_empty(&self) -> bool {
        self.environment.is_empty() && self.working_directory.is_none()
    }
}
pub const REDIS_CONFIG: &str =
    "sha256:eab78b9649d5ca8b91192621c91136c9c1465a81338fb686fbc02bac4dd851ae";
pub const REGISTRY_CONFIG: &str =
    "sha256:33eeff39e0aaabe61ca826fd7502396183462451be0783133e1a8fa944fc7350";
pub const BUILDKIT_CONFIG: &str =
    "sha256:8ff6bca64af355cd0434480a0fd583a7c571211750a5eb806b992017148bab55";
pub const BUILDKIT_DEFAULT_CONFIG: &str =
    "sha256:8e11cae448ccc48942e94449d6d440319bbe781cd134cde792c16ffdf7dc4e17";

pub fn approved_buildkit_config(image: &str) -> bool {
    matches!(image, BUILDKIT_CONFIG | BUILDKIT_DEFAULT_CONFIG)
}

pub const BUILDKIT_PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
pub const BUILDKIT_SNAPSHOTTER_ARG: usize = 5;
pub const BUILDKIT_NATIVE_ARGS: &[&str] = &[
    "buildkitd",
    "--root=/run/conjet/buildkit/worker",
    "--containerd-worker=false",
    "--oci-worker=true",
    "--oci-worker-rootless",
    Snapshotter::Native.worker_arg(),
    "--oci-worker-binary=/usr/bin/conjet-buildkit-runtime",
    "--oci-worker-net=host",
    "--otel-socket-path=/var/lib/buildkit/otel-grpc.sock",
];
pub const BUILDKIT_NETWORK_ENTITLEMENT: &str = "--allow-insecure-entitlement=network.host";
pub const BUILDKIT_REGISTRY_CONFIG: &str = "--config=/run/conjet/buildkit-registry.toml";
/// Keep the native platform first. The worker's probe runs in a restricted
/// namespace and cannot discover the interpreter pinned by guest PID 1.
pub const BUILDKIT_QEMU_PLATFORMS: [&str; 2] = [
    "--oci-worker-platform=linux/arm64",
    "--oci-worker-platform=linux/amd64",
];
pub const BUILDKIT_REGISTRY_PORT: u16 = 5001;

pub fn buildkit_control_exec(image: &str, argv: &[String]) -> bool {
    approved_buildkit_config(image)
        && match argv {
            [program, operation] => {
                (program == "buildctl" && operation == "dial-stdio")
                    || (program == "buildkitd" && operation == "--version")
            }
            [program, operation, target] => {
                program == "buildctl" && operation == "debug" && target == "workers"
            }
            _ => false,
        }
}

pub fn workload_output_limit(image: &str) -> usize {
    if image == REGISTRY_CONFIG {
        256 * 1024
    } else {
        64 * 1024
    }
}
pub const MIN_MEMORY_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_MEMORY_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_PIDS: u32 = 64;
pub const CPU_PERIOD_US: u32 = 100_000;
pub const MIN_CPU_MILLICORES: u32 = 10;
pub const MAX_CPU_MILLICORES: u32 = 1_000;
pub const NATIVE_LIMITS: ResourceLimits = ResourceLimits {
    memory_bytes: MIN_MEMORY_BYTES,
    pids: 4,
    cpu_millicores: 500,
    cpu_bandwidth: None,
    cpu_affinity: None,
    memory_reservation_bytes: 0,
    memory_swap_bytes: None,
};
const MAX_ENTRIES: usize = 32;
pub const MAX_OCI_ARGUMENTS: usize = 128;
const MAX_VALUE_BYTES: usize = 1_024;
const MAX_OCI_ARGUMENT_BYTES: usize = 4_096;
const MAX_ARG_ENV_BYTES: usize = 8 * 1_024;
const MAX_BUILD_VALUE_BYTES: usize = 32 * 1024;
const MAX_BUILD_ARG_ENV_BYTES: usize = 64 * 1024;
const MAX_BUILD_ENTRIES: usize = 128;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchRequest {
    pub boot_id: String,
    pub sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub budget_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial_files: Vec<crate::initial_files::InitialFile>,
    pub spec: LaunchSpec,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchSpec {
    pub image_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_layer: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rootfs_read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shm_size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub container_init: bool,
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub cwd: String,
    pub uid: u32,
    pub gid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
    #[serde(
        default,
        skip_serializing_if = "crate::namespaces::Namespaces::is_default"
    )]
    pub namespaces: crate::namespaces::Namespaces,
    pub network: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_network_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tertiary_network_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_alias_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge_ipam: Option<crate::bridge_ipam::BridgeIpam>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_networks: Vec<BridgeAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<VolumeMount>,
    // Preserve the original wire format for the first mount.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<VolumeMount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind: Option<BindMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binds: Vec<BindMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tmpfs: Vec<TmpfsMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_aliases: Vec<DeviceAlias>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_snapshot: Option<crate::build_snapshot::Snapshot>,
    pub limits: ResourceLimits,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub docker_resource_defaults: bool,
    #[serde(default)]
    pub service_cgroup: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub docker_default_capabilities: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub docker_net_admin: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub syscall_denials: Vec<SyscallDenial>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub memory_swap_disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_files_limit: Option<OpenFilesLimit>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open_stdin: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tty: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redis_bootstrap: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub buildkit_worker: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StandardDevice {
    Null,
    Zero,
    Full,
    Random,
    Urandom,
}

impl StandardDevice {
    pub const ALL: [Self; 5] = [
        Self::Null,
        Self::Zero,
        Self::Full,
        Self::Random,
        Self::Urandom,
    ];

    pub fn from_path(path: &str) -> Option<Self> {
        let name = path.strip_prefix("/dev/")?;
        Self::ALL.into_iter().find(|device| device.name() == name)
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Zero => "zero",
            Self::Full => "full",
            Self::Random => "random",
            Self::Urandom => "urandom",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceAlias {
    pub source: StandardDevice,
    pub name: String,
}

impl DeviceAlias {
    pub const MAX: usize = StandardDevice::ALL.len();

    pub fn valid_name(name: &str) -> bool {
        let mut bytes = name.bytes();
        name.len() <= 64
            && bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphanumeric())
            && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte))
            && ![
                "fd", "stdin", "stdout", "stderr", "shm", "tty", "ptmx", "pts", "console", "net",
                "mqueue",
            ]
            .contains(&name)
            && !StandardDevice::ALL
                .iter()
                .any(|device| device.name() == name)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OpenFilesLimit {
    pub soft: u64,
    pub hard: u64,
}

impl OpenFilesLimit {
    pub const MAXIMUM: u64 = 1_048_576;

    pub fn valid(self) -> bool {
        self.soft <= self.hard && self.hard <= Self::MAXIMUM
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeniedSyscall {
    Uname,
    Getpid,
    Getppid,
    Getuid,
    Geteuid,
    Getgid,
    Getegid,
    Sysinfo,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyscallDenial {
    pub name: DeniedSyscall,
    pub errno: u16,
}

pub const MAX_SYSCALL_DENIALS: usize = 8;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TmpfsMount {
    pub target: String,
    pub size_bytes: Option<u64>,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub read_only: bool,
}

impl TmpfsMount {
    pub const MAX_MOUNTS: usize = 4;

    pub fn valid(&self) -> bool {
        valid_volume_target(&self.target)
            && self.uid < ID_MAP_WIDTH
            && self.gid < ID_MAP_WIDTH
            && self.mode <= 0o7777
            && self
                .size_bytes
                .is_none_or(|size| (1..=MAX_MEMORY_BYTES).contains(&size))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeMount {
    pub name: String,
    pub inode: u64,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_copy_up: Option<bool>,
    #[serde(
        default = "default_volume_target",
        skip_serializing_if = "is_data_target"
    )]
    pub target: String,
}

impl VolumeMount {
    pub const MAX_MOUNTS: usize = 8;
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BindMount {
    #[serde(default = "default_bind_target")]
    pub target: String,
    pub lease: String,
    pub read_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub file: bool,
}

pub const BIND_FILE_ENTRY: &str = "source";
pub const BIND_FILE_LIMIT: u64 = 32 * 1024 * 1024;

fn default_bind_target() -> String {
    "/dataset".into()
}

pub fn valid_bind_target(path: &str) -> bool {
    canonical_absolute(path, false)
        && !["/proc", "/sys", "/dev", "/run/conjet"].iter().any(|root| {
            path == *root || path.strip_prefix(root).is_some_and(|p| p.starts_with('/'))
        })
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub user: String,
    pub group: Option<String>,
}

impl Account {
    pub fn parse(value: &str) -> Option<Self> {
        let (user, group) = value
            .split_once(':')
            .map_or((value, None), |(user, group)| (user, Some(group)));
        let account = Self {
            user: user.to_owned(),
            group: group.map(str::to_owned),
        };
        account.valid().then_some(account)
    }

    pub(crate) fn valid(&self) -> bool {
        let field = |value: &str| {
            !value.is_empty()
                && value.len() <= 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
                && (!value.bytes().all(|byte| byte.is_ascii_digit())
                    || value.parse::<u32>().is_ok_and(|id| id < ID_MAP_WIDTH))
        };
        field(&self.user) && self.group.as_deref().is_none_or(field)
    }
}

fn default_volume_target() -> String {
    VOLUME_TARGET.into()
}

fn is_data_target(target: &str) -> bool {
    target == VOLUME_TARGET
}

pub fn valid_retained_layer_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn valid_workload_signal(signal: u8) -> bool {
    matches!(signal, 1..=31 | 34..=64)
}

pub fn mount_paths_overlap(a: &str, b: &str) -> bool {
    a == b
        || a.strip_prefix(b)
            .is_some_and(|suffix| suffix.starts_with('/'))
        || b.strip_prefix(a)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

pub fn valid_volume_target(target: &str) -> bool {
    // Retain the workload setup's runtime and configuration directories.
    valid_bind_target(target) && !matches!(target, "/run" | "/etc") && !target.starts_with("/etc/")
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ResourceLimits {
    pub memory_bytes: u64,
    pub pids: u32,
    pub cpu_millicores: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_bandwidth: Option<CpuBandwidth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_affinity: Option<u64>,
    #[serde(default, skip_serializing_if = "zero")]
    pub memory_reservation_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_swap_bytes: Option<u64>,
}

fn zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CpuBandwidth {
    pub period_us: u32,
    pub quota_us: u32,
}

pub fn parse_cpu_set(value: &str) -> Option<u64> {
    let mut mask = 0u64;
    for range in value.split(',') {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        let first = first.parse::<u32>().ok()?;
        let last = last.parse::<u32>().ok()?;
        if !(first..64).contains(&last) {
            return None;
        }
        for cpu in first..=last {
            mask |= 1 << cpu;
        }
    }
    Some(mask)
}

impl ResourceLimits {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) const UNBOUNDED: Self = Self {
        memory_bytes: 0,
        pids: 0,
        cpu_millicores: 0,
        cpu_bandwidth: None,
        cpu_affinity: None,
        memory_reservation_bytes: 0,
        memory_swap_bytes: None,
    };

    pub fn has_unlimited(self) -> bool {
        self.memory_bytes == 0 || self.pids == 0 || self.cpu_bandwidth().quota_us == 0
    }

    pub fn cpu_bandwidth(self) -> CpuBandwidth {
        self.cpu_bandwidth.unwrap_or(CpuBandwidth {
            period_us: CPU_PERIOD_US,
            quota_us: self.cpu_millicores.saturating_mul(CPU_PERIOD_US / 1_000),
        })
    }

    pub fn valid_docker(self) -> bool {
        self.validate(true)
    }

    fn validate(self, defaults: bool) -> bool {
        ((defaults && self.memory_bytes == 0)
            || (MIN_MEMORY_BYTES..=MAX_MEMORY_BYTES).contains(&self.memory_bytes))
            && ((defaults && self.pids == 0) || (1..=MAX_PIDS).contains(&self.pids))
            && (self.memory_reservation_bytes == 0
                || ((6 * 1024 * 1024..=MAX_MEMORY_BYTES).contains(&self.memory_reservation_bytes)
                    && (self.memory_bytes == 0
                        || self.memory_reservation_bytes <= self.memory_bytes)))
            && self.memory_swap_bytes.is_none_or(|swap| {
                self.memory_bytes != 0 && swap <= (i64::MAX as u64 - self.memory_bytes)
            })
            && self.cpu_affinity != Some(0)
            && match self.cpu_bandwidth {
                Some(bandwidth) => {
                    let quota = u64::from(bandwidth.quota_us);
                    let period = u64::from(bandwidth.period_us);
                    self.cpu_millicores == 0
                        && (1_000..=1_000_000).contains(&bandwidth.period_us)
                        && ((defaults && quota == 0)
                            || (quota >= 1_000
                                && (period * u64::from(MIN_CPU_MILLICORES)
                                    ..=period * u64::from(MAX_CPU_MILLICORES))
                                    .contains(&(quota * 1_000))))
                }
                None => {
                    (defaults && self.cpu_millicores == 0)
                        || (MIN_CPU_MILLICORES..=MAX_CPU_MILLICORES).contains(&self.cpu_millicores)
                }
            }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeScope {
    Custom,
    CustomRouted,
    BuiltIn,
    Additional {
        subnet: AdditionalBridgeSubnet,
        routed: bool,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct AdditionalBridgeSubnet(u8);

impl TryFrom<u8> for AdditionalBridgeSubnet {
    type Error = &'static str;

    fn try_from(subnet: u8) -> Result<Self, Self::Error> {
        if (2..BridgeScope::SUBNET_COUNT).contains(&subnet) {
            Ok(Self(subnet))
        } else {
            Err("private bridge subnet is outside its reserved range")
        }
    }
}

impl From<AdditionalBridgeSubnet> for u8 {
    fn from(subnet: AdditionalBridgeSubnet) -> Self {
        subnet.0
    }
}

impl BridgeScope {
    pub const SUBNET_COUNT: u8 = 8;

    pub fn custom(subnet: u8, routed: bool) -> Option<Self> {
        match (subnet, routed) {
            (0, false) => Some(Self::Custom),
            (0, true) => Some(Self::CustomRouted),
            (subnet, routed) => Some(Self::Additional {
                subnet: subnet.try_into().ok()?,
                routed,
            }),
        }
    }

    pub const fn subnet(self) -> u8 {
        match self {
            Self::Custom | Self::CustomRouted => 0,
            Self::BuiltIn => 1,
            Self::Additional { subnet, .. } => subnet.0,
        }
    }

    pub const fn gateway(self) -> std::net::Ipv4Addr {
        std::net::Ipv4Addr::new(198, 18, self.subnet(), 1)
    }

    pub fn wire_mode(self) -> std::borrow::Cow<'static, str> {
        match self {
            Self::Custom => "bridge".into(),
            Self::CustomRouted => "routed_bridge".into(),
            Self::BuiltIn => "default_bridge".into(),
            Self::Additional { subnet, routed } => {
                let mode = if routed { "routed_bridge" } else { "bridge" };
                format!("{mode}:{}", subnet.0).into()
            }
        }
    }

    fn from_wire_mode(mode: &str) -> Option<Self> {
        match mode {
            "bridge" => Some(Self::Custom),
            "routed_bridge" => Some(Self::CustomRouted),
            "default_bridge" => Some(Self::BuiltIn),
            _ => {
                let (kind, subnet) = mode.split_once(':')?;
                let routed = match kind {
                    "bridge" => false,
                    "routed_bridge" => true,
                    _ => return None,
                };
                let subnet: u8 = subnet.parse().ok()?;
                Some(Self::Additional {
                    subnet: subnet.try_into().ok()?,
                    routed,
                })
            }
        }
    }

    fn permits_ipam(self, ipam: crate::bridge_ipam::BridgeIpam) -> bool {
        self != Self::BuiltIn && !self.has_default_route() && ipam.valid()
    }

    pub const fn has_default_route(self) -> bool {
        matches!(
            self,
            Self::CustomRouted | Self::BuiltIn | Self::Additional { routed: true, .. }
        )
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeAttachment {
    pub scope: BridgeScope,
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipam: Option<crate::bridge_ipam::BridgeIpam>,
}

impl BridgeAttachment {
    pub(crate) fn aliases_valid(&self) -> bool {
        self.ipam.is_none_or(|ipam| self.scope.permits_ipam(ipam))
            && valid_network_aliases(&self.aliases)
            && self.alias_project.as_ref().is_none_or(|project| {
                matches!(self.aliases.as_slice(), [primary, alias, ..]
                    if self.scope != BridgeScope::BuiltIn && valid_service_alias(project, primary, alias))
            })
    }
}

pub(crate) fn valid_network_aliases(names: &[String]) -> bool {
    (1..=3).contains(&names.len())
        && names.iter().enumerate().all(|(index, alias)| {
            valid_network_alias(alias)
                && names[..index]
                    .iter()
                    .all(|earlier| !earlier.eq_ignore_ascii_case(alias))
        })
}

pub fn valid_network_alias(alias: &str) -> bool {
    crate::bridge_dns::valid_name(alias)
}

pub fn valid_service_alias(project: &str, primary: &str, service: &str) -> bool {
    let Some((prefix, number)) = primary.rsplit_once('-') else {
        return false;
    };
    !project.contains('.')
        && !service.contains('.')
        && valid_network_alias(project)
        && valid_network_alias(service)
        && prefix == format!("{project}-{service}")
        && number
            .parse::<u32>()
            .is_ok_and(|index| index != 0 && index.to_string() == number)
}

pub fn network_aliases_conflict(
    left: &[String],
    left_project: Option<&str>,
    right: &[String],
    right_project: Option<&str>,
) -> bool {
    left.iter().enumerate().any(|(i, name)| {
        right.iter().enumerate().any(|(j, candidate)| {
            name.eq_ignore_ascii_case(candidate)
                && !(i == 1 && j == 1 && left_project.is_some() && left_project == right_project)
        })
    })
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum SpecError {
    #[error("launch requires a valid boot ID")]
    BootId,
    #[error("launch sequence must be nonzero")]
    Sequence,
    #[error("operation ID must be a lowercase 128-bit hexadecimal value")]
    OperationId,
    #[error("launch budget must be between 1 and 30,000 ms")]
    Budget,
    #[error("image must identify a single lowercase SHA256 digest")]
    Image,
    #[error("argument and environment limits exceeded")]
    Strings,
    #[error("executable and working directory must use canonical absolute paths")]
    Path,
    #[error("environment entries require distinct valid names")]
    Environment,
    #[error("native workload credentials do not fit the launch profile's UID/GID map")]
    Identity,
    #[error("this launch profile supports only none and bridge networking")]
    Network,
    #[error("requested native volume identity is invalid")]
    Volume,
    #[error("requested native device alias is outside the supported scope")]
    Device,
    #[error("invalid native build snapshot identity or incompatible mounts")]
    BuildSnapshot,
    #[error("resource limits exceed the native launch profile")]
    Resources,
    #[error("invalid restrictive native seccomp profile")]
    Seccomp,
}

impl SpecError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Identity | Self::Network => "unsupported_option",
            _ => "invalid_spec",
        }
    }
}

/// The constructor is the only path from request fields to validated launch data.
/// Artifact verification and resource reservations remain an admission step.
pub struct ValidatedLaunch {
    request: LaunchRequest,
    digest: [u8; 32],
}

impl ValidatedLaunch {
    pub fn request(&self) -> &LaunchRequest {
        &self.request
    }

    pub fn image_digest_bytes(&self) -> [u8; 32] {
        self.digest
    }
}

impl LaunchRequest {
    pub fn validate(self) -> Result<ValidatedLaunch, SpecError> {
        self.validate_with_path_search(false)
    }

    pub fn validate_oci(self) -> Result<ValidatedLaunch, SpecError> {
        self.validate_with_path_search(true)
    }

    fn validate_with_path_search(self, search_path: bool) -> Result<ValidatedLaunch, SpecError> {
        handshake::unhex::<16>(&self.boot_id).map_err(|_| SpecError::BootId)?;
        if self.sequence == 0 {
            return Err(SpecError::Sequence);
        }
        if self
            .operation_id
            .as_ref()
            .is_some_and(|value| handshake::unhex::<16>(value).is_err())
        {
            return Err(SpecError::OperationId);
        }
        if !(1..=30_000).contains(&self.budget_ms) {
            return Err(SpecError::Budget);
        }
        let digest = self.spec.validate_process(search_path)?;
        if !self.initial_files.is_empty()
            && (!search_path
                || self.spec.rootfs_read_only
                || self.spec.buildkit_worker
                || self.spec.build_snapshot.is_some()
                || !crate::initial_files::valid(&self.initial_files)
                || (self
                    .initial_files
                    .iter()
                    .any(|file| file.read_only_task_data)
                    && (self.spec.retained_layer.is_some() || self.spec.build_snapshot.is_some()))
                || self.initial_files.iter().any(|file| {
                    self.spec
                        .host_binds()
                        .any(|bind| mount_paths_overlap(&bind.target, &file.target))
                        || self
                            .spec
                            .volume_mounts()
                            .any(|volume| mount_paths_overlap(&volume.target, &file.target))
                        || self
                            .spec
                            .tmpfs
                            .iter()
                            .any(|mount| mount_paths_overlap(&mount.target, &file.target))
                }))
        {
            return Err(SpecError::Volume);
        }
        if self.spec.buildkit_worker && !self.spec.can_start_buildkit() {
            return Err(SpecError::Identity);
        }
        Ok(ValidatedLaunch {
            request: self,
            digest,
        })
    }
}

impl LaunchSpec {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn oci_prepare_allowed(&self) -> bool {
        self.network == "none"
            && self.namespaces.is_default()
            && (1..=crate::prepared::SLOT_MEMORY_LIMIT).contains(&self.limits.memory_bytes)
            && self.account.is_none()
            && !self.docker_resource_defaults
            && !self.buildkit_worker
            && !self.service_cgroup
            && !self.open_stdin
            && !self.tty
            && self.volume_mounts().next().is_none()
            && self.retained_layer.is_none()
            && self.host_binds().next().is_none()
            && self.tmpfs.is_empty()
            && self.device_aliases.is_empty()
            && self.build_snapshot.is_none()
    }

    pub fn volume_mounts(&self) -> impl Iterator<Item = &VolumeMount> {
        self.volume.iter().chain(&self.volumes)
    }

    pub fn host_binds(&self) -> impl Iterator<Item = &BindMount> {
        self.bind.iter().chain(self.binds.iter())
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn build_sysfs_view(&self) -> bool {
        self.build_snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.bundle_policy && (!snapshot.live_worker || self.fixture_identity())
        })
    }

    pub fn can_start_buildkit(&self) -> bool {
        approved_buildkit_config(&self.image_digest)
            && self.uid == 0
            && self.gid == 0
            && self.cwd == "/"
            && self.env.as_slice() == [BUILDKIT_PATH]
            && self.build_snapshot.is_none()
            && !self.rootfs_read_only
            && (self.bind.is_none() && self.binds.is_empty())
            && !self.open_stdin
            && !self.redis_bootstrap
            && self.volumes.is_empty()
            && self
                .volume
                .as_ref()
                .is_some_and(|volume| volume.target == "/var/lib/buildkit" && !volume.read_only)
            && self.buildkit_snapshotter().is_some()
            && self
                .argv
                .get(BUILDKIT_NATIVE_ARGS.len()..)
                .is_some_and(|extra| {
                    let extra = match extra {
                        [flag, rest @ ..] if flag == BUILDKIT_REGISTRY_CONFIG => rest,
                        _ => extra,
                    };
                    let extra = match extra {
                        [native, translated, rest @ ..]
                            if [native.as_str(), translated.as_str()]
                                == BUILDKIT_QEMU_PLATFORMS =>
                        {
                            rest
                        }
                        _ => extra,
                    };
                    extra.is_empty() || extra == [BUILDKIT_NETWORK_ENTITLEMENT]
                })
    }

    pub(crate) fn buildkit_snapshotter(&self) -> Option<Snapshotter> {
        let prefix = self.argv.get(..BUILDKIT_NATIVE_ARGS.len())?;
        let snapshotter = [Snapshotter::Native, Snapshotter::Overlay]
            .into_iter()
            .find(|snapshotter| prefix[BUILDKIT_SNAPSHOTTER_ARG] == snapshotter.worker_arg())?;
        prefix
            .iter()
            .zip(BUILDKIT_NATIVE_ARGS)
            .enumerate()
            .all(|(index, (actual, expected))| {
                index == BUILDKIT_SNAPSHOTTER_ARG || actual == expected
            })
            .then_some(snapshotter)
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn buildkit_registry(&self) -> bool {
        self.buildkit_worker
            && self
                .argv
                .get(BUILDKIT_NATIVE_ARGS.len())
                .is_some_and(|arg| arg == BUILDKIT_REGISTRY_CONFIG)
    }

    pub fn can_bootstrap_redis(&self) -> bool {
        let args = self.argv.iter().map(String::as_str);
        self.image_digest == REDIS_CONFIG
            && self.uid == 0
            && self.gid == 0
            && self.cwd == "/data"
            && !self.docker_net_admin
            && self.build_snapshot.is_none()
            && (self.bind.is_none() && self.binds.is_empty())
            && self.volumes.is_empty()
            && self
                .volume
                .as_ref()
                .is_some_and(|volume| volume.target == "/data" && !volume.read_only)
            && args.eq([
                "docker-entrypoint.sh",
                "redis-server",
                "--appendonly",
                "yes",
                "--appendfsync",
                "always",
            ])
            && self.env.len() == 2
            && self.env.iter().any(|value| {
                value == "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
            })
            && self.env.iter().any(|value| value == "REDIS_VERSION=7.4.12")
    }

    pub fn bridge_scope(&self) -> Option<BridgeScope> {
        BridgeScope::from_wire_mode(&self.network)
    }

    pub(crate) fn fixture_identity(&self) -> bool {
        self.uid == WORKLOAD_UID && self.gid == WORKLOAD_GID
    }

    pub(crate) fn aliases(&self) -> impl Iterator<Item = &String> {
        self.network_alias
            .iter()
            .chain(&self.secondary_network_alias)
            .chain(&self.tertiary_network_alias)
    }

    pub fn validate(&self) -> Result<[u8; 32], SpecError> {
        self.validate_process(false)
    }

    pub fn validate_exec(&self) -> Result<[u8; 32], SpecError> {
        self.validate_process(true)
    }

    pub fn apply_exec_overrides(&mut self, overrides: &ExecOverrides) -> Result<(), SpecError> {
        let mut names = HashSet::with_capacity(overrides.environment.len());
        for entry in &overrides.environment {
            let (key, _) = entry.split_once('=').ok_or(SpecError::Environment)?;
            if !env_name(key) || !names.insert(key) {
                return Err(SpecError::Environment);
            }
        }
        self.env.retain(|entry| {
            !entry
                .split_once('=')
                .is_some_and(|(key, _)| names.contains(key))
        });
        self.env.extend(overrides.environment.iter().cloned());
        if let Some(cwd) = &overrides.working_directory {
            self.cwd.clone_from(cwd);
        }
        Ok(())
    }

    pub fn set_exec_argv(&mut self, argv: Vec<String>) {
        self.redis_bootstrap = false;
        self.container_init = false;
        self.buildkit_worker &= buildkit_control_exec(&self.image_digest, &argv);
        self.argv = argv;
    }

    fn validate_process(&self, search_path: bool) -> Result<[u8; 32], SpecError> {
        let spec = self;
        if !spec.namespaces.is_default()
            && (!search_path
                || !spec.namespaces.valid()
                || spec.build_snapshot.is_some()
                || spec.buildkit_worker
                || spec.redis_bootstrap
                || (spec.container_init
                    && spec.namespaces.pid != crate::namespaces::PidNamespace::Private))
        {
            return Err(SpecError::Identity);
        }
        if spec.device_aliases.len() > DeviceAlias::MAX
            || (!spec.device_aliases.is_empty()
                && (!search_path || spec.build_snapshot.is_some() || spec.buildkit_worker))
            || spec
                .device_aliases
                .iter()
                .enumerate()
                .any(|(index, device)| {
                    !DeviceAlias::valid_name(&device.name)
                        || spec.device_aliases[..index]
                            .iter()
                            .any(|other| other.name == device.name)
                })
        {
            return Err(SpecError::Device);
        }
        if spec.volumes.len() >= VolumeMount::MAX_MOUNTS
            || (!spec.volumes.is_empty() && (!search_path || spec.volume.is_none()))
            || spec.volume_mounts().enumerate().any(|(index, volume)| {
                volume.inode == 0
                    || !crate::volume_disk::valid_name(&volume.name)
                    || !valid_volume_target(&volume.target)
                    || spec
                        .volume_mounts()
                        .take(index)
                        .any(|other| mount_paths_overlap(&volume.target, &other.target))
            })
        {
            return Err(SpecError::Volume);
        }
        if spec.tmpfs.len() > TmpfsMount::MAX_MOUNTS
            || (!spec.tmpfs.is_empty()
                && (!search_path || spec.build_snapshot.is_some() || spec.buildkit_worker))
            || spec.tmpfs.iter().enumerate().any(|(i, mount)| {
                !mount.valid()
                    || spec.tmpfs[..i]
                        .iter()
                        .any(|other| mount_paths_overlap(&mount.target, &other.target))
                    || spec
                        .volume_mounts()
                        .any(|other| mount_paths_overlap(&mount.target, &other.target))
                    || spec
                        .host_binds()
                        .any(|other| mount_paths_overlap(&mount.target, &other.target))
            })
        {
            return Err(SpecError::Volume);
        }
        if (spec.tty || spec.container_init)
            && (!search_path || spec.build_snapshot.is_some() || spec.buildkit_worker)
        {
            return Err(SpecError::Identity);
        }
        if spec.rootfs_read_only && (spec.build_snapshot.is_some() || spec.buildkit_worker) {
            return Err(SpecError::Volume);
        }
        if spec.retained_layer.as_ref().is_some_and(|id| {
            !valid_retained_layer_id(id) || spec.build_snapshot.is_some() || spec.buildkit_worker
        }) {
            return Err(SpecError::Volume);
        }
        if spec.build_snapshot.as_ref().is_some_and(|snapshot| {
            !crate::build_snapshot::valid_id(&snapshot.id)
                || snapshot.inode == 0
                || snapshot.device == 0
                || (snapshot.live_worker && !snapshot.bundle_policy)
                || spec.volume_mounts().next().is_some()
                || (spec.bind.is_some() || !spec.binds.is_empty())
                || spec.network != "none"
                || (spec.open_stdin && !snapshot.live_worker)
                || snapshot
                    .supplementary_groups
                    .as_ref()
                    .is_some_and(|groups| {
                        !snapshot.live_worker
                            || groups.len() > 128
                            || groups.iter().any(|gid| *gid >= ID_MAP_WIDTH)
                    })
        }) {
            return Err(SpecError::BuildSnapshot);
        }
        if spec
            .shm_size_bytes
            .is_some_and(|size| size == 0 || size > i64::MAX as u64)
        {
            return Err(SpecError::Resources);
        }
        let mounts: Vec<_> = spec.host_binds().collect();
        if mounts.len() > 8
            || mounts.iter().enumerate().any(|(index, bind)| {
                mounts[..index].iter().any(|other| {
                    bind.lease == other.lease
                        || bind.target == other.target
                        || bind.target.starts_with(&(other.target.clone() + "/"))
                        || other.target.starts_with(&(bind.target.clone() + "/"))
                })
            })
            || mounts.iter().any(|bind| {
                !search_path
                    || spec
                        .volume_mounts()
                        .any(|volume| mount_paths_overlap(&volume.target, &bind.target))
                    || !valid_bind_target(&bind.target)
                    || (bind.file && (!bind.read_only || spec.uid != 0 || spec.gid != 0))
                    || handshake::unhex::<16>(&bind.lease).is_err()
            })
        {
            return Err(SpecError::Volume);
        }
        let digest = spec
            .image_digest
            .strip_prefix("sha256:")
            .and_then(|value| handshake::unhex(value).ok())
            .ok_or(SpecError::Image)?;
        let live_build = spec.build_snapshot.as_ref().is_some_and(|s| s.live_worker);
        let entries = if live_build {
            MAX_BUILD_ENTRIES
        } else {
            MAX_ENTRIES
        };
        let argv_limit = if search_path && spec.build_snapshot.is_none() {
            MAX_OCI_ARGUMENTS
        } else {
            entries
        };
        if spec.argv.is_empty() || spec.argv.len() > argv_limit || spec.env.len() > entries {
            return Err(SpecError::Strings);
        }
        let argument_bound = if live_build {
            MAX_BUILD_VALUE_BYTES
        } else if search_path && spec.build_snapshot.is_none() {
            MAX_OCI_ARGUMENT_BYTES
        } else {
            MAX_VALUE_BYTES
        };
        let mut strings = 0;
        let environment_bound = if live_build {
            MAX_BUILD_VALUE_BYTES
        } else {
            MAX_VALUE_BYTES
        };
        let bounded_values = spec.argv[..1]
            .iter()
            .map(|value| (value, MAX_VALUE_BYTES))
            .chain(spec.env.iter().map(|value| (value, environment_bound)))
            .chain(spec.argv[1..].iter().map(|value| (value, argument_bound)));
        for (entry, bound) in bounded_values {
            if entry.len() > bound || entry.as_bytes().contains(&0) {
                return Err(SpecError::Strings);
            }
            strings += entry.len() + 1;
        }
        let total_bound = if live_build {
            MAX_BUILD_ARG_ENV_BYTES
        } else {
            MAX_ARG_ENV_BYTES
        };
        // The helper receives a serialized spec as one exec argument. Account for
        // JSON escaping below Linux's 128 KiB single-string limit as well.
        if strings > total_bound
            || (live_build
                && serde_json::to_vec(spec)
                    .map_err(|_| SpecError::Strings)?
                    .len()
                    > 120 * 1024)
        {
            return Err(SpecError::Strings);
        }
        let executable = &spec.argv[0];
        let bare = search_path
            && !matches!(executable.as_str(), "" | "." | "..")
            && executable
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte));
        if !(bare || canonical_absolute(executable, false)) || !canonical_absolute(&spec.cwd, true)
        {
            return Err(SpecError::Path);
        }
        let mut names = HashSet::with_capacity(spec.env.len());
        for entry in &spec.env {
            let (name, _) = entry.split_once('=').ok_or(SpecError::Environment)?;
            if !env_name(name) || !names.insert(name) {
                return Err(SpecError::Environment);
            }
        }
        if spec.syscall_denials.len() > MAX_SYSCALL_DENIALS
            || (!spec.syscall_denials.is_empty()
                && (!search_path || spec.build_snapshot.is_some() || spec.buildkit_worker))
            || spec.syscall_denials.iter().enumerate().any(|(i, rule)| {
                !(1..=4095).contains(&rule.errno)
                    || spec.syscall_denials[..i]
                        .iter()
                        .any(|other| other.name == rule.name)
            })
        {
            return Err(SpecError::Seccomp);
        }
        if (spec.docker_default_capabilities || spec.docker_net_admin)
            && (!search_path || spec.build_snapshot.is_some() || spec.buildkit_worker)
        {
            return Err(SpecError::Identity);
        }
        if spec.service_cgroup
            && (!search_path || spec.buildkit_worker || spec.build_snapshot.is_some())
        {
            return Err(SpecError::Identity);
        }
        if spec.uid >= ID_MAP_WIDTH
            || spec.gid >= ID_MAP_WIDTH
            || spec
                .build_snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.live_worker && !spec.fixture_identity())
            || spec.account.as_ref().is_some_and(|account| {
                !search_path
                    || spec.build_snapshot.is_some()
                    || (spec.bind.is_some() || !spec.binds.is_empty())
                    || spec.uid != 0
                    || spec.gid != 0
                    || !account.valid()
            })
            || (spec.redis_bootstrap && (!search_path || !spec.can_bootstrap_redis()))
            || (spec.buildkit_worker
                && (!search_path
                    || !spec.volumes.is_empty()
                    || (!spec.can_start_buildkit()
                        && !buildkit_control_exec(&spec.image_digest, &spec.argv))))
        {
            return Err(SpecError::Identity);
        }
        let bridge = spec.bridge_scope().is_some();
        if (spec.network != "none" && !bridge)
            || spec
                .aliases()
                .any(|alias| !bridge || !valid_network_alias(alias))
            || spec.secondary_network_alias.as_ref().is_some_and(|second| {
                spec.network_alias
                    .as_ref()
                    .is_none_or(|first| first.eq_ignore_ascii_case(second))
            })
            || spec.tertiary_network_alias.as_ref().is_some_and(|third| {
                spec.network_alias
                    .as_ref()
                    .is_none_or(|first| first.eq_ignore_ascii_case(third))
                    || spec
                        .secondary_network_alias
                        .as_ref()
                        .is_none_or(|second| second.eq_ignore_ascii_case(third))
            })
            || spec.network_alias_project.as_ref().is_some_and(|project| {
                spec.bridge_scope() == Some(BridgeScope::BuiltIn)
                    || !spec
                        .network_alias
                        .as_deref()
                        .zip(spec.secondary_network_alias.as_deref())
                        .is_some_and(|(primary, service)| {
                            valid_service_alias(project, primary, service)
                        })
            })
            || spec.bridge_ipam.is_some_and(|ipam| {
                !search_path
                    || spec.buildkit_worker
                    || spec.build_snapshot.is_some()
                    || spec
                        .bridge_scope()
                        .is_none_or(|scope| !scope.permits_ipam(ipam))
            })
            || (!spec.additional_networks.is_empty()
                && (!search_path
                    || !bridge
                    || spec.buildkit_worker
                    || spec.build_snapshot.is_some()))
            || spec.additional_networks.len() >= usize::from(BridgeScope::SUBNET_COUNT)
            || spec
                .additional_networks
                .iter()
                .enumerate()
                .any(|(index, entry)| {
                    !entry.aliases_valid()
                        || spec
                            .bridge_scope()
                            .is_some_and(|scope| scope.subnet() == entry.scope.subnet())
                        || spec.additional_networks[..index]
                            .iter()
                            .any(|earlier| earlier.scope.subnet() == entry.scope.subnet())
                })
        {
            return Err(SpecError::Network);
        }
        if !spec.limits.validate(
            spec.docker_resource_defaults
                && spec
                    .build_snapshot
                    .as_ref()
                    .is_none_or(|snapshot| snapshot.live_worker),
        ) || (spec.memory_swap_disabled
            && (!search_path
                || spec.build_snapshot.is_some()
                || spec.limits.memory_bytes == 0
                || spec.limits.memory_swap_bytes.is_some()))
            || spec.open_files_limit.is_some_and(|limit| {
                !search_path || spec.build_snapshot.is_some() || !limit.valid()
            })
        {
            return Err(SpecError::Resources);
        }
        Ok(digest)
    }
}

pub(crate) fn canonical_absolute(path: &str, allow_root: bool) -> bool {
    if path.len() > MAX_VALUE_BYTES || path.as_bytes().contains(&0) {
        return false;
    }
    let Some(relative) = path.strip_prefix('/') else {
        return false;
    };
    if relative.is_empty() {
        return allow_root;
    }
    relative
        .split('/')
        .all(|part| !matches!(part, "" | "." | ".."))
}

fn env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_bridge_scopes_preserve_wire_identity_and_reject_unallocated_subnets() {
        assert_eq!(
            BridgeScope::from_wire_mode("default_bridge"),
            Some(BridgeScope::BuiltIn)
        );
        for subnet in 0..BridgeScope::SUBNET_COUNT {
            for routed in [false, true] {
                if subnet == BridgeScope::BuiltIn.subnet() {
                    assert!(BridgeScope::custom(subnet, routed).is_none());
                    continue;
                }
                let scope = BridgeScope::custom(subnet, routed).unwrap();
                assert_eq!(scope.subnet(), subnet);
                assert_eq!(scope.gateway().octets(), [198, 18, subnet, 1]);
                assert_eq!(scope.has_default_route(), routed);
                assert_eq!(BridgeScope::from_wire_mode(&scope.wire_mode()), Some(scope));
                assert_eq!(
                    serde_json::from_value::<BridgeScope>(serde_json::to_value(scope).unwrap())
                        .unwrap(),
                    scope
                );
            }
        }
        for subnet in [0, 1, BridgeScope::SUBNET_COUNT, u8::MAX] {
            assert!(BridgeScope::from_wire_mode(&format!("bridge:{subnet}")).is_none());
            assert!(
                serde_json::from_value::<BridgeScope>(serde_json::json!({
                    "additional": {"subnet":subnet, "routed":false}
                }))
                .is_err()
            );
        }
    }

    fn valid() -> LaunchRequest {
        LaunchRequest {
            initial_files: Vec::new(),
            boot_id: "42".repeat(16),
            sequence: 1,
            operation_id: None,
            budget_ms: 500,
            spec: LaunchSpec {
                retained_layer: None,
                rootfs_read_only: false,
                shm_size_bytes: None,
                container_init: false,
                image_digest: format!("sha256:{}", "a0".repeat(32)),
                argv: vec!["/bin/probe".into()],
                env: vec!["LANG=C".into()],
                cwd: "/".into(),
                uid: WORKLOAD_UID,
                gid: WORKLOAD_GID,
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
                build_snapshot: None,
                limits: ResourceLimits {
                    memory_bytes: MIN_MEMORY_BYTES,
                    pids: 4,
                    cpu_millicores: 500,
                    cpu_bandwidth: None,
                    cpu_affinity: None,
                    memory_reservation_bytes: 0,
                    memory_swap_bytes: None,
                },
                docker_resource_defaults: false,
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
            },
        }
    }

    #[test]
    fn additional_bridges_require_an_oci_primary_and_distinct_scopes() {
        let mut spec = valid().spec;
        spec.network = BridgeScope::Custom.wire_mode().into_owned();
        spec.network_alias = Some("first-peer".into());
        spec.additional_networks = vec![BridgeAttachment {
            scope: BridgeScope::BuiltIn,
            aliases: vec!["second-peer".into()],
            alias_project: None,
            ipam: None,
        }];
        assert!(spec.validate_exec().is_ok());
        assert_eq!(spec.validate().err(), Some(SpecError::Network));

        let mut duplicate = spec.clone();
        duplicate.additional_networks[0].scope = BridgeScope::CustomRouted;
        assert_eq!(duplicate.validate_exec().err(), Some(SpecError::Network));

        let mut invalid_alias = spec.clone();
        invalid_alias.additional_networks[0]
            .aliases
            .push("SECOND-PEER".into());
        assert_eq!(
            invalid_alias.validate_exec().err(),
            Some(SpecError::Network)
        );

        spec.network = "none".into();
        spec.network_alias = None;
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Network));
    }

    #[test]
    fn named_volumes_allow_workload_directories_and_preserve_runtime_mounts() {
        for path in ["/payload", "/data", "/var/lib/postgresql/data"] {
            assert!(valid_volume_target(path));
        }
        for path in [
            "/",
            "relative",
            "/x/../y",
            "/proc",
            "/sys/data",
            "/dev",
            "/run",
            "/run/conjet/data",
            "/etc",
            "/etc/fixture",
        ] {
            assert!(!valid_volume_target(path));
        }
    }

    fn volume(target: &str) -> VolumeMount {
        VolumeMount {
            name: "fixture-data".into(),
            inode: 23,
            target: target.into(),
            read_only: false,
            docker_copy_up: Some(true),
        }
    }

    #[test]
    fn additional_volume_mounts_preserve_single_mount_wire_format_and_access() {
        let mut spec = valid().spec;
        spec.volume = Some(volume("/data"));
        let legacy = serde_json::to_value(&spec).unwrap();
        assert!(legacy.get("volumes").is_none());
        assert!(legacy["volume"].get("target").is_none());
        let mut spec: LaunchSpec = serde_json::from_value(legacy).unwrap();
        assert_eq!(spec.volume_mounts().count(), 1);

        // One volume may be mounted at multiple distinct paths with separate flags.
        spec.volumes.push(VolumeMount {
            read_only: true,
            docker_copy_up: Some(false),
            ..volume("/archive")
        });
        let spec: LaunchSpec = serde_json::from_slice(&serde_json::to_vec(&spec).unwrap()).unwrap();
        assert!(spec.validate_exec().is_ok());
        assert_eq!(spec.validate().err(), Some(SpecError::Volume));
        assert_eq!(
            spec.volume_mounts()
                .map(|v| (v.target.as_str(), v.read_only, v.docker_copy_up))
                .collect::<Vec<_>>(),
            [
                ("/data", false, Some(true)),
                ("/archive", true, Some(false))
            ]
        );
    }

    #[test]
    fn volume_limits_and_identity_checks_apply_to_every_mount() {
        let mut spec = valid().spec;
        spec.volumes = (1..VolumeMount::MAX_MOUNTS)
            .map(|i| volume(&format!("/dir/{i}")))
            .collect();
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
        spec.volume = Some(volume("/dir/0"));
        assert!(spec.validate_exec().is_ok());
        spec.volumes.push(volume("/extra"));
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
        spec.volumes.pop();
        for target in ["/dir/0", "/dir", "/dir/1/nested", "/etc/config", "/proc"] {
            spec.volumes[1].target = target.into();
            assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
        }
        spec.volumes[1] = volume("/dir/2");
        spec.volumes[1].inode = 0;
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
        spec.volumes[1] = volume("/dir/2");
        spec.volumes[1].name = "../invalid".into();
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
    }

    #[test]
    fn additional_volume_targets_cannot_shadow_other_mounts_or_initial_files() {
        let mut request = valid();
        let spec = &mut request.spec;
        spec.volume = Some(volume("/data"));
        spec.volumes.push(volume("/store"));
        spec.bind = Some(BindMount {
            target: "/store/bind".into(),
            lease: "42".repeat(16),
            read_only: false,
            file: false,
        });
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
        spec.bind = None;
        spec.tmpfs.push(TmpfsMount {
            target: "/store/tmp".into(),
            size_bytes: None,
            mode: 0o700,
            uid: 0,
            gid: 0,
            read_only: false,
        });
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
        spec.tmpfs.clear();
        assert!(spec.validate_exec().is_ok());
        request
            .initial_files
            .push(crate::initial_files::InitialFile {
                target: "/store/file".into(),
                mode: 0o600,
                uid: 0,
                gid: 0,
                data: String::new(),
                read_only_task_data: false,
            });
        assert!(crate::initial_files::valid(&request.initial_files));
        assert_eq!(request.validate_oci().err(), Some(SpecError::Volume));
    }

    #[test]
    fn validates_a_bounded_native_spec() {
        let ready = valid().validate().unwrap();
        assert_eq!(ready.image_digest_bytes(), [0xa0; 32]);
        assert_eq!(ready.request().spec.cwd, "/");
    }

    #[test]
    fn rejects_paths_with_ambiguous_resolution() {
        for path in ["relative", "/", "/../probe", "/bin/./probe", "/bin//probe"] {
            let mut request = valid();
            request.spec.argv[0] = path.into();
            assert_eq!(request.validate().err(), Some(SpecError::Path));
        }
        let mut request = valid();
        request.spec.argv[0] = "/bad\0".into();
        assert_eq!(request.validate().err(), Some(SpecError::Strings));
    }

    #[test]
    fn accepts_a_bare_oci_program_without_relaxing_static_or_relative_paths() {
        let mut request = valid();
        request.spec.argv[0] = "sleep".into();
        assert_eq!(request.spec.validate().err(), Some(SpecError::Path));
        assert!(request.validate_oci().is_ok());
        let mut request = valid();
        request.spec.argv[0] = "bin/sleep".into();
        assert_eq!(request.validate_oci().err(), Some(SpecError::Path));
    }

    #[test]
    fn admits_storage_program_size_only_as_a_bounded_ordinary_oci_argument() {
        let mut request = valid();
        request.spec.argv.push("x".repeat(2121));
        assert_eq!(request.spec.validate().err(), Some(SpecError::Strings));
        assert!(request.spec.validate_exec().is_ok());
        request.spec.argv[1] = "x".repeat(4097);
        assert_eq!(request.spec.validate_exec().err(), Some(SpecError::Strings));
        request.spec.argv[1] = "x".repeat(4096);
        request.spec.env = vec![format!("NAME={}", "x".repeat(1024))];
        assert_eq!(request.spec.validate_exec().err(), Some(SpecError::Strings));
    }

    #[test]
    fn long_commands_are_bounded_and_scoped_to_live_builds() {
        let mut spec = valid().spec;
        spec.argv = vec!["/bin/sh".into(), "-c".into(), "x".repeat(12 * 1024)];
        assert_eq!(spec.validate().err(), Some(SpecError::Strings));
        spec.build_snapshot = Some(crate::build_snapshot::Snapshot {
            id: "longRun".into(),
            device: 1,
            inode: 1,
            bundle_policy: true,
            live_worker: true,
            supplementary_groups: None,
        });
        assert!(spec.validate().is_ok());
        spec.argv[2] = "x".repeat(MAX_BUILD_VALUE_BYTES + 1);
        assert_eq!(spec.validate().err(), Some(SpecError::Strings));
        spec.argv[2] = "\u{1}".repeat(MAX_BUILD_VALUE_BYTES);
        assert_eq!(spec.validate().err(), Some(SpecError::Strings));
        spec.argv[2] = "x".repeat(MAX_BUILD_VALUE_BYTES);
        spec.env = vec![
            format!("A={}", "x".repeat(MAX_BUILD_VALUE_BYTES - 2)),
            "B=x".into(),
        ];
        assert_eq!(spec.validate().err(), Some(SpecError::Strings));
    }

    #[test]
    fn oci_process_accepts_long_option_lists_within_the_wire_budget() {
        let mut spec = valid().spec;
        spec.argv.extend((0..50).map(|i| format!("option{i}")));
        assert!(spec.validate_exec().is_ok());
        assert_eq!(spec.validate().err(), Some(SpecError::Strings));
        spec.argv.resize(MAX_OCI_ARGUMENTS + 1, "x".into());
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Strings));
    }

    #[test]
    fn binds_require_distinct_owned_leases_and_safe_nonoverlapping_targets() {
        let mut spec = valid().spec;
        spec.uid = 0;
        spec.gid = 0;
        spec.binds = ["/app/data", "/app/keys", "/app/skills"]
            .into_iter()
            .enumerate()
            .map(|(i, target)| BindMount {
                target: target.into(),
                lease: format!("{i:032x}"),
                read_only: false,
                file: false,
            })
            .collect();
        assert!(spec.validate_exec().is_ok());
        assert_eq!(spec.validate().err(), Some(SpecError::Volume));
        spec.volume = Some(VolumeMount {
            name: "postgres_data".into(),
            inode: 1,
            target: "/var/lib/postgresql".into(),
            read_only: false,
            docker_copy_up: None,
        });
        assert!(spec.validate_exec().is_ok());
        spec.volume.as_mut().unwrap().target = "/app".into();
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
        spec.volume = None;
        let original = spec.binds.clone();
        for target in [
            "/",
            "/proc/self",
            "/dev",
            "/sys/a",
            "/run/conjet/a",
            "/app/../etc",
            "/app/data",
            "/app/data/nested",
        ] {
            spec.binds = original.clone();
            spec.binds[1].target = target.into();
            assert_eq!(
                spec.validate_exec().err(),
                Some(SpecError::Volume),
                "{target}"
            );
        }
        spec.binds = original;
        spec.binds[1].lease = spec.binds[0].lease.clone();
        assert_eq!(spec.validate_exec().err(), Some(SpecError::Volume));
    }

    #[test]
    fn rejects_unbounded_and_unsupported_resources() {
        let mut request = valid();
        request.spec.limits.pids = 0;
        assert_eq!(request.validate().err(), Some(SpecError::Resources));
        let mut request = valid();
        request.spec.network = "host".into();
        assert_eq!(request.validate().err(), Some(SpecError::Network));
        let mut request = valid();
        request.spec.uid = ID_MAP_WIDTH;
        assert_eq!(request.validate().err(), Some(SpecError::Identity));
    }

    #[test]
    fn permits_independent_docker_resource_omissions_with_explicit_authority() {
        let mut request = valid();
        request.spec.docker_resource_defaults = true;
        request.spec.limits = ResourceLimits {
            memory_bytes: 128 * 1024 * 1024,
            pids: 0,
            cpu_millicores: 0,
            cpu_bandwidth: None,
            cpu_affinity: None,
            memory_reservation_bytes: 0,
            memory_swap_bytes: None,
        };
        assert!(request.spec.validate().is_ok());
        request.spec.limits.memory_bytes = MAX_MEMORY_BYTES + 1;
        assert_eq!(request.validate().err(), Some(SpecError::Resources));
    }

    #[test]
    fn validates_namespace_root_but_keeps_build_fixture_identity() {
        let mut request = valid();
        request.spec.uid = 0;
        request.spec.gid = 0;
        assert!(request.spec.validate().is_ok());
        request.spec.build_snapshot = Some(crate::build_snapshot::Snapshot {
            id: "fixture".into(),
            device: 1,
            inode: 1,
            bundle_policy: true,
            live_worker: false,
            supplementary_groups: None,
        });
        assert_eq!(request.spec.validate().err(), Some(SpecError::Identity));
    }

    #[test]
    fn redis_bootstrap_requires_the_pinned_process_and_owned_writable_volume() {
        let mut request = valid();
        request.spec.image_digest = REDIS_CONFIG.into();
        request.spec.argv = [
            "docker-entrypoint.sh",
            "redis-server",
            "--appendonly",
            "yes",
            "--appendfsync",
            "always",
        ]
        .map(String::from)
        .to_vec();
        request.spec.env = vec![
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into(),
            "REDIS_VERSION=7.4.12".into(),
        ];
        request.spec.cwd = "/data".into();
        request.spec.uid = 0;
        request.spec.gid = 0;
        request.spec.volume = Some(VolumeMount {
            name: "redis-cache".into(),
            target: "/data".into(),
            inode: 14,
            read_only: false,
            docker_copy_up: None,
        });
        request.spec.redis_bootstrap = true;
        assert!(request.spec.validate_exec().is_ok());
        let mut extra = request.spec.clone();
        extra.volumes.push(volume("/extra"));
        assert_eq!(extra.validate_exec().err(), Some(SpecError::Identity));

        let mut different_entrypoint = request.spec.clone();
        different_entrypoint.argv[0] = "/bin/sh".into();
        assert_eq!(
            different_entrypoint.validate_exec().err(),
            Some(SpecError::Identity)
        );

        let mut different_image = request.spec.clone();
        different_image.image_digest = valid().spec.image_digest;
        assert_eq!(
            different_image.validate_exec().err(),
            Some(SpecError::Identity)
        );

        request.spec.volume.as_mut().unwrap().read_only = true;
        assert_eq!(request.validate_oci().err(), Some(SpecError::Identity));
    }

    #[test]
    fn buildkit_worker_requires_the_pinned_native_runtime_and_writable_cache() {
        let mut spec = valid().spec;
        spec.buildkit_worker = true;
        spec.image_digest = BUILDKIT_CONFIG.into();
        spec.argv = BUILDKIT_NATIVE_ARGS
            .iter()
            .map(ToString::to_string)
            .collect();
        spec.cwd = "/".into();
        spec.uid = 0;
        spec.gid = 0;
        spec.env = vec![BUILDKIT_PATH.into()];
        spec.volume = Some(VolumeMount {
            name: "buildx_buildkit_worker_state".into(),
            target: "/var/lib/buildkit".into(),
            inode: 14,
            read_only: false,
            docker_copy_up: None,
        });
        let validate = |spec| LaunchRequest { spec, ..valid() }.validate_oci();
        assert!(validate(spec.clone()).is_ok());
        let mut translated = spec.clone();
        translated.argv.push(BUILDKIT_REGISTRY_CONFIG.into());
        translated
            .argv
            .extend(BUILDKIT_QEMU_PLATFORMS.map(String::from));
        translated.argv.push(BUILDKIT_NETWORK_ENTITLEMENT.into());
        assert!(validate(translated.clone()).is_ok());
        translated.argv.remove(BUILDKIT_NATIVE_ARGS.len() + 1);
        assert_eq!(validate(translated).err(), Some(SpecError::Identity));
        let mut extra = spec.clone();
        extra.volumes.push(volume("/extra"));
        assert!(!extra.can_start_buildkit());
        assert_eq!(validate(extra).err(), Some(SpecError::Identity));
        let mut overlay = spec.clone();
        overlay.argv[BUILDKIT_SNAPSHOTTER_ARG] = Snapshotter::Overlay.worker_arg().into();
        assert!(validate(overlay.clone()).is_ok());
        overlay.argv[BUILDKIT_SNAPSHOTTER_ARG] = "--oci-worker-snapshotter=auto".into();
        assert_eq!(validate(overlay).err(), Some(SpecError::Identity));

        let mut control = spec.clone();
        control.set_exec_argv(["buildctl", "debug", "workers"].map(String::from).to_vec());
        assert!(control.buildkit_worker);
        assert!(control.validate_exec().is_ok());
        control.volumes.push(volume("/extra"));
        assert_eq!(control.validate_exec().err(), Some(SpecError::Identity));

        let mut observer = spec.clone();
        observer.set_exec_argv(
            ["/bin/sh", "-c", "cat /sys/fs/cgroup/cpu.stat"]
                .map(String::from)
                .to_vec(),
        );
        assert!(!observer.buildkit_worker);
        assert!(observer.validate_exec().is_ok());

        let mut changed = spec.clone();
        changed.argv.push("--oci-worker-binary=runc".into());
        assert_eq!(validate(changed).err(), Some(SpecError::Identity));

        let mut changed = spec.clone();
        changed.image_digest = valid().spec.image_digest;
        assert_eq!(validate(changed).err(), Some(SpecError::Identity));

        spec.volume.as_mut().unwrap().read_only = true;
        assert_eq!(validate(spec).err(), Some(SpecError::Identity));
    }

    #[test]
    fn rejects_extra_oci_options_and_ambiguous_environment() {
        let mut request = valid();
        request.spec.env.push("LANG=override".into());
        assert_eq!(request.validate().err(), Some(SpecError::Environment));
        let mut input = serde_json::to_value(valid()).unwrap();
        input["spec"]["mounts"] = serde_json::json!([]);
        assert!(serde_json::from_value::<LaunchRequest>(input).is_err());
    }

    #[test]
    fn only_matching_secondary_service_aliases_can_overlap() {
        let first = ["project-app-1", "app"].map(String::from);
        let second = ["project-app-2", "app"].map(String::from);
        assert!(valid_service_alias("project", &first[0], &first[1]));
        assert!(!valid_service_alias("project", "project-app-01", "app"));
        assert!(!network_aliases_conflict(
            &first,
            Some("project"),
            &second,
            Some("project")
        ));
        assert!(network_aliases_conflict(
            &first,
            None,
            &second,
            Some("project")
        ));
        assert!(network_aliases_conflict(
            &first,
            Some("project"),
            &second,
            Some("other")
        ));
        assert!(network_aliases_conflict(
            &first,
            Some("project"),
            &first,
            Some("project")
        ));
    }
}
