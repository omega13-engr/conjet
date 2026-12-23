use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::build_snapshot::mounts::LiveMounts;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::bridge_ipam::{AssignedAddresses, BridgeIpam};
use crate::handshake::{hex, random};
use crate::image_store::{self, ConnectionId};
use crate::intent::{DIRECTORY, Intent};
use crate::output::{Capture, drain};
use crate::prepared::{
    CANCEL, ClaimError, RELEASE, SLOT_MEMORY_LIMIT, SLOT_TTL, Slot, signal_command,
};
use crate::socket::Stream;
use crate::spec::{BridgeAttachment, BridgeScope, LaunchRequest, LaunchSpec, ValidatedLaunch};
use crate::wire::{Frame, Kind, WireError, write_error};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    executable_sha256: String,
    architecture: String,
    os: String,
}

#[derive(Deserialize)]
struct BenchmarkManifest {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    annotations: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Handle {
    boot_id: String,
    workload_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Control {
    handle: Handle,
    budget_ms: u64,
    signal: Option<u8>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    handle: Handle,
    budget_ms: u64,
    spec: LaunchSpec,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryRequest {
    boot_id: String,
    budget_ms: u64,
    pressure: Option<bool>,
    core_grant: Option<crate::core_admission::Admission>,
    #[serde(default)]
    core_only: bool,
    #[serde(default)]
    watch_pending: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    handle: Handle,
    budget_ms: u64,
    after_revision: u64,
    #[serde(default)]
    terminal_output: bool,
    live_output: Option<OutputCursors>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputCursors {
    stdout: usize,
    stderr: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    handle: Handle,
    budget_ms: u64,
    stream: String,
    offset: usize,
    max_bytes: usize,
    #[serde(default)]
    follow: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exec {
    handle: Handle,
    budget_ms: u64,
    #[serde(default)]
    retain_timeout_output: bool,
    #[serde(default)]
    observe_service_cache: bool,
    argv: Vec<String>,
    #[serde(default)]
    overrides: crate::spec::ExecOverrides,
    #[serde(default)]
    tty: bool,
    #[serde(default)]
    console_id: Option<String>,
    #[serde(default)]
    console_size: Option<[u16; 2]>,
    #[serde(default)]
    stdin: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessList {
    handle: Handle,
    budget_ms: u64,
    after: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecResize {
    handle: Handle,
    budget_ms: u64,
    console_id: String,
    height: u16,
    width: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecStream {
    handle: Handle,
    budget_ms: u64,
    argv: Vec<String>,
    #[serde(default)]
    overrides: crate::spec::ExecOverrides,
    #[serde(default)]
    console: Option<crate::wire::ExecConsole>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspect {
    budget_ms: u64,
    #[serde(default)]
    workload: Option<Handle>,
    #[serde(default)]
    include_builds: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecOutput {
    boot_id: String,
    budget_ms: u64,
    output_id: String,
    stream: String,
    offset: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageCopy {
    boot_id: String,
    digest: String,
    budget_ms: u64,
    operation: crate::workload_copy::Operation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkloadCopy {
    boot_id: String,
    handle: Handle,
    budget_ms: u64,
    operation: crate::workload_copy::Operation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContainerExport {
    handle: Handle,
    budget_ms: u64,
    #[serde(default)]
    commit: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyDownload {
    handle: Handle,
    budget_ms: u64,
    path: String,
    identity: crate::workload_copy::Identity,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopyUpload {
    handle: Handle,
    budget_ms: u64,
    archive: crate::workload_copy::UploadSpec,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkloadInput {
    handle: Handle,
    budget_ms: u64,
    data: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageAccount {
    boot_id: String,
    image_digest: String,
    account: crate::spec::Account,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NetworkRequest {
    boot_id: String,
    budget_ms: u64,
    operation: NetworkOperation,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct OverlayMember {
    scope: BridgeScope,
    plan: crate::bridge_ipam::AddressPlan,
}

struct OverlayRuntime {
    scopes: [BridgeScope; 3],
    fabric: crate::bridge_fixture::overlay::OverlayFabric,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum NetworkOperation {
    LinkOverlay {
        vni: u32,
        members: [OverlayMember; 3],
    },
    UnlinkOverlay {
        vni: u32,
    },
    InspectOverlay {
        vni: u32,
    },
    Connect {
        handle: Handle,
        #[serde(default)]
        alias: Option<String>,
        #[serde(default)]
        aliases: Vec<String>,
        #[serde(default)]
        alias_project: Option<String>,
        #[serde(default)]
        scope: Option<BridgeScope>,
        #[serde(default)]
        ipam: Option<BridgeIpam>,
    },
    Disconnect {
        handle: Handle,
        #[serde(default)]
        scope: Option<BridgeScope>,
    },
    ReplaceAliases {
        handle: Handle,
        changes: Vec<AliasChange>,
    },
    Remove {
        #[serde(default)]
        scope: Option<BridgeScope>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AliasChange {
    scope: BridgeScope,
    expected: Vec<String>,
    names: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dial {
    handle: Handle,
    budget_ms: u64,
    port: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CgroupControl {
    handle: Handle,
    budget_ms: u64,
    operation: crate::wire::WorkloadControl,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VolumeRequest {
    boot_id: String,
    budget_ms: u64,
    operation: VolumeOperation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildSnapshotRequest {
    boot_id: String,
    budget_ms: u64,
    id: String,
    #[serde(default)]
    verify_bundle: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildRuntimeRequest {
    boot_id: String,
    id: String,
    operation: BuildOperation,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum BuildOperation {
    Run,
    Status { stdout: usize, stderr: usize },
    Input { data: Option<String> },
    Kill,
    Delete,
}

#[derive(Default)]
struct BuildRuntime {
    active: Vec<ActiveBuild>,
    sequence: u64,
    deleted: Vec<(Option<String>, String)>,
}

struct ActiveBuild {
    open_stdin: bool,
    offsets: [usize; 2],
    id: String,
    handle: Handle,
    owner: Option<String>,
}

struct WorkerBuild {
    owner: String,
    frontend: bool,
    volume: crate::spec::VolumeMount,
    mounts: LiveMounts,
}

struct HelperLaunch {
    spec: String,
    namespace_targets: crate::namespace_mount::PinnedTargets,
    initial_files: Vec<crate::initial_files::InitialFile>,
    open_stdin: bool,
    tty: bool,
    live_mounts: Option<LiveMounts>,
    build_owner: Option<String>,
}

const BUILD_GENERATIONS: usize = 256;
const BUILD_SEQUENCE_BASE: u64 = 1 << 63;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum VolumeOperation {
    List {
        #[serde(default)]
        details: bool,
    },
    Create {
        name: String,
        #[serde(default)]
        labels: crate::volume_disk::VolumeLabels,
    },
    Inspect {
        name: String,
    },
    Remove {
        name: String,
        #[serde(default)]
        measure: bool,
    },
    RemoveLayer {
        id: String,
        #[serde(default)]
        measure: bool,
    },
}

impl VolumeOperation {
    fn execute(self, expires: Instant) -> Reply {
        use crate::volume_disk::guest as volumes;
        if !volumes::available() {
            return Err(("unsupported_option", "native volume disk is not configured"));
        }
        let error = |error: io::Error| match error.kind() {
            io::ErrorKind::InvalidInput => ("malformed", "invalid native volume name"),
            io::ErrorKind::NotFound => ("not_found", "native volume is absent"),
            io::ErrorKind::StorageFull => ("capacity", "native volume storage is full"),
            _ => ("storage_failed", "native volume operation failed"),
        };
        let response = match self {
            Self::List { details: false } => json!({"volumes": volumes::names().map_err(error)?}),
            Self::List { details: true } => {
                let entries = volumes::names()
                    .map_err(error)?
                    .iter()
                    .map(|name| volumes::inspect(name))
                    .collect::<io::Result<Vec<_>>>()
                    .map_err(error)?;
                json!({"volumes": entries})
            }
            Self::Create { name, labels } => json!(volumes::create(&name, &labels).map_err(error)?),
            Self::Inspect { name } => json!(volumes::inspect(&name).map_err(error)?),
            Self::Remove {
                name,
                measure: true,
            } => {
                let bytes = volumes::remove_measured(&name, expires).map_err(error)?;
                json!({"removed": true, "bytes": bytes})
            }
            Self::Remove {
                name,
                measure: false,
            } => {
                volumes::remove(&name).map_err(error)?;
                json!({"removed": true})
            }
            Self::RemoveLayer { id, measure } => {
                let bytes = crate::workload_layers::remove(&id, measure.then_some(expires))
                    .map_err(|failure| match failure.kind() {
                        io::ErrorKind::WouldBlock => ("in_use", "native workload layer is in use"),
                        _ => error(failure),
                    })?;
                json!({"removed": true, "bytes": bytes})
            }
        };
        Ok((Kind::Volume, response))
    }
}

const OUTPUT_CHUNK_LIMIT: usize = 8192;
const OCI_CONCURRENCY: usize = crate::core_admission::CAPACITY;
const OCI_RECORDS: usize = 24;

fn output_chunk(output: &Capture, offset: usize, limit: usize, terminal: bool) -> Value {
    let next = (offset + limit).min(output.bytes.len());
    json!({
        "offset": offset, "next_offset": next,
        "data": base64::engine::general_purpose::STANDARD.encode(&output.bytes[offset..next]),
        "eof": terminal && next == output.bytes.len(),
        "dropped_bytes": output.dropped,
    })
}

fn output_bundle(record: &Record, stdout: usize, stderr: usize, terminal: bool) -> Value {
    let stdout_limit = (record.stdout.bytes.len() - stdout).min(OUTPUT_CHUNK_LIMIT);
    json!({
        "stdout":output_chunk(&record.stdout, stdout, stdout_limit, terminal),
        "stderr":output_chunk(&record.stderr, stderr, OUTPUT_CHUNK_LIMIT - stdout_limit, terminal),
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Phase {
    Accepted,
    Preparing,
    ChildCreated,
    PreparedReady,
    Claimed,
    Running,
    Exiting,
    Cleaning,
    Removed,
    CleanupFailed,
}

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Preparing => "preparing",
            Self::ChildCreated => "child_created",
            Self::PreparedReady => "prepared_ready",
            Self::Claimed => "claimed",
            Self::Running => "running",
            Self::Exiting => "exiting",
            Self::Cleaning => "cleaning",
            Self::Removed => "removed",
            Self::CleanupFailed => "cleanup_failed",
        }
    }

    fn terminal(self) -> bool {
        matches!(self, Self::Removed | Self::CleanupFailed)
    }
}

#[derive(Clone)]
struct NetworkAttachment {
    scope: BridgeScope,
    interface: u8,
    route_priority: u32,
    aliases: Vec<String>,
    alias_project: Option<String>,
    ipam: Option<BridgeIpam>,
    address: Option<AssignedAddresses>,
}

struct Record {
    handle: Handle,
    sequence: u64,
    body: [u8; 32],
    image_digest: String,
    exec_context: Option<(LaunchSpec, OwnedFd)>,
    pid: Option<i32>,
    phase: Phase,
    revision: u64,
    exec: &'static str,
    exit: Option<Value>,
    helper_failed: bool,
    root_mount_ns: Option<u64>,
    network_cleanup: &'static str,
    network_enabled: bool,
    networks: Vec<NetworkAttachment>,
    trace: Option<Trace>,
    slot: Option<Slot>,
    slot_expires: Option<Instant>,
    slot_expired: bool,
    memory_limit_bytes: u64,
    volumes: Vec<crate::spec::VolumeMount>,
    bind_leases: Vec<String>,
    build_snapshot: Option<crate::build_snapshot::Snapshot>,
    build_runtime_owned: bool,
    build_parent: Option<String>,
    buildkit_worker: bool,
    ran_build: bool,
    buildkit_registry: bool,
    service_cgroup: bool,
    cache: crate::memory::ServiceCache,
    core_admission_deadline: Option<Instant>,
    cancelled: bool,
    terminate_requested: Option<u8>,
    control: Option<UnixStream>,
    input: Option<fs::File>,
    stdout: Capture,
    stderr: Capture,
}

struct Trace {
    admitted: Instant,
    events: BTreeMap<&'static str, u128>,
    core: bool,
}

impl Record {
    fn worker_cache(&self) -> Option<&crate::spec::VolumeMount> {
        match self.volumes.as_slice() {
            [cache] if self.buildkit_worker => Some(cache),
            _ => None,
        }
    }

    fn cgroup_path(&self, oci: bool) -> std::path::PathBuf {
        let id = &self.handle.workload_id;
        if let Some(owner) = &self.build_parent {
            return crate::kernel_fixture::build_cgroup_path(owner).join(id);
        }
        if self.buildkit_worker {
            return crate::kernel_fixture::build_cgroup_path(id);
        }
        crate::kernel_fixture::cgroup_scope(id, self.slot.is_some(), oci, self.service_cgroup)
    }

    fn pending_core_admission(&self, now: Instant) -> bool {
        self.phase == Phase::Accepted
            && self.terminate_requested.is_none()
            && self
                .core_admission_deadline
                .is_some_and(|deadline| now < deadline)
    }

    fn change(&mut self, phase: Phase) {
        self.phase = phase;
        self.revision += 1;
        self.mark(phase.name());
    }

    fn mark(&mut self, milestone: &'static str) {
        self.mark_at(milestone, self.trace.as_ref().map(|_| Instant::now()));
    }

    fn mark_at(&mut self, milestone: &'static str, time: Option<Instant>) {
        if let (Some(trace), Some(time)) = (&mut self.trace, time) {
            trace.events.insert(
                milestone,
                time.saturating_duration_since(trace.admitted).as_nanos(),
            );
        }
    }

    fn state(&self) -> Value {
        let mut state = json!({
            "handle": self.handle, "revision": self.revision, "phase": self.phase.name(),
            "exec": self.exec, "exit": self.exit, "helper_failed": self.helper_failed,
            "root_mount_ns": self.root_mount_ns,
            "network_cleanup": self.network_cleanup,
            "cleanup": match self.phase {
                Phase::Removed => "complete",
                Phase::CleanupFailed => "failed",
                _ => "pending",
            }
        });
        if self.phase == Phase::Running
            && let Some(pid) = self.pid
        {
            state["pid"] = json!(pid);
        }
        if let Some(trace) = &self.trace
            && (!trace.core || self.phase.terminal())
        {
            state["guest_phase_ns"] = json!(trace.events);
            if trace.core {
                state["trace_sequence"] = json!(self.sequence);
            }
        }
        if let Some(snapshot) = &self.build_snapshot {
            state["build_snapshot"] = json!(snapshot);
        }
        if let Some(address) = self.primary_network().and_then(|entry| entry.address) {
            state["network_address"] = json!(address.address);
            state["network_addresses"] = Value::Array(
                self.networks
                    .iter()
                    .filter_map(|entry| {
                        entry.address.map(|assigned| {
                            let mut endpoint = json!(assigned);
                            endpoint["scope"] = json!(entry.scope);
                            endpoint
                        })
                    })
                    .collect(),
            );
        }
        if let Some(slot) = &self.slot {
            state["prepared_claimed"] = json!(slot.claimed());
            state["prepared_expired"] = json!(self.slot_expired);
        }
        state
    }

    fn primary_network(&self) -> Option<&NetworkAttachment> {
        self.networks
            .iter()
            .filter(|entry| entry.address.is_some())
            .min_by_key(|entry| entry.route_priority)
    }

    fn cancel(&mut self) {
        if self.cancelled || self.phase.terminal() {
            return;
        }
        self.cancelled = true;
        if let Some(slot) = &mut self.slot {
            slot.discard();
        }
        if let Some(control) = &mut self.control {
            let _ = control.write_all(&[CANCEL]);
        }
        if matches!(
            self.phase,
            Phase::Accepted
                | Phase::Preparing
                | Phase::ChildCreated
                | Phase::PreparedReady
                | Phase::Claimed
                | Phase::Running
        ) {
            self.change(Phase::Exiting);
        }
    }

    fn terminate(&mut self, signal: u8) -> io::Result<()> {
        if self.cancelled || self.terminate_requested.is_some() || self.phase.terminal() {
            return Ok(());
        }
        if let Some(control) = &mut self.control {
            control.write_all(&[signal_command(signal)])?;
        }
        self.terminate_requested = Some(signal);
        Ok(())
    }
}

#[derive(Default)]
struct Ledger {
    images: image_store::Store,
    copies: crate::workload_copy::Store,
    highest_sequence: u64,
    service_exit_pending: bool,
    closing: bool,
    waiting: usize,
    core_watcher: bool,
    records: VecDeque<Record>,
    pressure: bool,
    pressure_helper: Option<crate::pressure_fixture::Canary>,
    evictions: u64,
    exec_active: bool,
    exec_terminals: Vec<(Handle, String, crate::pty::Master)>,
    exec_streams: usize,
    exec_output: Option<PendingExecOutput>,
    archive_downloads: usize,
}

struct PendingExecOutput {
    id: String,
    owner: ConnectionId,
    streams: [Capture; 2],
    offsets: [usize; 2],
    expires: Instant,
}

fn live_datagram_scope(ledger: &Ledger, handle: &Handle) -> Option<crate::spec::BridgeScope> {
    if ledger.closing {
        return None;
    }
    ledger
        .record(&handle.workload_id)
        .filter(|record| {
            record.handle == *handle
                && record.phase == Phase::Running
                && !record.cancelled
                && record.terminate_requested.is_none()
        })
        .and_then(Record::primary_network)
        .map(|entry| entry.scope)
}

impl Ledger {
    fn namespace_owner(&self, handle: &Handle, shareable_ipc: bool) -> Result<OwnedFd, Failure> {
        self.record(&handle.workload_id)
            .filter(|record| {
                record.handle == *handle
                    && record.phase == Phase::Running
                    && !record.cancelled
                    && record.terminate_requested.is_none()
            })
            .and_then(|record| record.exec_context.as_ref())
            .filter(|(spec, _)| {
                !shareable_ipc || spec.namespaces.ipc == crate::namespaces::IpcNamespace::Shareable
            })
            .ok_or((
                "namespace_unavailable",
                "owned workload namespace is no longer joinable",
            ))?
            .1
            .try_clone()
            .map_err(|_| {
                (
                    "namespace_unavailable",
                    "could not retain owned workload namespace",
                )
            })
    }

    fn archive_target(&self, handle: &Handle) -> Result<&(LaunchSpec, OwnedFd), Failure> {
        if self.closing {
            return Err(("busy", "native archive service is draining"));
        }
        let record = self
            .record(&handle.workload_id)
            .filter(|record| record.handle == *handle)
            .ok_or(("not_found", "unknown native workload"))?;
        if record.phase == Phase::Running
            && !record.cancelled
            && record.terminate_requested.is_none()
            && let Some(target) = &record.exec_context
        {
            return Ok(target);
        }
        Err(("not_running", "archive requires a running native workload"))
    }

    fn build_worker(&self, cgroup: &str) -> Option<&Record> {
        self.active().find(|record| {
            let id = &record.handle.workload_id;
            record.buildkit_worker
                && record.phase == Phase::Running
                && !record.cancelled
                && record.terminate_requested.is_none()
                && cgroup == format!("conjet-native-{id}/workloads/active/{id}/{id}")
        })
    }

    fn exec_target(
        &self,
        handle: &Handle,
        argv: Vec<String>,
        overrides: &crate::spec::ExecOverrides,
    ) -> Result<(LaunchSpec, OwnedFd, [u8; 16]), Failure> {
        let record = self
            .record(&handle.workload_id)
            .filter(|record| record.handle == *handle)
            .ok_or(("stale_generation", "native exec workload is not owned"))?;
        if matches!(
            record.phase,
            Phase::Accepted | Phase::Preparing | Phase::ChildCreated
        ) {
            return Err(("preparing", "native exec target is still starting"));
        }
        let (spec, pidfd) = record
            .exec_context
            .as_ref()
            .filter(|_| record.phase == Phase::Running)
            .ok_or(("not_running", "native exec requires a live OCI process"))?;
        let mut spec = spec.clone();
        spec.set_exec_argv(argv);
        if spec.buildkit_worker && !overrides.is_empty() {
            return Err((
                "invalid_spec",
                "cannot override BuildKit control exec defaults",
            ));
        }
        spec.apply_exec_overrides(overrides)
            .and_then(|()| spec.validate_exec())
            .map_err(|_| ("invalid_spec", "invalid native exec process options"))?;
        let pidfd = pidfd
            .try_clone()
            .map_err(|_| ("busy", "cannot retain native exec target"))?;
        let id = crate::handshake::unhex(&handle.workload_id)
            .map_err(|_| ("malformed", "invalid native workload ID"))?;
        Ok((spec, pidfd, id))
    }

    fn complete_exec(
        &mut self,
        result: crate::exec_fixture::ExecResult,
        connection: ConnectionId,
        retain_timeout_output: bool,
    ) -> Reply {
        if result.code.is_none() && !retain_timeout_output {
            return Err(("deadline_exceeded", "native exec exceeded its deadline"));
        }
        let [stdout, stderr] = &result.streams;
        let exit = result.code.unwrap_or(-1);
        if stdout.bytes.len() + stderr.bytes.len() <= OUTPUT_CHUNK_LIMIT {
            return Ok((
                Kind::Exec,
                json!({
                    "exit_code":exit,
                    "stdout":output_chunk(stdout, 0, OUTPUT_CHUNK_LIMIT, true),
                    "stderr":output_chunk(stderr, 0, OUTPUT_CHUNK_LIMIT, true),
                }),
            ));
        }
        let id = hex(&random::<16>().map_err(|_| ("busy", "secure exec output ID unavailable"))?);
        let sizes =
            |stream: &Capture| json!({"bytes":stream.bytes.len(),"dropped_bytes":stream.dropped});
        let reply = json!({"exit_code":exit, "output_id":id, "stdout":sizes(stdout), "stderr":sizes(stderr)});
        self.exec_output = Some(PendingExecOutput {
            id,
            owner: connection,
            streams: result.streams,
            offsets: [0; 2],
            expires: Instant::now() + Duration::from_secs(5),
        });
        Ok((Kind::Exec, reply))
    }

    fn read_exec_output(&mut self, request: ExecOutput, connection: ConnectionId) -> Reply {
        let stream = match request.stream.as_str() {
            "stdout" => 0,
            "stderr" => 1,
            _ => return Err(("malformed", "invalid exec output stream")),
        };
        let output = self
            .exec_output
            .as_mut()
            .filter(|output| output.owner == connection && output.id == request.output_id)
            .ok_or((
                "not_found",
                "exec output does not belong to this connection",
            ))?;
        let data = &output.streams[stream];
        if request.offset != output.offsets[stream] || request.offset >= data.bytes.len() {
            return Err(("malformed", "invalid exec output offset"));
        }
        let reply = output_chunk(data, request.offset, OUTPUT_CHUNK_LIMIT, true);
        output.offsets[stream] = (request.offset + OUTPUT_CHUNK_LIMIT).min(data.bytes.len());
        if output
            .streams
            .iter()
            .zip(output.offsets)
            .all(|(data, offset)| data.bytes.len() == offset)
        {
            self.exec_output = None;
        }
        Ok((Kind::ExecOutput, reply))
    }

    fn record(&self, id: &str) -> Option<&Record> {
        self.records
            .iter()
            .find(|record| record.handle.workload_id == id)
    }

    fn record_mut(&mut self, id: &str) -> Option<&mut Record> {
        self.records
            .iter_mut()
            .find(|record| record.handle.workload_id == id)
    }

    fn active(&self) -> impl Iterator<Item = &Record> {
        self.records
            .iter()
            .filter(|record| record.phase != Phase::Removed)
    }

    fn memory_snapshot(&self, oci: bool) -> Value {
        let available = crate::memory::available_bytes();
        let mut snapshot = json!({
            "active": null, "prepared": null,
            "pressure": self.pressure || crate::memory::pressures_reserve(available),
            "requested_pressure": self.pressure, "available_bytes": available,
            "prepared_floor_bytes": crate::memory::MIN_AVAILABLE_BYTES,
            "pressure_evictions": self.evictions,
        });
        let mut active_workloads = Vec::new();
        for record in self.active() {
            let prepared_scope = record.slot.is_some();
            let active = record.slot.as_ref().is_none_or(Slot::claimed);
            let path = record.cgroup_path(oci);
            let observed = crate::cgroups::observation(&path).ok();
            let mut state = json!({
                "handle": record.handle, "phase": record.phase.name(),
                "scope": if prepared_scope { "prepared" } else { "active" },
                "limit_bytes": record.memory_limit_bytes,
                "sample_valid": observed.is_some(),
                "current_bytes": observed.map(|(bytes, _)| bytes),
                "populated": observed.map(|(_, populated)| populated),
            });
            if oci && let Ok(id) = crate::handshake::unhex::<16>(&record.handle.workload_id) {
                let owner = record
                    .build_parent
                    .as_deref()
                    .unwrap_or(&record.handle.workload_id);
                let (mut mount, scope) = crate::kernel_fixture::cgroup_paths(owner, true);
                if record.buildkit_worker || record.build_parent.is_some() {
                    mount = crate::kernel_fixture::CORE_CGROUP_MOUNT.into();
                }
                let overlay = crate::sandbox_fixture::owned_path(id, true);
                state["paths"] = json!({
                    "cgroup_mount":mount,"cgroup_scope":scope,"overlay":overlay,
                    "overlay_present":overlay.is_dir(),"cgroup_directory":path,
                });
                if let Some(owner) = &record.build_parent {
                    state["accounted_by"] = json!(owner);
                }
                if let Ok((limits, active_pids)) =
                    crate::kernel_fixture::cgroup_effective_limits(&path)
                {
                    state["effective_limits"] = limits;
                    state["active_pids"] = json!(active_pids);
                }
            }
            if oci && active {
                active_workloads.push(state.clone());
            }
            snapshot[if active { "active" } else { "prepared" }] = state;
        }
        if oci {
            snapshot["active_workloads"] = json!(active_workloads);
        }
        snapshot
    }

    fn core_admission(
        &mut self,
        now: Instant,
        observing: bool,
    ) -> crate::core_admission::Observation {
        let owned = self.active().count();
        // A service is eligible for Core's measured working-set policy once its
        // process is running. Start, termination, cleanup and live guest calls
        // still hold the ordinary full-capacity admission policy.
        let idle_services =
            if self.exec_active || self.exec_streams > 0 || self.archive_downloads > 0 {
                0
            } else {
                self.active()
                    .filter(|record| {
                        record.service_cgroup
                            && record.phase == Phase::Running
                            && !record.cancelled
                            && record.terminate_requested.is_none()
                    })
                    .count()
            };
        let pending = self
            .records
            .iter_mut()
            .filter(|record| record.pending_core_admission(now))
            .map(|record| {
                if observing && let Some(trace) = &mut record.trace {
                    trace.events.entry("observed").or_insert_with(|| {
                        now.saturating_duration_since(trace.admitted).as_nanos()
                    });
                }
                crate::core_admission::Admission {
                    workload_id: record.handle.workload_id.clone(),
                    sequence: record.sequence,
                }
            })
            .collect();
        crate::core_admission::Observation {
            owned,
            idle_services,
            pending,
        }
    }

    fn has_pending_core_admission(&self, now: Instant) -> bool {
        self.records
            .iter()
            .any(|record| record.pending_core_admission(now))
    }

    fn grant_core_admission(
        &mut self,
        grant: crate::core_admission::Admission,
        boot: &str,
        now: Instant,
    ) -> Result<(), Failure> {
        let record = self
            .record_mut(&grant.workload_id)
            .filter(|record| record.handle.boot_id == boot && record.sequence == grant.sequence)
            .ok_or(("stale_generation", "Core admission identity changed"))?;
        if record.phase != Phase::Accepted
            || record.terminate_requested.is_some()
            || record
                .core_admission_deadline
                .is_none_or(|deadline| now >= deadline)
        {
            return Err(("not_pending", "workload has no live Core admission"));
        }
        record.core_admission_deadline = None;
        record.mark("granted");
        Ok(())
    }

    fn set_pressure(&mut self, pressure: bool) {
        self.pressure = pressure;
        if pressure {
            for record in self.records.iter_mut().filter(|record| {
                !record.phase.terminal()
                    && !record.cancelled
                    && record.slot.as_ref().is_some_and(|slot| !slot.claimed())
            }) {
                record.cancel();
                self.evictions = self.evictions.saturating_add(1);
            }
        }
    }

    fn set_pressure_fixture(&mut self, pressure: bool) -> io::Result<()> {
        if let Some(helper) = self.pressure_helper.as_mut() {
            if pressure && helper.running()? {
                return Ok(());
            }
            helper.close()?;
            self.pressure_helper = None;
        }
        if pressure {
            self.pressure_helper = Some(crate::pressure_fixture::Canary::start()?);
        }
        Ok(())
    }
}

pub(crate) struct FreshFixture {
    image_digest: String,
    benchmark_digest: Option<String>,
    native: bool,
    oci: bool,
    core_admission: bool,
    core_pressure_fixture: bool,
    lost_exec_reply: Option<AtomicBool>,
    trace_benchmark: bool,
    trace_core_latency: bool,
    bridge_available: bool,
    allow_crash: bool,
    intent: Intent,
    ledger: Mutex<Ledger>,
    layers: Option<crate::layer_service::Service>,
    build_runtime: Mutex<BuildRuntime>,
    activity: AtomicU64,
    daemon_cache: Mutex<crate::memory::DaemonCache>,
    // A pending accept can poll for 150 ms. Active relays check ownership
    // on every buffer and must be able to read it during that wait.
    build_registry: RwLock<Option<BuildRegistry>>,
    private_networks: Arc<
        Mutex<[Option<crate::bridge_fixture::NetworkOwner>; BridgeScope::SUBNET_COUNT as usize]>,
    >,
    private_resolvers: Mutex<BTreeMap<[u8; 16], crate::bridge_fixture::DnsServer>>,
    overlays: Mutex<BTreeMap<u32, OverlayRuntime>>,
    changed: Condvar,
}

struct BuildRegistry {
    owner: String,
    address: std::net::Ipv4Addr,
    listener: std::net::TcpListener,
    stop: Arc<crate::socket::Shutdown>,
}

// A published TCP stream can outlive its originating connection handler.
// Tie activity to the authenticated workload generation, including early I/O
// failures and cancellation, without holding the ledger while relaying data.
pub(crate) struct ServiceRelay<'a> {
    fresh: &'a FreshFixture,
    handle: Handle,
}

impl Drop for ServiceRelay<'_> {
    fn drop(&mut self) {
        let mut ledger = self.fresh.ledger.lock().expect("fresh ledger");
        if let Some(record) = ledger
            .record_mut(&self.handle.workload_id)
            .filter(|r| r.handle == self.handle)
        {
            record.cache.end();
        }
    }
}

pub(crate) struct ConnectionLease<'a> {
    pub(crate) fresh: &'a FreshFixture,
    pub(crate) id: ConnectionId,
}

impl Drop for ConnectionLease<'_> {
    fn drop(&mut self) {
        if let Some(layers) = &self.fresh.layers {
            layers.disconnect(self.id);
        }
        let mut ledger = self.fresh.ledger.lock().expect("fresh ledger");
        ledger.images.disconnect(self.id);
        ledger.copies.disconnect(self.id);
        if ledger
            .exec_output
            .as_ref()
            .is_some_and(|output| output.owner == self.id)
        {
            ledger.exec_output = None;
        }
    }
}

type Failure = (&'static str, &'static str);
type Reply = Result<(Kind, Value), Failure>;

fn archive_failure(error: io::Error) -> Failure {
    if let Some(publish) = error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<crate::workload_copy::PublishError>())
    {
        (publish.0, "native workload archive publication failed")
    } else if error.kind() == io::ErrorKind::NotFound {
        ("not_found", "native workload archive path was not found")
    } else {
        (
            "archive_rejected",
            "native workload archive path or file is unsupported",
        )
    }
}

fn bounded_file(path: &str, limit: u64) -> io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.uid() != 0 || info.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "fixture asset must be root-owned",
        ));
    }
    file.take(limit + 1).read_to_end(&mut buffer)?;
    if buffer.len() as u64 > limit {
        return Err(io::Error::other("fixture input exceeded its bound"));
    }
    Ok(buffer)
}

fn benchmark_image() -> Result<Option<String>, Box<dyn std::error::Error>> {
    let manifest = match bounded_file("/etc/conjet/benchmark-image.json", 8_192) {
        Ok(manifest) => manifest,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let descriptor: BenchmarkManifest = serde_json::from_slice(&manifest)?;
    let workload = bounded_file(
        crate::sandbox_fixture::BENCHMARK_EXECUTABLE,
        4 * 1024 * 1024,
    )?;
    let workload_sha = hex(&Sha256::digest(&workload));
    if descriptor.schema_version != 2
        || descriptor
            .annotations
            .get("dev.conjet.fixture.workload.sha256")
            != Some(&workload_sha)
    {
        return Err("benchmark executable does not match the staged OCI manifest".into());
    }
    Ok(Some(format!("sha256:{}", hex(&Sha256::digest(&manifest)))))
}

impl FreshFixture {
    pub(crate) fn open(
        allow_crash: bool,
        native: bool,
    ) -> Result<Arc<Self>, Box<dyn std::error::Error>> {
        if std::process::id() == 1 || unsafe { libc::getppid() } != 1 {
            return Err("fresh fixture requires a supervisor child of guest init".into());
        }
        let oci_marker = if native {
            match bounded_file("/etc/conjet/native-oci-image", 71) {
                Ok(marker) => Some(String::from_utf8(marker)?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            }
        } else {
            None
        };
        let oci = oci_marker.is_some();
        let core_admission = oci && Path::new(crate::core_admission::MARKER).try_exists()?;
        let core_pressure_fixture =
            core_admission && Path::new(crate::core_admission::PRESSURE_MARKER).try_exists()?;
        let lost_exec_reply = (core_admission
            && Path::new(crate::core_admission::LOST_EXEC_REPLY_MARKER).try_exists()?)
        .then(|| AtomicBool::new(false));
        let trace_core_latency =
            core_admission && Path::new(crate::core_admission::TRACE_MARKER).try_exists()?;
        let image_digest = if let Some(digest) = oci_marker {
            let hex = digest
                .strip_prefix("sha256:")
                .ok_or("invalid OCI config digest")?;
            crate::handshake::unhex::<32>(hex)?;
            let root = fs::symlink_metadata(crate::sandbox_fixture::OCI_ROOT)?;
            if !root.is_dir() || root.uid() != 0 || root.mode() & 0o022 != 0 {
                return Err("OCI root must be installed by the trusted guest image".into());
            }
            digest
        } else {
            let (spec_file, executable_file) = if native {
                (
                    "/etc/conjet/native-image.json",
                    crate::sandbox_fixture::NATIVE_EXECUTABLE,
                )
            } else {
                ("/etc/conjet/fresh-fixture-image.json", "/init")
            };
            let manifest = bounded_file(spec_file, 4_096)?;
            let image: Image = serde_json::from_slice(&manifest)?;
            let executable = bounded_file(executable_file, 4 * 1024 * 1024)?;
            if image.os != "linux"
                || image.architecture != "arm64"
                || image.executable_sha256 != hex(&Sha256::digest(&executable))
            {
                return Err("launch image identity differs from its verified input".into());
            }
            if native {
                format!("sha256:{}", image.executable_sha256)
            } else {
                format!("sha256:{}", hex(&Sha256::digest(&manifest)))
            }
        };
        let (benchmark_digest, trace_benchmark) = if native {
            (None, false)
        } else {
            let trace = match bounded_file("/etc/conjet/benchmark-timing", 2) {
                Ok(contents) if contents == b"1\n" => true,
                Ok(_) => return Err("invalid benchmark timing marker".into()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => return Err(error.into()),
            };
            (benchmark_image()?, trace)
        };
        let directory = Path::new(DIRECTORY);
        match fs::DirBuilder::new().mode(0o700).create(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let metadata = directory.symlink_metadata()?;
        if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o777 != 0o700 {
            return Err("fixture intent directory must be private to root".into());
        }
        let intent = Intent::open(directory);
        if intent.read()?.is_some() || (oci && !intent.scoped_inventory()?.is_empty()) {
            return Err("unresolved fresh workload intent".into());
        }
        // Reparent orphans from an interrupted helper here, while the live
        // supervisor still owns their workload intent and cgroup.
        crate::security::checked(unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) })?;
        let bridge_available = !native
            && Command::new("/init")
                .arg("--check-bridge-availability")
                .env_clear()
                .status()?
                .success();
        let layers = if oci && image_store::disk_store_enabled() {
            Some(crate::layer_service::Service::open()?)
        } else {
            None
        };
        let mut ledger = Ledger::default();
        if let Some(layers) = &layers {
            for (config, binding) in layers.bindings()? {
                ledger.images.register_layer(&config, &binding.chain);
            }
        }
        Ok(Arc::new(Self {
            image_digest,
            benchmark_digest,
            native,
            oci,
            core_admission,
            core_pressure_fixture,
            lost_exec_reply,
            trace_benchmark,
            trace_core_latency,
            bridge_available,
            allow_crash,
            intent,
            ledger: Mutex::new(ledger),
            layers,
            build_runtime: Mutex::default(),
            activity: AtomicU64::default(),
            daemon_cache: Mutex::default(),
            build_registry: RwLock::default(),
            private_networks: Default::default(),
            overlays: Default::default(),
            private_resolvers: Default::default(),
            changed: Condvar::new(),
        }))
    }

    fn note_activity(&self) {
        self.activity.fetch_add(1, Ordering::Release);
    }

    // Avoid contending with admissions. A busy lock also means the VM
    // cannot be confirmed idle. Drop all guards before reclaiming.
    fn idle_runtime(&self, worker: Option<(&Handle, Instant)>, epoch: u64) -> bool {
        if self.activity.load(Ordering::Acquire) != epoch
            || worker.is_some_and(|(_, expires)| Instant::now() >= expires)
            || !self.layers.as_ref().is_some_and(|layers| layers.idle())
        {
            return false;
        }
        let Ok(runtime) = self.build_runtime.try_lock() else {
            return false;
        };
        let Ok(ledger) = self.ledger.try_lock() else {
            return false;
        };
        let mut active = ledger.active();
        runtime.active.is_empty()
            && !ledger.closing
            && !ledger.pressure
            && !ledger.exec_active
            && ledger.archive_downloads == 0
            && !ledger.images.importing()
            && match (active.next(), worker) {
                (None, None) => true,
                (Some(record), Some((handle, _))) => {
                    record.handle == *handle
                        && record.phase == Phase::Running
                        && !record.cancelled
                        && record.terminate_requested.is_none()
                }
                _ => false,
            }
            && active.next().is_none()
            && self.activity.load(Ordering::Acquire) == epoch
    }

    pub(crate) fn is_oci(&self) -> bool {
        self.oci
    }

    pub(crate) fn has_core_admission(&self) -> bool {
        self.core_admission
    }

    pub(crate) fn is_native(&self) -> bool {
        self.native
    }

    pub(crate) fn bridge_available(&self) -> bool {
        self.bridge_available
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Record)) {
        let mut ledger = self.ledger.lock().expect("fresh ledger");
        if let Some(record) = ledger.record_mut(id) {
            f(record);
            self.changed.notify_all();
        }
    }

    fn admit(
        self: &Arc<Self>,
        ready: ValidatedLaunch,
        boot: &str,
        deadline: Instant,
        prepared: bool,
        build: bool,
        live: Option<WorkerBuild>,
    ) -> Reply {
        if ready.request().boot_id != boot {
            return Err(("stale_generation", "unexpected boot ID"));
        }
        if self.native && ready.request().operation_id.is_none() {
            return Err(("invalid_spec", "native admission requires an operation ID"));
        }
        if (ready.request().sequence >= BUILD_SEQUENCE_BASE) != build {
            return Err(("invalid_spec", "invalid launch sequence domain"));
        }
        self.note_activity();
        let spec = &ready.request().spec;
        if spec.buildkit_worker
            && (!crate::image_store::disk_store_enabled()
                || !Path::new(crate::build_snapshot::MARKER).is_file())
        {
            return Err((
                "unsupported_option",
                "BuildKit requires the leased native workspace",
            ));
        }
        if spec.buildkit_registry() && spec.bridge_scope() != Some(BridgeScope::BuiltIn) {
            return Err((
                "unsupported_option",
                "BuildKit registry requires the private built-in bridge",
            ));
        }
        if !self.oci && !spec.fixture_identity() {
            return Err((
                "invalid_spec",
                "the static fixture requires UID and GID 65532",
            ));
        }
        if spec
            .build_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.bundle_policy)
            != build
            || spec
                .build_snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.live_worker)
                != live.is_some()
        {
            return Err(("invalid_spec", "invalid build bundle authority"));
        }
        let argv = spec.argv.iter().map(String::as_str).collect::<Vec<_>>();
        let benchmark = self.benchmark_digest.as_ref() == Some(&spec.image_digest);
        let mode = match argv.as_slice() {
            _ if self.oci && (spec.network == "none" || spec.network_alias.is_some()) => {
                "native-oci"
            }
            _ if self.oci => {
                return Err((
                    "unsupported_option",
                    "OCI requires constrained launch networking",
                ));
            }
            _ if spec.docker_resource_defaults => {
                return Err((
                    "unsupported_option",
                    "Docker resource defaults require an OCI boot",
                ));
            }
            ["/bin/probe"]
                if self.native
                    && spec.network == "none"
                    && spec.limits == crate::spec::NATIVE_LIMITS =>
            {
                "native"
            }
            _ if self.native => {
                return Err((
                    "unsupported_option",
                    "native launch requires the fixed, no-network static executable profile",
                ));
            }
            ["/bin/probe"] if benchmark => "benchmark",
            ["/bin/probe", "--verify-workload-fixture"] => "once",
            ["/bin/probe", "--verify-workload-fixture", "--hold"] => "hold",
            ["/bin/probe", "--verify-workload-fixture", "--memory-canary"] => "memory-canary",
            ["/bin/probe", "--verify-workload-fixture", "--fail"] => "fail",
            ["/bin/probe", "--verify-workload-fixture", extra] if self.allow_crash => extra
                .strip_prefix("--")
                .filter(|mode| crate::kernel_fixture::test_mode(mode))
                .ok_or(("unsupported_option", "unknown fixture test option"))?,
            _ => {
                return Err((
                    "unsupported_option",
                    "request does not match the pinned ARM64 fixture",
                ));
            }
        };
        if !self.oci && (spec.cwd != "/work" || !spec.env.is_empty()) {
            return Err((
                "unsupported_option",
                "request does not match the pinned ARM64 executable profile",
            ));
        }
        let scope = spec.bridge_scope();
        let bridge = scope.is_some();
        if prepared {
            let allowed = if self.oci {
                self.core_admission
                    && !build
                    && ready.request().initial_files.is_empty()
                    && spec.oci_prepare_allowed()
            } else {
                !bridge
                    && spec.limits.memory_bytes <= SLOT_MEMORY_LIMIT
                    && matches!(mode, "once" | "memory-canary" | "benchmark" | "native")
            };
            if !allowed {
                return Err((
                    "unsupported_option",
                    "invalid private, bounded preparation request",
                ));
            }
        }
        if bridge
            && !self.oci
            && (!self.bridge_available || scope.is_some_and(|scope| scope.subnet() != 0))
        {
            return Err((
                "unsupported_option",
                "private bridge unavailable in this guest",
            ));
        }
        if bridge
            && !self.oci
            && !matches!(
                mode,
                "once"
                    | "hold"
                    | "benchmark"
                    | "pause-cleanup"
                    | "fault-bridge"
                    | "fault-bridge-child"
                    | "fault-cleanup"
            )
        {
            return Err(("unsupported_option", "unsupported bridge workload option"));
        }
        let request = ready.request();
        let mut hash = Sha256::new();
        hash.update([u8::from(prepared)]);
        hash.update(serde_json::to_vec(request).expect("typed request"));
        let body: [u8; 32] = hash.finalize().into();
        let mut ledger = self.ledger.lock().expect("fresh ledger");
        use crate::namespaces::{IpcNamespace, PidNamespace};
        let as_handle = |owner: &crate::namespaces::NamespaceOwner| Handle {
            boot_id: owner.boot_id.clone(),
            workload_id: owner.workload_id.clone(),
        };
        let pid = match &spec.namespaces.pid {
            PidNamespace::Workload(owner) => Some(as_handle(owner)),
            _ => None,
        };
        let ipc = match &spec.namespaces.ipc {
            IpcNamespace::Workload(owner) => Some(as_handle(owner)),
            _ => None,
        };
        let namespace_deadline = deadline.min(Instant::now() + Duration::from_millis(1250));
        for handle in pid.iter().chain(ipc.iter()) {
            if handle.boot_id != boot {
                return Err((
                    "namespace_unavailable",
                    "namespace owner belongs to another boot",
                ));
            }
            ledger = self.wait_for_workload_start(ledger, handle, namespace_deadline);
        }
        let namespace_targets = crate::namespace_mount::PinnedTargets {
            pid: pid
                .as_ref()
                .map(|handle| ledger.namespace_owner(handle, false))
                .transpose()?,
            ipc: if spec.namespaces.ipc == IpcNamespace::Guest {
                Some(crate::namespace_mount::guest_shm().map_err(|_| {
                    (
                        "namespace_unavailable",
                        "guest shared memory is unavailable",
                    )
                })?)
            } else {
                ipc.as_ref()
                    .map(|handle| ledger.namespace_owner(handle, true))
                    .transpose()?
            },
        };
        if spec.volume_mounts().next().is_some()
            && (!self.oci || !crate::volume_disk::guest::available())
        {
            return Err(("unsupported_option", "native volume disk is not configured"));
        }
        // Validate the entire set under the admission lock before any copy-up.
        for volume in spec.volume_mounts() {
            let info = crate::volume_disk::guest::inspect(&volume.name)
                .map_err(|_| ("not_found", "native volume is unavailable"))?;
            if info.inode != volume.inode {
                return Err(("stale_generation", "native volume inode changed"));
            }
        }
        for bind in spec.host_binds() {
            crate::bind_mount::source(bind)
                .map_err(|_| ("not_found", "native bind lease is unavailable"))?;
        }
        if mode != "benchmark"
            && spec.image_digest != self.image_digest
            && !(self.oci && ledger.images.contains(&spec.image_digest))
        {
            return Err(("unsupported_option", "requested OCI image is not installed"));
        }
        if let Some(record) = ledger
            .records
            .iter()
            .find(|record| record.sequence == request.sequence)
        {
            if record.body != body {
                return Err(("id_conflict", "sequence has a different admitted request"));
            }
            return Ok((Kind::State, record.state()));
        }
        if spec.host_binds().any(|bind| {
            ledger
                .active()
                .any(|record| record.bind_leases.contains(&bind.lease))
        }) {
            return Err(("busy", "native bind lease already owns a workload"));
        }
        if let Some(snapshot) = &spec.build_snapshot {
            if !self.oci || !self.core_admission {
                return Err((
                    "unsupported_option",
                    "native build snapshot requires Core admission",
                ));
            }
            if let Some(live) = &live {
                if !ledger.record(&live.owner).is_some_and(|worker| {
                    worker.phase == Phase::Running
                        && !worker.cancelled
                        && worker.terminate_requested.is_none()
                        && worker.worker_cache().is_some_and(|volume| {
                            volume.name == live.volume.name && volume.inode == live.volume.inode
                        })
                }) {
                    return Err((
                        "stale_generation",
                        "BuildKit cache lease ended before RUN admission",
                    ));
                }
            } else {
                let current = crate::build_snapshot::guest::inspect(&snapshot.id)
                    .map_err(|_| ("not_found", "native build snapshot is unavailable"))?;
                if !current.same_mount(snapshot) {
                    return Err(("stale_generation", "native build snapshot identity changed"));
                }
                if snapshot.bundle_policy {
                    let bundle =
                        crate::build_snapshot::guest::load_bundle(&snapshot.id, &spec.image_digest)
                            .map_err(|error| ("unsupported_option", error))?;
                    if spec_digest(&bundle.spec) != spec_digest(spec) {
                        return Err((
                            "spec_mismatch",
                            "native build request differs from the verified bundle",
                        ));
                    }
                }
            }
            if ledger.active().any(|record| {
                record.build_snapshot.as_ref().is_some_and(|owned| {
                    owned.device == snapshot.device && owned.inode == snapshot.inode
                })
            }) {
                return Err(("busy", "native build snapshot already has an owner"));
            }
        }
        let capacity = if self.oci { OCI_CONCURRENCY } else { 1 };
        if ledger.active().count() >= capacity
            || ledger
                .active()
                .any(|record| record.phase == Phase::CleanupFailed)
        {
            return Err(("busy", "native workload capacity is occupied or unresolved"));
        }
        if ledger.closing {
            return Err(("busy", "fresh fixture is draining"));
        }
        if prepared
            && ledger
                .active()
                .any(|record| record.slot.as_ref().is_some_and(|slot| !slot.claimed()))
        {
            return Err(("busy", "the bounded prepared slot is already owned"));
        }
        if spec.buildkit_worker && ledger.active().any(|record| record.buildkit_worker) {
            return Err(("busy", "native BuildKit worker already owns the workspace"));
        }
        let endpoints: Vec<_> = scope
            .into_iter()
            .map(|scope| BridgeAttachment {
                scope,
                aliases: spec.aliases().cloned().collect(),
                alias_project: spec.network_alias_project.clone(),
                ipam: spec.bridge_ipam,
            })
            .chain(spec.additional_networks.iter().cloned())
            .collect();
        if endpoints.iter().any(|candidate| {
            !candidate.aliases.is_empty()
                && (!self.oci
                    || ledger.active().any(|record| {
                        record.networks.iter().any(|entry| {
                            entry.scope == candidate.scope
                                && crate::spec::network_aliases_conflict(
                                    &entry.aliases,
                                    entry.alias_project.as_deref(),
                                    &candidate.aliases,
                                    candidate.alias_project.as_deref(),
                                )
                        })
                    }))
        }) {
            return Err(("unsupported_option", "private network alias is unavailable"));
        }
        if prepared
            && (ledger.pressure
                || crate::memory::pressures_reserve(crate::memory::available_bytes()))
        {
            return Err((
                "memory_pressure",
                "prepared admission paused under pressure",
            ));
        }
        if !build && request.sequence <= ledger.highest_sequence {
            return Err((
                "stale_sequence",
                "sequence was previously admitted or superseded",
            ));
        }
        let resolved = spec
            .account
            .as_ref()
            .map(|account| {
                let (uid, gid) = crate::image_account::resolve_image(&spec.image_digest, account)?;
                let mut runtime = spec.clone();
                runtime.uid = uid;
                runtime.gid = gid;
                runtime.account = None;
                Ok::<_, io::Error>(runtime)
            })
            .transpose()
            .map_err(|_| {
                (
                    "unsupported_option",
                    "unknown or unmapped OCI image account",
                )
            })?;
        let spec = resolved.as_ref().unwrap_or(spec);
        if deadline <= Instant::now() {
            return Err((
                "deadline_exceeded",
                "launch deadline expired before admission",
            ));
        }
        let id: [u8; 16] = random().map_err(|_| ("busy", "secure workload ID unavailable"))?;
        for volume in spec.volume_mounts() {
            crate::volume_disk::guest::initialize_mount(
                volume,
                &spec.image_digest,
                spec.uid == 0 && spec.gid == 0,
            )
            .map_err(|_| {
                (
                    "storage_failed",
                    "cannot initialize native volume ownership",
                )
            })?;
            if Instant::now() >= deadline {
                return Err((
                    "deadline_exceeded",
                    "native volume initialization timed out",
                ));
            }
        }
        let record = Record {
            handle: Handle {
                boot_id: boot.into(),
                workload_id: hex(&id),
            },
            sequence: request.sequence,
            body,
            image_digest: spec.image_digest.clone(),
            exec_context: None,
            pid: None,
            phase: Phase::Accepted,
            revision: 1,
            exec: "pending",
            exit: None,
            helper_failed: false,
            root_mount_ns: None,
            network_cleanup: if bridge { "pending" } else { "not_applicable" },
            network_enabled: scope.is_some(),
            networks: endpoints
                .into_iter()
                .enumerate()
                .map(|(interface, endpoint)| NetworkAttachment {
                    scope: endpoint.scope,
                    interface: interface as u8,
                    route_priority: interface as u32,
                    aliases: endpoint.aliases,
                    alias_project: endpoint.alias_project,
                    ipam: endpoint.ipam,
                    address: None,
                })
                .collect(),
            trace: ((benchmark && self.trace_benchmark) || self.trace_core_latency).then(|| {
                Trace {
                    admitted: Instant::now(),
                    events: BTreeMap::new(),
                    core: self.trace_core_latency,
                }
            }),
            slot: prepared.then(|| Slot::new(spec_digest(spec))),
            slot_expires: prepared.then(|| Instant::now() + SLOT_TTL),
            slot_expired: false,
            memory_limit_bytes: spec.limits.memory_bytes,
            volumes: spec
                .volume_mounts()
                .chain(live.as_ref().map(|build| &build.volume))
                .cloned()
                .collect(),
            bind_leases: spec.host_binds().map(|bind| bind.lease.clone()).collect(),
            build_snapshot: spec.build_snapshot.clone(),
            build_runtime_owned: build,
            build_parent: live.as_ref().map(|build| build.owner.clone()),
            buildkit_worker: spec.buildkit_worker,
            ran_build: false,
            buildkit_registry: spec.buildkit_registry(),
            service_cgroup: spec.service_cgroup,
            cache: Default::default(),
            core_admission_deadline: self.core_admission.then_some(deadline),
            cancelled: false,
            terminate_requested: None,
            control: None,
            input: None,
            stdout: Capture::default(),
            stderr: Capture::default(),
        };
        let reply = record.state();
        if !build {
            ledger.highest_sequence = request.sequence;
            ledger.service_exit_pending = false;
        }
        if !self.oci {
            ledger.records.clear();
        } else if ledger.records.len() >= OCI_RECORDS {
            let index = ledger
                .records
                .iter()
                .position(|record| record.phase == Phase::Removed && !record.build_runtime_owned)
                .expect("bounded OCI history contains a terminal record");
            ledger.records.remove(index);
        }
        // The verified frontend metadata mount distinguishes a Dockerfile
        // frontend (also run on cache hits) from an admitted RUN step.
        if let Some(step) = &live
            && !step.frontend
            && let Some(worker) = ledger.record_mut(&step.owner)
        {
            worker.ran_build = true;
        }
        ledger.records.push_back(record);
        let owner = Arc::clone(self);
        let limits = spec.limits;
        let mode = mode.to_owned();
        let oci_process = self.oci.then(|| HelperLaunch {
            spec: serde_json::to_string(spec).expect("validated OCI spec"),
            namespace_targets,
            initial_files: request.initial_files.clone(),
            open_stdin: spec.open_stdin,
            tty: spec.tty,
            build_owner: if spec.buildkit_worker {
                Some(hex(&id))
            } else {
                live.as_ref().map(|build| build.owner.clone())
            },
            live_mounts: live.map(|build| build.mounts),
        });
        if thread::Builder::new()
            .name("fresh-workload".into())
            .spawn(move || owner.run_workload(id, limits, &mode, bridge, prepared, oci_process))
            .is_err()
        {
            let record = ledger.records.back_mut().expect("reserved record");
            record.exec = "failed";
            if bridge {
                record.network_cleanup = "complete";
            }
            record.change(Phase::Removed);
            return Ok((Kind::State, record.state()));
        }
        if ledger.core_watcher {
            self.changed.notify_all();
        }
        Ok((Kind::State, reply))
    }

    fn run_workload(
        self: &Arc<Self>,
        id: [u8; 16],
        limits: crate::spec::ResourceLimits,
        mode: &str,
        bridge: bool,
        prepared: bool,
        oci_process: Option<HelperLaunch>,
    ) {
        let workload = hex(&id);
        let is_oci = oci_process.is_some();
        let build_owner = oci_process
            .as_ref()
            .and_then(|launch| launch.build_owner.clone());
        let is_worker = {
            let mut ledger = self.ledger.lock().expect("fresh ledger");
            loop {
                let record = ledger.record_mut(&workload).expect("admitted workload");
                let now = Instant::now();
                let expired = record
                    .core_admission_deadline
                    .is_some_and(|deadline| now >= deadline);
                if record.cancelled
                    || (self.core_admission && (expired || record.terminate_requested.is_some()))
                {
                    record.exec = "failed";
                    if bridge {
                        record.network_cleanup = "complete";
                    }
                    record.change(Phase::Removed);
                    self.changed.notify_all();
                    return;
                }
                let Some(deadline) = record.core_admission_deadline else {
                    break record.buildkit_worker;
                };
                ledger = self
                    .changed
                    .wait_timeout(ledger, deadline - now)
                    .expect("fresh ledger")
                    .0;
            }
        };
        let scoped;
        let intent = if is_oci {
            scoped = self.intent.scoped(id);
            &scoped
        } else {
            &self.intent
        };
        let mut intent_recorded = None;
        let mut output_drained = None;
        let mut intent_completed = None;
        let trace_stamp = || self.trace_core_latency.then(Instant::now);
        let result = intent.record(id).and_then(|()| {
            intent_recorded = trace_stamp();
            let aggregate = is_worker
                .then(|| {
                    let launch = oci_process
                        .as_ref()
                        .expect("BuildKit worker has an OCI spec");
                    let spec: LaunchSpec = serde_json::from_str(&launch.spec)?;
                    crate::kernel_fixture::BuildAggregate::open(
                        id,
                        limits,
                        spec.memory_swap_disabled,
                    )
                })
                .transpose()?;
            let output = self.run_helper(id, limits, mode, bridge, prepared, oci_process);
            if let Some(aggregate) = aggregate {
                self.drain_worker_builds(&workload)?;
                aggregate.close()?;
            }
            let output = output?;
            output_drained = trace_stamp();
            if is_oci {
                crate::kernel_fixture::assert_owned_cgroup_absent(id)?;
                if let Some(owner) = &build_owner
                    && crate::kernel_fixture::build_cgroup_path(owner)
                        .join(&workload)
                        .try_exists()?
                {
                    return Err(io::Error::other("BuildKit cgroup child remains"));
                }
                crate::sandbox_fixture::assert_owned_absent(id)?;
            }
            intent.complete(id)?;
            intent_completed = trace_stamp();
            Ok(output)
        });
        if let Err(error) = &result {
            eprintln!("fresh fixture did not confirm cleanup: {error}");
        }
        let mut ledger = self.ledger.lock().expect("fresh ledger");
        let service_stopped = {
            let Some(record) = ledger.record_mut(&workload) else {
                return;
            };
            record.mark_at("intent_recorded", intent_recorded);
            record.mark_at("helper_reaped_output_drained", output_drained);
            record.mark_at("intent_completed", intent_completed);
            record.control = None;
            record.exec_context = None;
            record.input = None;
            for network in &mut record.networks {
                network.address = None;
            }
            if let Some(slot) = &mut record.slot {
                slot.discard();
            }
            if let Ok(recovered) = result {
                record.helper_failed = recovered;
                if bridge {
                    record.network_cleanup = "complete";
                }
                if record.exec == "pending" {
                    record.exec = if recovered { "indeterminate" } else { "failed" };
                }
                record.change(Phase::Removed);
            } else {
                record.helper_failed = true;
                if bridge && record.network_cleanup == "pending" {
                    record.network_cleanup = "failed";
                }
                if record.exec == "pending" {
                    record.exec = "indeterminate";
                }
                record.change(Phase::CleanupFailed);
            }
            record.service_cgroup && !record.helper_failed && record.exec == "confirmed"
        };
        // Publish the final exit and its one-shot hint together. If a worker
        // remains, only the host knows when its last build client has left.
        let last_service = service_stopped
            && self.core_admission
            && !self.core_pressure_fixture
            && !ledger.closing
            && !ledger.pressure
            && ledger
                .active()
                .all(|r| r.buildkit_worker || r.build_parent.is_some());
        let idle = ledger.active().next().is_none();
        if last_service && !idle {
            ledger.service_exit_pending = true;
        }
        let activity = self.activity.load(Ordering::Acquire);
        self.changed.notify_all();
        drop(ledger);
        if last_service
            && idle
            && let Ok(mut cache) = self.daemon_cache.try_lock()
        {
            crate::kernel_fixture::reclaim_after_services(&mut cache, || {
                self.idle_runtime(None, activity)
            });
        }
        // The default worker drains after an idle interval. Publish its
        // terminal state first and never hold the workload lock over I/O.
        if is_worker && idle && crate::image_store::disk_store_enabled() {
            crate::volume_disk::guest::trim_idle();
        }
    }

    fn drain_worker_builds(&self, owner: &str) -> io::Result<()> {
        // An idle accept holds a shared lease on the listener. Wake it before
        // waiting for the exclusive lease that closes the old worker's port.
        {
            let current = self.build_registry.read().expect("build registry");
            if let Some(registry) = current.as_ref().filter(|entry| entry.owner == owner)
                && let Err(error) = registry.stop.request()
            {
                // The bounded poll still expires if notification fails.
                eprintln!("cannot interrupt build registry accept: {error}");
            }
        }
        let mut registry = self.build_registry.write().expect("build registry");
        if registry
            .as_ref()
            .is_some_and(|registry| registry.owner == owner)
        {
            *registry = None;
        }
        drop(registry);
        let deadline = Instant::now() + Duration::from_secs(32);
        {
            let mut ledger = self.ledger.lock().expect("fresh ledger");
            if let Some(worker) = ledger.record_mut(owner) {
                worker.terminate_requested = Some(libc::SIGTERM as u8);
            }
            loop {
                let mut pending = false;
                for child in ledger
                    .records
                    .iter_mut()
                    .filter(|record| record.build_parent.as_deref() == Some(owner))
                {
                    if child.phase == Phase::CleanupFailed {
                        return Err(io::Error::other("worker RUN cleanup failed"));
                    }
                    if child.phase != Phase::Removed {
                        child.cancel();
                        pending = true;
                    }
                }
                if !pending {
                    break;
                }
                self.changed.notify_all();
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::other("worker RUN cleanup deadline elapsed"));
                }
                ledger = self
                    .changed
                    .wait_timeout(ledger, remaining)
                    .expect("fresh ledger")
                    .0;
            }
        }
        let mut runtime = self.build_runtime.lock().expect("build runtime");
        let mut index = 0;
        while index < runtime.active.len() {
            if runtime.active[index].owner.as_deref() != Some(owner) {
                index += 1;
                continue;
            }
            let active = &runtime.active[index];
            let mut ledger = self.ledger.lock().expect("fresh ledger");
            let record = ledger
                .record_mut(&active.handle.workload_id)
                .filter(|record| record.phase == Phase::Removed && record.handle == active.handle)
                .ok_or_else(|| io::Error::other("missing terminal worker RUN ownership"))?;
            record.build_runtime_owned = false;
            let active = runtime.active.remove(index);
            runtime.deleted.push((active.owner, active.id));
        }
        Ok(())
    }

    fn capture_build_output(&self, id: &str, data: &[u8], stderr: bool) {
        let mut ledger = self.ledger.lock().expect("fresh ledger");
        loop {
            let Some(record) = ledger.record_mut(id) else {
                return;
            };
            let capacity = crate::spec::workload_output_limit(&record.image_digest);
            let captured = if stderr {
                &mut record.stderr
            } else {
                &mut record.stdout
            };
            if !record.build_runtime_owned
                || record.cancelled
                || record.terminate_requested.is_some()
                || captured.bytes.len() + data.len() <= capacity
            {
                captured.append_bounded(data, capacity);
                self.changed.notify_all();
                return;
            }
            ledger = self.changed.wait(ledger).expect("fresh ledger");
        }
    }

    fn run_helper(
        self: &Arc<Self>,
        id: [u8; 16],
        limits: crate::spec::ResourceLimits,
        mode: &str,
        bridge: bool,
        prepared: bool,
        mut oci_process: Option<HelperLaunch>,
    ) -> io::Result<bool> {
        const TRANSITION_TIMEOUT: Duration = Duration::from_secs(32);
        let (mut peer, helper) = UnixStream::pair()?;
        peer.set_read_timeout(Some(TRANSITION_TIMEOUT))?;
        let owner = peer.try_clone()?;
        let workload = hex(&id);
        let mut command = Command::new("/init");
        let (input_reader, input_writer) = if oci_process.as_ref().is_some_and(|oci| oci.open_stdin)
        {
            let (reader, writer) = crate::workload_input::pipe()?;
            (Some(reader), Some(writer))
        } else {
            (None, None)
        };
        let (terminal, slave) = if oci_process.as_ref().is_some_and(|spec| spec.tty) {
            let (master, slave) = crate::pty::pair()?;
            master.nonblocking()?;
            command
                .stdout(Stdio::from(slave.try_clone()?))
                .stderr(Stdio::from(slave.try_clone()?));
            (Some(master), Some(slave))
        } else {
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            (None, None)
        };
        let input_fd = slave
            .as_ref()
            .or(input_reader.as_ref())
            .map(AsRawFd::as_raw_fd);
        let build_mounts = oci_process
            .as_ref()
            .and_then(|oci| oci.live_mounts.as_ref())
            .map(LiveMounts::transfer)
            .transpose()?;
        let inherited_build_fds = build_mounts.as_ref().map(|(fds, _)| fds.clone());
        let initial_files = crate::initial_files::guest::seal(
            oci_process
                .as_ref()
                .map_or(&[], |launch| launch.initial_files.as_slice()),
        )?;
        let initial_files_fd = initial_files.as_ref().map(AsRawFd::as_raw_fd);
        if oci_process.is_some() {
            command.process_group(0);
            let owner_pid = std::process::id() as libc::pid_t;
            // Stop this task-owned helper if its supervisor dies before it
            // records cleanup. It never runs outside the disposable guest.
            unsafe {
                command.pre_exec(move || {
                    crate::security::checked(libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGKILL,
                        0,
                        0,
                        0,
                    ))?;
                    if libc::getppid() != owner_pid {
                        return Err(io::Error::from_raw_os_error(libc::ECHILD));
                    }
                    for fd in [input_fd, initial_files_fd].into_iter().flatten() {
                        crate::security::checked(libc::fcntl(fd, libc::F_SETFD, 0))?;
                    }
                    for fd in inherited_build_fds.iter().flatten() {
                        crate::security::checked(libc::fcntl(*fd, libc::F_SETFD, 0))?;
                    }
                    Ok(())
                });
            }
        }
        command.env_clear();
        if let Some(fd) = input_fd {
            command.env(crate::workload_input::FD_ENV, fd.to_string());
        }
        if let Some(fd) = initial_files_fd {
            command.env(crate::initial_files::guest::FD_ENV, fd.to_string());
        }
        if let Some((_, encoded)) = build_mounts {
            command.env(crate::build_snapshot::mounts::LIVE_FDS, encoded);
        }
        let build_owner = oci_process
            .as_ref()
            .and_then(|launch| launch.build_owner.as_deref());
        if let Some(owner) = build_owner {
            command.env(crate::kernel_fixture::BUILD_CGROUP_OWNER, owner);
        }
        let mut child = command
            .args([
                "--run-fresh-fixture",
                &std::process::id().to_string(),
                &hex(&id),
                &serde_json::to_string(&limits).map_err(io::Error::other)?,
                if mode == "crash-supervisor" {
                    "hold"
                } else {
                    mode
                },
                if bridge { "bridge" } else { "none" },
                if prepared { "prepared" } else { "fresh" },
            ])
            .args(oci_process.as_ref().map(|oci| &oci.spec))
            .stdin(Stdio::from(OwnedFd::from(helper)))
            .spawn()?;
        // The command retains its configured stdin. Close the helper-side
        // control descriptor here so an early helper exit yields EOF.
        drop(command);
        drop(initial_files);
        drop(slave);
        drop(oci_process.as_mut().and_then(|oci| oci.live_mounts.take()));
        let helper_spawned = self.trace_core_latency.then(Instant::now);
        let process_group = -(child.id() as libc::pid_t);
        let terminal_input = terminal
            .as_ref()
            .cloned()
            .zip(input_reader)
            .map(|(master, input)| {
                let stopped = Arc::new(AtomicBool::new(false));
                let input_stop = Arc::clone(&stopped);
                let worker = thread::spawn(move || master.forward_input(input, &input_stop));
                (stopped, worker)
            });
        let pipe_stdout = child.stdout.take();
        let pipe_stderr = child.stderr.take();
        let output_owner = Arc::clone(self);
        let output_id = workload.clone();
        let stdout = thread::spawn(move || {
            let capture = |data: &[u8]| output_owner.capture_build_output(&output_id, data, false);
            match terminal {
                Some(master) => drain(master, capture),
                None => drain(pipe_stdout.expect("piped stdout"), capture),
            }
        });
        let error_owner = Arc::clone(self);
        let error_id = workload.clone();
        let stderr = pipe_stderr.map(|pipe| {
            thread::spawn(move || {
                drain(pipe, |data| {
                    error_owner.capture_build_output(&error_id, data, true);
                })
            })
        });
        let namespace_transfer = oci_process.as_mut().map_or(Ok(()), |launch| {
            std::mem::take(&mut launch.namespace_targets).send(peer.as_raw_fd())
        });
        self.update(&workload, |record| {
            record.mark_at("helper_spawned", helper_spawned);
            record.control = Some(owner);
            record.input = input_writer;
            if record.cancelled {
                let _ = record.control.as_mut().unwrap().write_all(&[CANCEL]);
            } else if let Some(signal) = record.terminate_requested {
                let _ = record
                    .control
                    .as_mut()
                    .unwrap()
                    .write_all(&[signal_command(signal)]);
            }
        });
        let mut removed = false;
        let mut exit_received = false;
        let mut oom_killed = false;
        let mut network_removed = !bridge;
        let result = (|| -> io::Result<()> {
            namespace_transfer?;
            while let Some((event, mut descriptors)) =
                crate::exec_fixture::receive_event(peer.as_raw_fd())?
            {
                match event {
                    b'D' if !exit_received => {
                        let mut duration = [0; 8];
                        peer.read_exact(&mut duration)?;
                        self.update(&workload, |record| {
                            record.root_mount_ns = Some(u64::from_le_bytes(duration));
                        });
                    }
                    b'P' => self.update(&workload, |record| {
                        if !record.cancelled {
                            record.change(Phase::Preparing);
                        }
                    }),
                    b'C' => self.update(&workload, |record| {
                        if !record.cancelled {
                            record.change(Phase::ChildCreated);
                        }
                    }),
                    b'Q' if prepared => self.update(&workload, |record| {
                        if !record.cancelled
                            && let (Some(slot), Some(expires)) =
                                (&mut record.slot, record.slot_expires)
                        {
                            slot.ready(expires);
                            record.change(Phase::PreparedReady);
                        }
                    }),
                    b'T' if prepared => self.update(&workload, |record| {
                        record.slot_expired = true;
                        record.slot.as_mut().expect("prepared record").discard();
                        record.change(Phase::Exiting);
                    }),
                    b'M' if prepared => {
                        let mut ledger = self.ledger.lock().expect("fresh ledger");
                        let record = ledger.record_mut(&workload).expect("prepared record");
                        if !record.cancelled {
                            record.cancelled = true;
                            let slot = record.slot.as_mut().expect("prepared slot");
                            slot.discard();
                            record.change(Phase::Exiting);
                            ledger.evictions = ledger.evictions.saturating_add(1);
                            self.changed.notify_all();
                        }
                    }
                    b'V' if bridge && oci_process.is_some() => {
                        let mut response =
                            UnixStream::from(descriptors.pop().expect("bridge response"));
                        let target = fs::File::from(descriptors.pop().expect("bridge target"));
                        let (mut attached, buildkit_registry, needs_resolver) = {
                            let ledger = self.ledger.lock().expect("fresh ledger");
                            let record = ledger.record(&workload).expect("owned workload");
                            (
                                record.networks.clone(),
                                record.buildkit_registry,
                                !record.buildkit_worker,
                            )
                        };
                        let mut networks = self.private_networks.lock().expect("private bridges");
                        for endpoint in &mut attached {
                            let scope = endpoint.scope;
                            let private = &mut networks[scope.subnet() as usize];
                            if private.is_none() {
                                *private = Some(crate::bridge_fixture::NetworkOwner::new(
                                    scope,
                                    endpoint.ipam.map(|plan| plan.plan),
                                )?);
                            }
                            let private = private.as_mut().expect("private bridge");
                            if private.scope() != scope {
                                return Err(io::Error::other(
                                    "private bridge scope does not match",
                                ));
                            }
                            let build_uplink =
                                buildkit_registry && crate::bridge_fixture::build_uplink_enabled()?;
                            let listener = buildkit_registry
                                .then(|| {
                                    let listener = private.build_registry_listener()?;
                                    crate::socket::Shutdown::new().map(|stop| (listener, stop))
                                })
                                .transpose()?;
                            let address = private.attach(
                                id,
                                target.try_clone()?,
                                endpoint.interface,
                                if build_uplink {
                                    100
                                } else {
                                    endpoint.route_priority
                                },
                                crate::bridge_fixture::LinkEndpoint {
                                    aliases: &endpoint.aliases,
                                    project: endpoint.alias_project.as_deref(),
                                    ipam: endpoint.ipam,
                                },
                            )?;
                            endpoint.address = Some(address);
                            if build_uplink {
                                crate::bridge_fixture::attach_build_uplink(
                                    &target,
                                    address.address,
                                )?;
                            }
                            if let Some((listener, stop)) = listener {
                                *self.build_registry.write().expect("build registry") =
                                    Some(BuildRegistry {
                                        owner: workload.clone(),
                                        address: address.address,
                                        listener,
                                        stop,
                                    });
                            }
                        }
                        if needs_resolver {
                            let mut resolvers =
                                self.private_resolvers.lock().expect("workload resolvers");
                            if resolvers.contains_key(&id) {
                                return Err(io::Error::other(
                                    "workload resolver is already registered",
                                ));
                            }
                            let directory = Arc::clone(&self.private_networks);
                            let resolver = crate::bridge_fixture::DnsServer::workload(
                                &target,
                                move |owner, name| {
                                    let directory = directory.lock().expect("private bridges");
                                    let addresses = directory
                                        .iter()
                                        .flatten()
                                        .filter_map(|entry| entry.resolve_for(owner, name))
                                        .min_by_key(|(priority, _)| *priority)
                                        .map_or_else(Vec::new, |(_, addresses)| addresses);
                                    let external = directory
                                        .iter()
                                        .flatten()
                                        .any(|entry| entry.permits_external_dns(owner));
                                    (addresses, external)
                                },
                            )?;
                            resolvers.insert(id, resolver);
                        }
                        self.update(&workload, |record| {
                            record.networks = attached;
                            record.revision += 1;
                        });
                        response.write_all(&[1])?;
                    }
                    b'E' => {
                        if mode == "crash-supervisor" {
                            // Only the explicit disposable-guest recovery mode can
                            // request this self-signal after the confirmed exec.
                            let result = unsafe { libc::kill(libc::getpid(), libc::SIGKILL) };
                            return Err(if result == 0 {
                                io::Error::other("supervisor crash signal returned")
                            } else {
                                io::Error::last_os_error()
                            });
                        }
                        if oci_process.is_some() {
                            peer.set_read_timeout(None)?;
                        }
                        let context = oci_process.as_ref().zip(descriptors.pop()).and_then(
                            |(oci, target)| {
                                let spec = serde_json::from_str(&oci.spec).ok()?;
                                let pid = crate::exec_fixture::target_pid(&target).ok();
                                Some((spec, target, pid))
                            },
                        );
                        self.update(&workload, |record| {
                            if let Some((spec, target, pid)) = context {
                                record.exec_context = Some((spec, target));
                                record.pid = pid;
                            }
                            record.exec = "confirmed";
                            record.mark("exec_confirmed");
                            if !record.cancelled {
                                if record.service_cgroup {
                                    record.cache.schedule();
                                }
                                record.change(Phase::Running);
                            }
                        });
                    }
                    b'O' if !exit_received && !oom_killed && oci_process.is_some() => {
                        oom_killed = true
                    }
                    b'X' => {
                        peer.set_read_timeout(Some(TRANSITION_TIMEOUT))?;
                        let mut status = [0; 4];
                        peer.read_exact(&mut status)?;
                        let status = i32::from_le_bytes(status);
                        if exit_received {
                            return Err(io::Error::other("duplicate fixture exit record"));
                        }
                        exit_received = true;
                        self.update(&workload, |record| {
                            record.exit = if libc::WIFEXITED(status) {
                                Some(json!({"code": libc::WEXITSTATUS(status)}))
                            } else if libc::WIFSIGNALED(status) {
                                let signal = libc::WTERMSIG(status);
                                Some(json!({"signal":signal}))
                            } else {
                                None
                            };
                            if oom_killed && let Some(exit) = &mut record.exit {
                                exit["oom_killed"] = json!(true);
                            }
                            record.change(Phase::Cleaning);
                        });
                    }
                    b'N' if !exit_received => {
                        peer.set_read_timeout(Some(TRANSITION_TIMEOUT))?;
                        exit_received = true;
                        self.update(&workload, |record| record.change(Phase::Cleaning));
                    }
                    b'R' if exit_received && bridge && oci_process.is_some() => {
                        self.release_private_network(id)?;
                        removed = true;
                        break;
                    }
                    b'B' if exit_received && !network_removed => {
                        network_removed = true;
                        self.update(&workload, |record| {
                            record.network_cleanup = "complete";
                            record.revision += 1;
                            record.mark("network_removed");
                        });
                    }
                    b'R' if exit_received && network_removed => {
                        removed = true;
                        break;
                    }
                    _ => return Err(io::Error::other("invalid fixture helper state")),
                }
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = peer.shutdown(std::net::Shutdown::Both);
            self.update(&workload, |record| record.control = None);
            if child.try_wait()?.is_none()
                && let Err(error) = child.kill()
                && child.try_wait()?.is_none()
            {
                return Err(error);
            }
        }
        let finished = child.wait()?;
        if let Some((input_stop, input)) = terminal_input {
            input_stop.store(true, Ordering::Release);
            self.update(&workload, |record| record.input = None);
            if let Ok(Err(error)) = input.join() {
                eprintln!("native terminal input closed: {error}");
            }
        }
        let recovered = result.is_err() || !finished.success() || !removed;
        if recovered {
            if let Some(owner) = oci_process
                .as_ref()
                .and_then(|launch| launch.build_owner.as_deref())
            {
                crate::kernel_fixture::recover_build_child(owner, &workload)?;
            } else {
                crate::kernel_fixture::recover_cgroup(id, oci_process.is_some())?;
            }
            crate::recovery_fixture::reap_owned_children(if oci_process.is_some() {
                process_group
            } else {
                -1
            })?;
            crate::sandbox_fixture::recover(id, oci_process.is_some())?;
            if bridge && oci_process.is_some() {
                self.release_private_network(id)?;
            }
            println!("conjet-launchd recovered helper failure for {}", hex(&id));
        }
        let stdout = stdout.join();
        let stderr = stderr.map(thread::JoinHandle::join);
        stdout.map_err(|_| io::Error::other("stdout reader failed"))??;
        if let Some(stderr) = stderr {
            stderr.map_err(|_| io::Error::other("stderr reader failed"))??;
        }
        Ok(recovered)
    }

    fn release_private_network(&self, id: [u8; 16]) -> io::Result<()> {
        let resolver = self
            .private_resolvers
            .lock()
            .expect("workload resolvers")
            .remove(&id);
        let mut cleaned = resolver.map_or(Ok(()), |resolver| resolver.close());
        for network in self
            .private_networks
            .lock()
            .expect("private bridges")
            .iter_mut()
            .flatten()
        {
            let detached = network.detach(id);
            cleaned = cleaned.and(detached);
        }
        cleaned
    }

    fn network(&self, operation: NetworkOperation, boot: &str, deadline: Instant) -> Reply {
        let mut networks = self.private_networks.lock().expect("private bridges");
        let mut ledger = self.ledger.lock().expect("fresh ledger");
        if ledger.closing
            || deadline <= Instant::now()
            || ledger
                .active()
                .any(|record| record.phase == Phase::CleanupFailed)
        {
            return Err(("busy", "private bridge is draining or unresolved"));
        }
        let (handle, scope, connection) = match operation {
            NetworkOperation::LinkOverlay { vni, members } => {
                let mut overlays = self.overlays.lock().expect("private overlay registry");
                let first = members[0].plan.ipv4;
                if overlays.contains_key(&vni)
                    || overlays.len() >= 8
                    || members.iter().enumerate().any(|(index, item)| {
                        !item.plan.valid()
                            || item.plan.ipv6.is_some()
                            || item.scope.has_default_route()
                            || item.scope == BridgeScope::BuiltIn
                            || item.plan.ipv4.subnet != first.subnet
                            || item.plan.ipv4.prefix != first.prefix
                            || networks[item.scope.subnet() as usize].is_some()
                            || members[..index].iter().any(|earlier| {
                                earlier.scope.subnet() == item.scope.subnet()
                                    || earlier.plan.ipv4.gateway == item.plan.ipv4.gateway
                            })
                    })
                {
                    return Err((
                        "unsupported_option",
                        "expected three unused private overlay member plans",
                    ));
                }

                let scopes = members.map(|item| item.scope);
                let mut local = Vec::with_capacity(members.len());
                for member in members {
                    match crate::bridge_fixture::NetworkOwner::new(member.scope, Some(member.plan))
                    {
                        Ok(network) => local.push(network),
                        Err(_) => {
                            for network in local {
                                let _ = network.close();
                            }
                            return Err((
                                "setup_failed",
                                "could not create a private member bridge",
                            ));
                        }
                    }
                }
                let local: [_; 3] = local.try_into().unwrap_or_else(|_| unreachable!());
                let fabric =
                    match crate::bridge_fixture::overlay::OverlayFabric::connect(&local, vni) {
                        Ok(fabric) => fabric,
                        Err(_) => {
                            for network in local {
                                let _ = network.close();
                            }
                            return Err((
                                "setup_failed",
                                "could not connect the private VXLAN fabric",
                            ));
                        }
                    };
                for network in local {
                    let index = network.scope().subnet();
                    networks[index as usize] = Some(network);
                }
                overlays.insert(vni, OverlayRuntime { scopes, fabric });
                return Ok((Kind::Network, json!({"linked": true})));
            }
            NetworkOperation::InspectOverlay { vni } => {
                let overlays = self.overlays.lock().expect("private overlay registry");
                let overlay = overlays
                    .get(&vni)
                    .ok_or(("not_found", "private overlay fabric is absent"))?;
                let packets = overlay
                    .fabric
                    .packets()
                    .map_err(|_| ("io_failed", "could not measure owned overlay packets"))?;
                return Ok((Kind::Network, json!({"packets": packets})));
            }
            NetworkOperation::UnlinkOverlay { vni } => {
                let mut overlays = self.overlays.lock().expect("private overlay registry");
                let Some(overlay) = overlays.get(&vni) else {
                    return Ok((Kind::Network, json!({"removed": true})));
                };
                if ledger.active().any(|record| {
                    record
                        .networks
                        .iter()
                        .any(|entry| overlay.scopes.contains(&entry.scope))
                }) {
                    return Err(("busy", "overlay fabric still owns workloads"));
                }
                let overlay = overlays.remove(&vni).expect("owned overlay fabric");
                let mut cleanup = overlay.fabric.close();
                for scope in overlay.scopes {
                    if let Some(owner) = networks[scope.subnet() as usize].take() {
                        cleanup = cleanup.and(owner.close());
                    }
                }
                cleanup.map_err(|_| ("cleanup_failed", "cannot verify private overlay removal"))?;
                return Ok((Kind::Network, json!({"removed": true})));
            }
            NetworkOperation::Remove { scope } => {
                let scope = scope.unwrap_or(BridgeScope::Custom);
                if scope == BridgeScope::BuiltIn {
                    return Err(("unsupported_option", "cannot remove the built-in bridge"));
                }
                let subnet = scope.subnet();
                if self
                    .overlays
                    .lock()
                    .expect("private overlay registry")
                    .values()
                    .any(|overlay| {
                        overlay
                            .scopes
                            .iter()
                            .any(|member| member.subnet() == subnet)
                    })
                {
                    return Err(("busy", "overlay member requires fabric teardown"));
                }
                if ledger.active().any(|record| {
                    record
                        .networks
                        .iter()
                        .any(|entry| entry.scope.subnet() == subnet)
                }) {
                    return Err(("busy", "private bridge still owns workloads"));
                }
                let network = &mut networks[subnet as usize];
                if network.as_ref().is_some_and(|owner| owner.scope() != scope) {
                    return Err(("not_found", "private bridge scope does not match"));
                }
                if let Some(owned) = network.take() {
                    owned
                        .close()
                        .map_err(|_| ("cleanup_failed", "cannot verify bridge removal"))?;
                }
                return Ok((Kind::Network, json!({"removed":true})));
            }
            NetworkOperation::ReplaceAliases { handle, changes } => {
                if handle.boot_id != boot
                    || !(1..=BridgeScope::SUBNET_COUNT as usize).contains(&changes.len())
                    || changes.iter().enumerate().any(|(index, change)| {
                        !crate::spec::valid_network_aliases(&change.names)
                            || !crate::spec::valid_network_aliases(&change.expected)
                            || changes[..index]
                                .iter()
                                .any(|old| old.scope.subnet() == change.scope.subnet())
                    })
                {
                    return Err(("unsupported_option", "invalid private bridge alias rename"));
                }
                let record = ledger
                    .record_mut(&handle.workload_id)
                    .filter(|record| {
                        record.handle == handle
                            && record.phase == Phase::Running
                            && record.network_enabled
                            && !record.buildkit_worker
                    })
                    .ok_or((
                        "not_running",
                        "rename requires the current live network workload",
                    ))?;
                let mut updates = Vec::with_capacity(changes.len());
                for change in &changes {
                    let scope = change.scope;
                    let endpoint = record
                        .networks
                        .iter()
                        .find(|entry| entry.scope == scope && entry.aliases == change.expected)
                        .ok_or(("not_found", "expected private bridge aliases are absent"))?;
                    // The first two Compose names carry the service sharing identity.
                    if endpoint.alias_project.is_some()
                        && change.names.get(..2) != endpoint.aliases.get(..2)
                    {
                        return Err(("unsupported_option", "cannot change shared service aliases"));
                    }
                    let owner = networks
                        .get(scope.subnet() as usize)
                        .and_then(Option::as_ref)
                        .filter(|owner| owner.scope() == scope)
                        .ok_or(("not_found", "expected private bridge is absent"))?;
                    updates.push((owner, change.expected.as_slice(), change.names.as_slice()));
                }
                let id = crate::handshake::unhex::<16>(&handle.workload_id)
                    .map_err(|_| ("malformed", "invalid workload ID"))?;
                crate::bridge_fixture::NetworkOwner::replace_aliases(&updates, id).map_err(
                    |error| match error.kind() {
                        io::ErrorKind::AddrInUse => ("busy", "private bridge alias is occupied"),
                        _ => ("not_found", "expected private bridge endpoint is absent"),
                    },
                )?;
                for endpoint in &mut record.networks {
                    if let Some(change) =
                        changes.iter().find(|change| change.scope == endpoint.scope)
                    {
                        endpoint.aliases.clone_from(&change.names);
                    }
                }
                record.revision += 1;
                self.changed.notify_all();
                return Ok((Kind::Network, json!({"renamed": true})));
            }
            NetworkOperation::Connect {
                handle,
                alias,
                mut aliases,
                alias_project,
                scope,
                ipam,
            } => {
                let scope = scope.unwrap_or(BridgeScope::Custom);
                if let Some(alias) = alias {
                    if !aliases.is_empty() {
                        return Err((
                            "unsupported_option",
                            "duplicate private network alias fields",
                        ));
                    }
                    aliases.push(alias);
                }
                let endpoint = BridgeAttachment {
                    scope,
                    aliases,
                    alias_project,
                    ipam,
                };
                if !endpoint.aliases_valid() {
                    return Err(("unsupported_option", "invalid private network aliases"));
                }
                if ledger.active().any(|record| {
                    record.networks.iter().any(|entry| {
                        entry.scope == scope
                            && crate::spec::network_aliases_conflict(
                                &entry.aliases,
                                entry.alias_project.as_deref(),
                                &endpoint.aliases,
                                endpoint.alias_project.as_deref(),
                            )
                    })
                }) {
                    return Err(("busy", "private network alias is already owned"));
                }
                (handle, Some(scope), Some(endpoint))
            }
            NetworkOperation::Disconnect { handle, scope } => (handle, scope, None),
        };
        if handle.boot_id != boot {
            return Err(("stale_generation", "unexpected native workload boot ID"));
        }
        let record = ledger
            .record_mut(&handle.workload_id)
            .filter(|record| record.handle == handle && record.phase == Phase::Running)
            .ok_or((
                "not_running",
                "native network requires the current running workload",
            ))?;
        if !record.network_enabled || record.buildkit_worker {
            return Err((
                "unsupported_option",
                "workload cannot change its private bridge attachments",
            ));
        }
        let id = crate::handshake::unhex::<16>(&handle.workload_id)
            .map_err(|_| ("malformed", "invalid workload ID"))?;
        let scope = scope
            .or_else(|| record.primary_network().map(|entry| entry.scope))
            .ok_or(("not_found", "workload has no bridge port"))?;
        let network = &mut networks[scope.subnet() as usize];
        if network.as_ref().is_some_and(|owner| owner.scope() != scope) {
            return Err(("not_found", "private bridge scope does not match"));
        }
        let live = record
            .networks
            .iter()
            .position(|entry| entry.scope == scope);
        let address = if let Some(BridgeAttachment {
            aliases,
            alias_project,
            ipam,
            ..
        }) = connection
        {
            if live.is_some() {
                return Err(("busy", "workload already owns a port in this bridge"));
            }
            let interface = (0..BridgeScope::SUBNET_COUNT)
                .find(|index| {
                    !record
                        .networks
                        .iter()
                        .any(|entry| entry.interface == *index)
                })
                .ok_or(("busy", "workload bridge attachment capacity is exhausted"))?;
            let route_priority = match record
                .networks
                .iter()
                .map(|entry| entry.route_priority)
                .max()
            {
                Some(last) => last
                    .checked_add(1)
                    .ok_or(("busy", "workload bridge priority is exhausted"))?,
                None => 0,
            };
            let (_, pidfd) = record.exec_context.as_ref().ok_or((
                "unsupported_option",
                "workload was not admitted with bridge permissions",
            ))?;
            let target = crate::exec_fixture::target_network(pidfd)
                .map_err(|_| ("not_running", "cannot retain its live network namespace"))?;
            if network.is_none() {
                *network = Some(
                    crate::bridge_fixture::NetworkOwner::new(
                        scope,
                        ipam.map(|address| address.plan),
                    )
                    .map_err(|_| ("network_failed", "cannot create the private bridge"))?,
                );
            }
            let address = network
                .as_mut()
                .expect("private bridge")
                .attach(
                    id,
                    target,
                    interface,
                    route_priority,
                    crate::bridge_fixture::LinkEndpoint {
                        aliases: &aliases,
                        project: alias_project.as_deref(),
                        ipam,
                    },
                )
                .map_err(|error| match error.kind() {
                    io::ErrorKind::AddrInUse => (
                        "address_in_use",
                        "private bridge address is already allocated",
                    ),
                    _ => ("network_failed", "private bridge peer attachment failed"),
                })?;
            record.networks.push(NetworkAttachment {
                scope,
                interface,
                route_priority,
                aliases,
                alias_project,
                ipam,
                address: Some(address),
            });
            Some(address)
        } else {
            let index = live.ok_or(("not_found", "workload has no port in this bridge"))?;
            network
                .as_mut()
                .ok_or(("cleanup_failed", "private bridge was not allocated"))?
                .detach(id)
                .map_err(|_| ("cleanup_failed", "cannot verify peer removal"))?;
            record.networks.remove(index);
            None
        };
        record.revision += 1;
        self.changed.notify_all();
        Ok((
            Kind::Network,
            json!({
                "network_address": address.map(|endpoint| endpoint.address),
                "network_ipv6": address.and_then(|endpoint| endpoint.ipv6),
            }),
        ))
    }

    pub(crate) fn poll_host_gateway(&self) -> Option<(std::net::TcpStream, u8, u16)> {
        let networks = self.private_networks.lock().expect("private bridges");
        let scope = crate::spec::BridgeScope::BuiltIn;
        let owner = networks[scope.subnet() as usize].as_ref()?;
        let (stream, address, family, port) = owner.poll_host_gateway()?;
        let ledger = self.ledger.lock().expect("fresh ledger");
        if ledger.closing
            || !ledger.active().any(|record| {
                record.phase == Phase::Running
                    && !record.cancelled
                    && record.terminate_requested.is_none()
                    && record.networks.iter().any(|endpoint| {
                        endpoint.scope == scope
                            && endpoint
                                .address
                                .is_some_and(|owned| owned.address == *address.ip())
                    })
            })
        {
            return None;
        }
        Some((stream, family, port))
    }

    pub(crate) fn dial(
        &self,
        frame: &Frame,
        boot: &str,
    ) -> Result<(std::net::TcpStream, Option<ServiceRelay<'_>>), Failure> {
        let arrival = Instant::now();
        let request: Dial = frame
            .decode()
            .map_err(|_| ("malformed", "invalid native TCP target"))?;
        if !(1..=500).contains(&request.budget_ms) || request.port == 0 {
            return Err(("malformed", "native TCP port or connect budget is invalid"));
        }
        if request.handle.boot_id != boot {
            return Err(("stale_generation", "unexpected native workload boot ID"));
        }
        // Acquire bridge ownership before observing the workload, the same
        // order used by peer admission and live network operations.
        let networks = self.private_networks.lock().expect("private bridges");
        let ledger = self.ledger.lock().expect("fresh ledger");
        let scope = ledger
            .record(&request.handle.workload_id)
            .filter(|record| {
                record.handle == request.handle && record.phase == Phase::Running && !ledger.closing
            })
            .and_then(Record::primary_network)
            .map(|entry| entry.scope)
            .ok_or((
                "not_running",
                "native TCP target has no active bridge lease",
            ))?;
        drop(ledger);
        let budget = Duration::from_millis(request.budget_ms).saturating_sub(arrival.elapsed());
        if budget.is_zero() {
            return Err(("deadline_exceeded", "native TCP connect budget expired"));
        }
        let id = crate::handshake::unhex::<16>(&request.handle.workload_id)
            .map_err(|_| ("malformed", "invalid native workload ID"))?;
        let target = networks[scope.subnet() as usize]
            .as_ref()
            .ok_or(("not_running", "private bridge is absent"))?
            .dial(id, request.port, budget)
            .map_err(|error| match error.kind() {
                io::ErrorKind::ConnectionRefused => {
                    ("connection_refused", "native TCP target refused connection")
                }
                io::ErrorKind::TimedOut => {
                    ("deadline_exceeded", "native TCP connect budget expired")
                }
                _ => (
                    "connection_failed",
                    "native TCP target could not be reached",
                ),
            })?;
        let mut ledger = self.ledger.lock().expect("fresh ledger");
        let record = ledger
            .record_mut(&request.handle.workload_id)
            .filter(|r| r.handle == request.handle && r.phase == Phase::Running)
            .ok_or(("not_running", "native TCP target exited during connect"))?;
        let activity = record.service_cgroup.then(|| {
            record.cache.begin();
            ServiceRelay {
                fresh: self,
                handle: request.handle,
            }
        });
        Ok((target, activity))
    }

    pub(crate) fn serve_datagram(
        &self,
        frame: &Frame,
        boot: &str,
        stream: &mut Stream,
        shutting_down: impl Fn() -> bool,
    ) -> Result<(), WireError> {
        let owned = (|| -> Result<_, Failure> {
            let request: Dial = frame
                .decode()
                .map_err(|_| ("malformed", "invalid native UDP target"))?;
            if !(1..=500).contains(&request.budget_ms) || request.port == 0 {
                return Err(("malformed", "invalid native UDP port or connect budget"));
            }
            if request.handle.boot_id != boot {
                return Err(("stale_generation", "unexpected native workload boot ID"));
            }
            let id = crate::handshake::unhex::<16>(&request.handle.workload_id)
                .map_err(|_| ("malformed", "invalid native workload ID"))?;
            let networks = self.private_networks.lock().expect("private bridges");
            let ledger = self.ledger.lock().expect("fresh ledger");
            let scope = live_datagram_scope(&ledger, &request.handle)
                .ok_or(("not_running", "native UDP target has no live bridge lease"))?;
            let peer = networks[scope.subnet() as usize]
                .as_ref()
                .ok_or(("not_running", "private bridge is absent"))?
                .dial_datagram(id, request.port)
                .map_err(|_| ("connection_failed", "could not open native UDP target"))?;
            Ok((request.handle, scope, peer))
        })();
        let (handle, scope, target) = match owned {
            Ok(owned) => owned,
            Err((code, message)) => return write_error(stream, frame.id, code, message),
        };
        Frame::write(
            &mut *stream,
            Kind::DialDatagram,
            frame.id,
            &json!({"connected": true}),
        )?;
        let _ = crate::datagram_relay::pump(stream, &target, || {
            shutting_down()
                || live_datagram_scope(&self.ledger.lock().expect("fresh ledger"), &handle)
                    != Some(scope)
        });
        Ok(())
    }

    pub(crate) fn serve_exec_stream(
        &self,
        frame: &Frame,
        boot: &str,
        stream: &mut Stream,
    ) -> Result<(), WireError> {
        let opened = (|| -> Result<_, Failure> {
            let request: ExecStream = frame
                .decode()
                .map_err(|_| ("malformed", "invalid exec stream payload"))?;
            if request.console.as_ref().is_some_and(|console| {
                crate::handshake::unhex::<32>(&console.id).is_err()
                    || console.size.is_some_and(|size| size.contains(&0))
            }) {
                return Err(("invalid_spec", "invalid exec terminal"));
            }
            if request.handle.boot_id != boot {
                return Err(("stale_generation", "unexpected native exec boot ID"));
            }
            let continuous = request.budget_ms == crate::wire::EXEC_STREAM_NO_DEADLINE;
            if request.budget_ms > crate::wire::BUILDKIT_EXEC_BUDGET_MS {
                return Err(("malformed", "invalid exec stream budget"));
            }
            let mut ledger = self.ledger.lock().expect("fresh ledger");
            // Detached PTYs keep draining until the guest process exits. Allow
            // two such sessions alongside a health check and a foreground exec.
            const MAX_EXEC_STREAMS: usize = 4;
            if ledger.closing || ledger.exec_streams >= MAX_EXEC_STREAMS {
                return Err(("busy", "native exec stream slots are occupied"));
            }
            let target = ledger.exec_target(&request.handle, request.argv, &request.overrides)?;
            if request.budget_ms > crate::wire::EXEC_STREAM_BUDGET_MS
                && !crate::spec::buildkit_control_exec(&target.0.image_digest, &target.0.argv)
            {
                return Err((
                    "invalid_spec",
                    "long exec stream budgets require the pinned BuildKit control command",
                ));
            }
            self.note_activity();
            ledger.exec_streams += 1;
            Ok((
                target,
                (!continuous).then(|| Instant::now() + Duration::from_millis(request.budget_ms)),
                request.handle,
                request.console,
            ))
        })();
        let ((spec, pidfd, id), deadline, handle, console) = match opened {
            Ok(opened) => opened,
            Err((code, detail)) => return write_error(stream, frame.id, code, detail),
        };
        let suppress_exit = self.lost_exec_reply.is_some()
            && spec.argv == ["/bin/echo", "conjet-owned-daemon-reply"];
        let result = (|| {
            Frame::write(
                &mut *stream,
                Kind::ExecStream,
                frame.id,
                &json!({"attached":true}),
            )?;
            Ok::<_, WireError>(crate::exec_fixture::execute_stream(
                (spec, pidfd, id),
                stream,
                deadline,
                console.as_ref(),
                |master| {
                    if let Some(console) = &console {
                        self.ledger
                            .lock()
                            .expect("fresh ledger")
                            .exec_terminals
                            .push((handle.clone(), console.id.clone(), master.clone()));
                    }
                },
                // The BuildKit control stream can outlive many builds.
                || self.note_activity(),
            ))
        })();
        {
            let mut ledger = self.ledger.lock().expect("fresh ledger");
            if let Some(console) = &console {
                ledger
                    .exec_terminals
                    .retain(|(current, id, _)| *current != handle || *id != console.id);
            }
            ledger.exec_streams -= 1;
        }
        self.changed.notify_all();
        if suppress_exit
            && matches!(result, Ok(Ok(0)))
            && let Some(dropped) = &self.lost_exec_reply
            && !dropped.swap(true, Ordering::AcqRel)
        {
            // Streaming exec owns its socket. Suppress the final frame and
            // keep the socket open past the qualification client's 3s read
            // deadline, releasing the exec slot before the fault window.
            std::thread::sleep(Duration::from_secs(4));
            return Ok(());
        }
        stream.deadline(Some(Instant::now() + Duration::from_secs(2)));
        match result? {
            Ok(code) => crate::wire::write_exec_stream(stream, 4, &[code as u8])?,
            Err(error) => {
                eprintln!("native exec stream failed: {error}");
                let reason = if error.kind() == io::ErrorKind::TimedOut {
                    "native exec stream deadline exceeded"
                } else {
                    "native exec stream ended before completion"
                };
                crate::wire::write_exec_stream(&mut *stream, 3, reason.as_bytes())?;
                crate::wire::write_exec_stream(stream, 4, &[125])?;
            }
        }
        Ok(())
    }

    fn wait_for_workload_start<'a>(
        &self,
        ledger: MutexGuard<'a, Ledger>,
        handle: &Handle,
        expires: Instant,
    ) -> MutexGuard<'a, Ledger> {
        self.changed
            .wait_timeout_while(
                ledger,
                expires.saturating_duration_since(Instant::now()),
                |ledger| {
                    !ledger.closing
                        && ledger.record(&handle.workload_id).is_some_and(|record| {
                            record.handle == *handle
                                && !record.cancelled
                                && record.terminate_requested.is_none()
                                && matches!(
                                    record.phase,
                                    Phase::Accepted
                                        | Phase::Preparing
                                        | Phase::ChildCreated
                                        | Phase::Claimed
                                )
                        })
                },
            )
            .expect("fresh ledger")
            .0
    }

    pub(crate) fn serve_container_export(
        &self,
        frame: &Frame,
        boot: &str,
        stream: &mut Stream,
    ) -> Result<(), WireError> {
        let open = || -> Result<_, Failure> {
            let request: ContainerExport = frame
                .decode()
                .map_err(|_| ("malformed", "invalid container export payload"))?;
            if request.handle.boot_id != boot {
                return Err(("stale_generation", "unexpected container export boot ID"));
            }
            if !(1..=30_000).contains(&request.budget_ms) {
                return Err(("malformed", "invalid container export budget"));
            }
            let deadline = Instant::now() + Duration::from_millis(request.budget_ms);
            let mut ledger = self.ledger.lock().expect("fresh ledger");
            if ledger.archive_downloads >= 4 {
                return Err(("busy", "native archive streams are occupied"));
            }
            let (spec, pidfd) = ledger.archive_target(&request.handle)?;
            let root = if request.commit {
                if spec.build_snapshot.is_some() || spec.buildkit_worker {
                    return Err(("invalid_spec", "cannot commit an internal build workload"));
                }
                let layer = spec.retained_layer.as_deref().ok_or((
                    "invalid_spec",
                    "container does not own a retained writable layer",
                ))?;
                crate::workload_layers::snapshot(layer, &spec.image_digest)
            } else {
                crate::exec_fixture::target_root(pidfd)
            }
            .map_err(|_| ("not_running", "cannot retain container archive root"))?;
            ledger.archive_downloads += 1;
            Ok((root, deadline, request.commit))
        };
        let (root, deadline, commit) = match open() {
            Ok(opened) => opened,
            Err((code, detail)) => return write_error(stream, frame.id, code, detail),
        };
        stream.deadline(Some(deadline));
        let result = (|| {
            Frame::write(
                &mut *stream,
                Kind::ContainerExport,
                frame.id,
                &json!({"accepted":true}),
            )?;
            match crate::workload_copy::export::stream(&root, stream, deadline, commit) {
                Ok(()) => crate::wire::write_exec_stream(stream, 4, &[0])?,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::UnexpectedEof
                    ) => {}
                Err(error) => {
                    eprintln!("native container export failed: {error}");
                    crate::wire::write_exec_stream(
                        stream,
                        3,
                        b"native container export did not complete",
                    )?;
                }
            }
            Ok(())
        })();
        self.ledger.lock().expect("fresh ledger").archive_downloads -= 1;
        self.changed.notify_all();
        result
    }

    pub(crate) fn serve_copy_download(
        &self,
        frame: &Frame,
        boot: &str,
        stream: &mut Stream,
    ) -> Result<(), WireError> {
        let open = || -> Result<_, Failure> {
            let request: CopyDownload = frame
                .decode()
                .map_err(|_| ("malformed", "invalid archive download payload"))?;
            if request.handle.boot_id != boot {
                return Err(("stale_generation", "unexpected native archive boot ID"));
            }
            if !(1..=30_000).contains(&request.budget_ms) {
                return Err(("malformed", "invalid archive download budget"));
            }
            let deadline = Instant::now() + Duration::from_millis(request.budget_ms);
            let download = crate::workload_copy::DownloadRequest {
                path: request.path,
                identity: request.identity,
            };
            let mut ledger = self.ledger.lock().expect("fresh ledger");
            // One download can consume this connection. The guest's
            // existing connection limit also bounds the stream buffers.
            let (_, pidfd) = ledger.archive_target(&request.handle)?;
            let target = pidfd
                .try_clone()
                .map_err(|_| ("busy", "cannot retain native archive target"))?;
            let root = crate::exec_fixture::target_root(&target)
                .map_err(|_| ("not_running", "cannot retain native archive root"))?;
            let file = download.open(&root).map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    ("not_found", "native workload archive path was not found")
                } else {
                    (
                        "archive_rejected",
                        "native workload archive file is unsupported",
                    )
                }
            })?;
            ledger.archive_downloads += 1;
            Ok((request.handle, deadline, target, file, download))
        };
        let (handle, deadline, target, mut file, download) = match open() {
            Ok(opened) => opened,
            Err((code, detail)) => return write_error(stream, frame.id, code, detail),
        };
        let current = || {
            self.ledger
                .lock()
                .expect("fresh ledger")
                .archive_target(&handle)
                .map(|_| ())
        };
        let result = (|| {
            let idle_deadline = || deadline.min(Instant::now() + Duration::from_secs(2));
            stream.deadline(Some(idle_deadline()));
            Frame::write(
                &mut *stream,
                Kind::CopyDownload,
                frame.id,
                &json!({"size": download.size()}),
            )?;
            download.transfer(&mut file, |bytes| {
                current().map_err(|(_, detail)| io::Error::other(detail))?;
                stream.deadline(Some(idle_deadline()));
                stream.write_all(bytes)
            })?;
            stream.deadline(Some(idle_deadline()));
            if let Err((code, detail)) = current() {
                return write_error(stream, frame.id, code, detail);
            }
            let root = crate::exec_fixture::target_root(&target)?;
            if download.verify_path(&root).is_err() {
                return write_error(
                    stream,
                    frame.id,
                    "archive_rejected",
                    "native archive file changed",
                );
            }
            Frame::write(
                stream,
                Kind::CopyDownload,
                frame.id,
                &json!({"copied": download.size()}),
            )
        })();
        drop((file, target));
        self.ledger.lock().expect("fresh ledger").archive_downloads -= 1;
        self.changed.notify_all();
        result
    }

    pub(crate) fn serve_copy_upload(
        &self,
        frame: &Frame,
        boot: &str,
        stream: &mut Stream,
        connection: ConnectionId,
    ) -> Result<(), WireError> {
        let prepare = || -> Result<_, Failure> {
            let request: CopyUpload = frame
                .decode()
                .map_err(|_| ("malformed", "invalid archive upload payload"))?;
            if request.handle.boot_id != boot {
                return Err(("stale_generation", "unexpected native archive boot ID"));
            }
            if !(1..=30_000).contains(&request.budget_ms) {
                return Err(("malformed", "invalid archive upload budget"));
            }
            let started = Instant::now();
            let deadline = started + Duration::from_millis(request.budget_ms);
            let ready_by = deadline.min(started + Duration::from_secs(1));
            let ledger = self.ledger.lock().expect("fresh ledger");
            let mut ledger = self.wait_for_workload_start(ledger, &request.handle, ready_by);
            if Instant::now() >= ready_by {
                return Err(("deadline_exceeded", "native archive startup expired"));
            }
            let (spec, pidfd) = ledger.archive_target(&request.handle)?;
            let ids = (spec.uid, spec.gid);
            let target = pidfd
                .try_clone()
                .map_err(|_| ("busy", "cannot retain native archive target"))?;
            let root = crate::exec_fixture::target_root(&target)
                .map_err(|_| ("not_running", "cannot retain native archive root"))?;
            let upload = ledger
                .copies
                .begin_stream(
                    &root,
                    request.archive,
                    connection,
                    &request.handle.workload_id,
                    ids,
                )
                .map_err(archive_failure)?;
            Ok((request.handle, deadline, target, upload))
        };
        let (handle, deadline, target, mut upload) = match prepare() {
            Ok(prepared) => prepared,
            Err((code, detail)) => return write_error(stream, frame.id, code, detail),
        };
        let result = (|| {
            let idle_deadline = || deadline.min(Instant::now() + Duration::from_secs(2));
            stream.deadline(Some(idle_deadline()));
            Frame::write(
                &mut *stream,
                Kind::CopyUpload,
                frame.id,
                &json!({"offset":0}),
            )?;
            upload.receive(|bytes| {
                self.ledger
                    .lock()
                    .expect("fresh ledger")
                    .archive_target(&handle)
                    .map_err(|(_, detail)| io::Error::other(detail))?;
                stream.deadline(Some(idle_deadline()));
                stream.read_exact(bytes)
            })?;
            stream.deadline(Some(idle_deadline()));
            let commit: Value = Frame::read(&mut *stream)?.expect(Kind::CopyUpload, frame.id)?;
            if commit != json!({"commit":true}) {
                return write_error(stream, frame.id, "malformed", "invalid archive commit");
            }
            let committed = (|| {
                let ledger = self.ledger.lock().expect("fresh ledger");
                ledger.archive_target(&handle)?;
                if Instant::now() >= deadline {
                    return Err(("deadline_exceeded", "native archive upload expired"));
                }
                let root = crate::exec_fixture::target_root(&target)
                    .map_err(|_| ("not_running", "cannot retain native archive root"))?;
                upload.commit(&root).map_err(archive_failure)
            })();
            match committed {
                Ok(reply) => Frame::write(stream, Kind::CopyUpload, frame.id, &reply),
                Err((code, detail)) => write_error(stream, frame.id, code, detail),
            }
        })();
        drop(target);
        self.ledger
            .lock()
            .expect("fresh ledger")
            .copies
            .finish_stream();
        self.changed.notify_all();
        result
    }

    fn operation(self: &Arc<Self>, frame: &Frame, boot: &str, connection: ConnectionId) -> Reply {
        fn parse<T: serde::de::DeserializeOwned>(frame: &Frame) -> Result<T, Failure> {
            frame
                .decode()
                .map_err(|_| ("malformed", "invalid request payload"))
        }
        let arrival = Instant::now();
        let deadline = |ms| {
            if (1..=30_000).contains(&ms) {
                Ok(arrival + Duration::from_millis(ms))
            } else {
                Err(("malformed", "invalid budget"))
            }
        };
        let mut guard = self.ledger.lock().expect("fresh ledger");
        let ledger_wait_ns = arrival.elapsed().as_nanos();
        if guard
            .exec_output
            .as_ref()
            .is_some_and(|output| arrival >= output.expires)
        {
            guard.exec_output = None;
        }
        let check = |ledger: &Ledger, handle: &Handle| {
            if handle.boot_id != boot {
                return Err(("stale_generation", "unexpected boot ID"));
            }
            if ledger
                .record(&handle.workload_id)
                .is_none_or(|record| record.handle != *handle)
            {
                return Err(("not_found", "unknown native workload"));
            }
            Ok(())
        };
        match frame.kind {
            Kind::Launch | Kind::Prepare => {
                drop(guard);
                let request: LaunchRequest = parse(frame)?;
                let ready = if self.oci {
                    request.validate_oci()
                } else {
                    request.validate()
                }
                .map_err(|err| (err.code(), "invalid native launch spec"))?;
                let expires = deadline(ready.request().budget_ms)?;
                self.admit(
                    ready,
                    boot,
                    expires,
                    frame.kind == Kind::Prepare,
                    false,
                    None,
                )
            }
            Kind::Claim => {
                let request: Claim = parse(frame)?;
                let expires = deadline(request.budget_ms)?;
                check(&guard, &request.handle)?;
                if guard.pressure
                    || crate::memory::pressures_reserve(crate::memory::available_bytes())
                {
                    return Err(("memory_pressure", "prepared claim paused under pressure"));
                }
                if guard.closing || Instant::now() >= expires {
                    return Err(("slot_unavailable", "prepared claim is no longer admissible"));
                }
                let record = guard
                    .record_mut(&request.handle.workload_id)
                    .expect("checked record");
                let slot = record
                    .slot
                    .as_mut()
                    .ok_or(("slot_unavailable", "handle has no prepared slot"))?;
                slot.claim(spec_digest(&request.spec), Instant::now())
                    .map_err(|error| match error {
                        ClaimError::Unavailable => {
                            ("slot_unavailable", "prepared slot is unavailable")
                        }
                        ClaimError::Mismatch => ("spec_mismatch", "prepared specification differs"),
                    })?;
                let control = record
                    .control
                    .as_mut()
                    .expect("ready slot owns control socket");
                if control.write_all(&[RELEASE]).is_err() {
                    let _ = control.shutdown(std::net::Shutdown::Both);
                    record.cancel();
                    self.changed.notify_all();
                    return Err((
                        "claim_indeterminate",
                        "query original handle for terminal state",
                    ));
                }
                record.change(Phase::Claimed);
                self.changed.notify_all();
                Ok((Kind::State, record.state()))
            }
            Kind::Inspect if self.native => {
                let request: Inspect = parse(frame)?;
                let expires = deadline(request.budget_ms)?;
                if let Some(handle) = request.workload {
                    check(&guard, &handle)?;
                    guard = self.wait_for_workload_start(guard, &handle, expires);
                    check(&guard, &handle)?;
                    if !self.oci
                        || !guard
                            .record(&handle.workload_id)
                            .is_some_and(|record| record.phase == Phase::Running)
                    {
                        return Err((
                            "not_running",
                            "native statistics require a running workload",
                        ));
                    }
                    let path = guard
                        .record(&handle.workload_id)
                        .expect("checked workload")
                        .cgroup_path(true);
                    let usage = crate::cgroups::usage(&path).map_err(|_| {
                        (
                            "stats_unavailable",
                            "workload cgroup statistics are unavailable",
                        )
                    })?;
                    if Instant::now() >= expires {
                        return Err(("deadline_exceeded", "workload statistics budget elapsed"));
                    }
                    return Ok((Kind::Inspect, json!({"handle":handle,"usage":usage})));
                }
                if request.include_builds {
                    let builds = guard
                        .records
                        .iter()
                        .filter(|record| record.buildkit_worker || record.build_parent.is_some())
                        .map(|record| {
                            let mut state = record.state();
                            state["sequence"] = json!(record.sequence);
                            state["worker"] = json!(record.buildkit_worker);
                            state["parent"] = json!(record.build_parent);
                            state
                        })
                        .collect::<Vec<_>>();
                    return Ok((
                        Kind::Inspect,
                        json!({
                            "boot_id": boot,
                            "last_sequence": guard.highest_sequence,
                            "builds": builds,
                        }),
                    ));
                }
                let mut public = json!({
                    "boot_id": boot,
                    "image_digest": self.image_digest,
                    "last_sequence": guard.highest_sequence,
                    "workload": guard.records.back().map(Record::state),
                    "installed_images": guard.images.snapshot(),
                    "runtime_features": crate::startup_profile::runtime_features(),
                    "disk_image_store": crate::image_store::disk_store_enabled(),
                    "qemu_x86_64": self.layers.is_some() && crate::binfmt::available(),
                    "layer_store_bytes": self.layers.as_ref().map(|layers| layers.used_bytes()),
                    "exec_active": guard.exec_active,
                    "exec_streams": guard.exec_streams,
                    "active_workloads": guard.active().map(Record::state).collect::<Vec<_>>(),
                });
                if let Some(dropped) = &self.lost_exec_reply {
                    public["lost_exec_reply_observed"] = json!(dropped.load(Ordering::Acquire));
                }
                Ok((Kind::Inspect, public))
            }
            Kind::Image if self.oci => {
                let request: image_store::Request = parse(frame)?;
                if request.boot_id != boot {
                    return Err(("stale_generation", "unexpected boot ID"));
                }
                let expires = deadline(request.budget_ms)?;
                if guard.closing {
                    return Err(("busy", "fresh fixture is draining"));
                }
                let live_images: BTreeSet<_> = guard
                    .active()
                    .map(|record| record.image_digest.clone())
                    .collect();
                let mut response = guard.images.handle(
                    request,
                    connection,
                    &self.image_digest,
                    &live_images,
                    expires,
                )?;
                if let Some(timings) = response.get_mut("timings") {
                    timings["commit_ledger_wait_ns"] = json!(ledger_wait_ns);
                }
                Ok((Kind::Image, response))
            }
            Kind::Memory => {
                let request: MemoryRequest = parse(frame)?;
                let observing = request.core_only && request.core_grant.is_none();
                let expires = deadline(request.budget_ms)?;
                if request.boot_id != boot {
                    return Err(("stale_generation", "unexpected boot ID"));
                }
                if Instant::now() >= expires {
                    return Err(("deadline_exceeded", "memory operation budget elapsed"));
                }
                if (request.core_only || request.core_grant.is_some()) && !self.core_admission {
                    return Err(("unsupported_option", "Core admission is disabled"));
                }
                if request.watch_pending {
                    if !observing
                        || request.pressure.is_some()
                        || request.budget_ms > crate::core_admission::PENDING_WATCH_MS
                    {
                        return Err(("malformed", "invalid pending admission watch"));
                    }
                    if guard.core_watcher {
                        return Err(("busy", "a pending admission watch is already active"));
                    }
                    guard.core_watcher = true;
                    // Admission and this predicate share the ledger lock. A new
                    // request can either be observed here or wake the waiter.
                    while !guard.closing && !guard.has_pending_core_admission(Instant::now()) {
                        let remaining = expires.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        guard = self
                            .changed
                            .wait_timeout(guard, remaining)
                            .expect("fresh ledger")
                            .0;
                    }
                    guard.core_watcher = false;
                }
                if let Some(pressure) = request.pressure {
                    if self.core_pressure_fixture {
                        guard.set_pressure_fixture(pressure).map_err(|_| {
                            ("fixture_failed", "could not update Core pressure helper")
                        })?;
                    }
                    guard.set_pressure(pressure);
                    self.changed.notify_all();
                }
                if let Some(grant) = request.core_grant {
                    guard.grant_core_admission(grant, boot, Instant::now())?;
                    self.changed.notify_all();
                }
                let mut snapshot = if request.core_only {
                    json!({})
                } else {
                    guard.memory_snapshot(self.oci)
                };
                if self.core_admission {
                    snapshot["core_admission"] =
                        json!(guard.core_admission(Instant::now(), observing));
                }
                Ok((Kind::Memory, snapshot))
            }
            Kind::WorkloadControl if self.oci => {
                use crate::wire::WorkloadControl;
                let request: CgroupControl = parse(frame)?;
                let service_cache = matches!(
                    request.operation,
                    WorkloadControl::ReclaimServiceCache | WorkloadControl::ReclaimIdleServiceCache
                );
                let expires = deadline(request.budget_ms)?;
                check(&guard, &request.handle)?;
                guard = self.wait_for_workload_start(guard, &request.handle, expires);
                check(&guard, &request.handle)?;
                if guard.closing {
                    return Err(("busy", "native workload registry is draining"));
                }
                let record = guard
                    .record_mut(&request.handle.workload_id)
                    .filter(|record| {
                        record.phase == Phase::Running
                            && (!service_cache || record.service_cgroup)
                            && record.buildkit_worker
                                == matches!(request.operation, WorkloadControl::ReclaimBuildCache)
                            && record.build_parent.is_none()
                    })
                    .ok_or(("not_running", "control requires a running workload"))?;
                if Instant::now() >= expires {
                    return Err(("deadline_exceeded", "workload control budget elapsed"));
                }
                let path = record.cgroup_path(true);
                let error = |_| {
                    (
                        "control_failed",
                        "native cgroup control could not be confirmed",
                    )
                };
                let mut reply = json!({"handle": request.handle, "confirmed": true});
                match request.operation {
                    WorkloadControl::ReclaimBuildCache
                    | WorkloadControl::ReclaimServiceCache
                    | WorkloadControl::ReclaimIdleServiceCache => {
                        let idle =
                            matches!(request.operation, WorkloadControl::ReclaimIdleServiceCache);
                        let ran_step = !service_cache && std::mem::take(&mut record.ran_build);
                        let activity = self.activity.load(Ordering::Acquire);
                        let mut pending = record.cache.take();
                        let epoch = record.cache.epoch();
                        let generation = guard.highest_sequence;
                        let post_build = !service_cache
                            && self.core_admission
                            && !self.core_pressure_fixture
                            && !guard.pressure
                            && guard
                                .active()
                                .all(|r| r.buildkit_worker || r.build_parent.is_some());
                        let post_service =
                            post_build && std::mem::take(&mut guard.service_exit_pending);
                        // Never hold the ledger across a kernel reclaim. A new RUN
                        // or a worker shutdown stops the next chunk.
                        drop(guard);
                        let budget = |stat: &str| {
                            if idle {
                                pending.as_mut()?.budget(stat)
                            } else if service_cache {
                                crate::memory::service_cache_bytes(stat)
                            } else {
                                crate::memory::build_cache_bytes(stat)
                            }
                        };
                        let stats = crate::kernel_fixture::reclaim_cache(
                            &path,
                            budget,
                            |_| {
                                let ledger = self.ledger.lock().expect("fresh ledger");
                                let id = request.handle.workload_id.as_str();
                                !ledger.closing
                                    && Instant::now() < expires
                                    && ledger.record(id).is_some_and(|record| {
                                        record.handle == request.handle
                                            && record.phase == Phase::Running
                                            && !record.cancelled
                                            && record.terminate_requested.is_none()
                                            && (!idle || record.cache.quiet(epoch))
                                    })
                                    && !ledger
                                        .active()
                                        .any(|r| r.build_parent.as_deref() == Some(id))
                            },
                            !service_cache,
                        );
                        let key = if service_cache {
                            "service_reclaim"
                        } else {
                            "build_reclaim"
                        };
                        reply[key] = json!(stats);
                        if post_build && let Ok(mut cache) = self.daemon_cache.try_lock() {
                            let allowed =
                                || self.idle_runtime(Some((&request.handle, expires)), activity);
                            if post_service
                                && let Some(trace) = crate::kernel_fixture::reclaim_after_services(
                                    &mut cache, allowed,
                                )
                            {
                                reply[key]["post_service"] = json!(trace);
                            }
                            if let Some(trace) = crate::kernel_fixture::reclaim_after_build(
                                &path, &stats, &mut cache, generation, ran_step, allowed,
                            ) {
                                reply[key]["post_build"] = trace;
                            }
                        }
                    }
                    WorkloadControl::Freeze { frozen } => {
                        crate::cgroups::freeze(&path, frozen, expires).map_err(error)?;
                    }
                    WorkloadControl::Limits {
                        limits,
                        disable_swap,
                    } => {
                        if !limits.valid_docker()
                            || (disable_swap
                                && (limits.memory_bytes == 0 || limits.memory_swap_bytes.is_some()))
                        {
                            return Err(("invalid_spec", "invalid Docker resource update"));
                        }
                        crate::cgroups::update_limits(&path, limits, disable_swap)
                            .map_err(error)?;
                        record.memory_limit_bytes = limits.memory_bytes;
                    }
                }
                Ok((Kind::WorkloadControl, reply))
            }
            Kind::Volume if self.oci => {
                let request: VolumeRequest = parse(frame)?;
                if request.boot_id != boot {
                    return Err(("stale_generation", "unexpected native volume boot ID"));
                }
                let expires = deadline(request.budget_ms)?;
                if guard.closing || Instant::now() >= expires {
                    return Err(("busy", "native volume registry is draining"));
                }
                if let VolumeOperation::Remove { name, .. } = &request.operation
                    && guard
                        .active()
                        .any(|record| record.volumes.iter().any(|volume| &volume.name == name))
                {
                    return Err(("in_use", "native volume is owned by a workload"));
                }
                // Keep the request serialized with shutdown through its last fsync.
                request.operation.execute(expires)
            }
            Kind::BuildSnapshot if self.oci && self.core_admission => {
                let request: BuildSnapshotRequest = parse(frame)?;
                if request.boot_id != boot {
                    return Err((
                        "stale_generation",
                        "unexpected native build snapshot boot ID",
                    ));
                }
                let expires = deadline(request.budget_ms)?;
                if guard.closing || Instant::now() >= expires {
                    return Err(("busy", "native build workspace is draining"));
                }
                if !crate::build_snapshot::valid_id(&request.id) {
                    return Err(("malformed", "invalid native build bundle identity"));
                }
                if request.verify_bundle {
                    drop(guard);
                    let bundle = crate::build_snapshot::guest::inspect_bundle(
                        &request.id,
                        &self.image_digest,
                    )
                    .map_err(|message| ("unsupported_option", message))?;
                    if Instant::now() >= expires {
                        return Err((
                            "deadline_exceeded",
                            "build bundle verification budget elapsed",
                        ));
                    }
                    return Ok((Kind::BuildSnapshot, json!(bundle)));
                }
                let snapshot = crate::build_snapshot::guest::inspect(&request.id)
                    .map_err(|_| ("not_found", "native build snapshot is unavailable"))?;
                Ok((Kind::BuildSnapshot, json!(snapshot)))
            }
            Kind::Network if self.oci => {
                let request: NetworkRequest = parse(frame)?;
                if request.boot_id != boot {
                    return Err(("stale_generation", "unexpected boot ID"));
                }
                let expires = deadline(request.budget_ms)?;
                drop(guard);
                self.network(request.operation, boot, expires)
            }
            Kind::Exec if self.oci => {
                let request: Exec = parse(frame)?;
                let expires = deadline(request.budget_ms)?;
                if request
                    .console_id
                    .as_deref()
                    .is_some_and(|id| !request.tty || crate::handshake::unhex::<32>(id).is_err())
                    || request
                        .console_size
                        .is_some_and(|size| !request.tty || size.contains(&0))
                {
                    return Err(("invalid_spec", "invalid exec terminal identity"));
                }
                let stdin = request
                    .stdin
                    .map(|encoded| {
                        base64::engine::general_purpose::STANDARD
                            .decode(encoded)
                            .ok()
                            .filter(|bytes| {
                                bytes.len() <= crate::wire::EXEC_STDIN_LIMIT && !request.tty
                            })
                            .ok_or(("invalid_spec", "invalid attached exec stdin"))
                    })
                    .transpose()?;
                check(&guard, &request.handle)?;
                if guard.closing || guard.exec_active || guard.exec_output.is_some() {
                    return Err(("busy", "the native exec slot is already owned"));
                }
                let (spec, target, id) =
                    guard.exec_target(&request.handle, request.argv, &request.overrides)?;
                let service = guard
                    .record_mut(&request.handle.workload_id)
                    .filter(|r| r.service_cgroup)
                    .map(|record| {
                        let epoch = record.cache.begin();
                        let path = request
                            .observe_service_cache
                            .then(|| record.cgroup_path(true));
                        (epoch, path)
                    });
                guard.exec_active = true;
                drop(guard);
                let publish = |master: &crate::pty::Master| {
                    if let Some(console_id) = &request.console_id {
                        let mut guard = self.ledger.lock().expect("fresh ledger");
                        guard.exec_terminals.push((
                            request.handle.clone(),
                            console_id.clone(),
                            master.clone(),
                        ));
                    }
                };
                let result = crate::exec_fixture::execute(
                    target,
                    id,
                    spec,
                    request.tty,
                    request.console_size,
                    stdin,
                    expires,
                    publish,
                );
                let sample = service
                    .as_ref()
                    .and_then(|(_, path)| path.as_ref())
                    .map(|path| {
                        if result.as_ref().is_ok_and(|r| r.code == Some(0)) {
                            std::fs::read_to_string(path.join("memory.stat")).unwrap_or_default()
                        } else {
                            String::new()
                        }
                    });
                let mut guard = self.ledger.lock().expect("fresh ledger");
                if let Some(console_id) = &request.console_id {
                    guard
                        .exec_terminals
                        .retain(|(handle, id, _)| *handle != request.handle || id != console_id);
                }
                let idle_cache = service.is_some_and(|(epoch, _)| {
                    guard
                        .record_mut(&request.handle.workload_id)
                        .filter(|record| record.handle == request.handle)
                        .is_some_and(|record| {
                            record.cache.finish_exec(epoch, sample.as_deref())
                                && record.phase == Phase::Running
                        })
                });
                guard.exec_active = false;
                self.changed.notify_all();
                match result {
                    Ok(result) => {
                        let (kind, mut reply) = guard.complete_exec(
                            result,
                            connection,
                            request.retain_timeout_output,
                        )?;
                        if idle_cache {
                            reply["idle_service_cache"] = json!(true);
                        }
                        Ok((kind, reply))
                    }
                    Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                        Err(("deadline_exceeded", "native exec exceeded its deadline"))
                    }
                    Err(error) => {
                        eprintln!("native exec failed: {error}");
                        Err((
                            "exec_failed",
                            "native exec could not enter its owned workload",
                        ))
                    }
                }
            }
            Kind::ProcessList if self.oci => {
                let request: ProcessList = parse(frame)?;
                let expires = deadline(request.budget_ms)?;
                check(&guard, &request.handle)?;
                let (spec, _) = guard.archive_target(&request.handle)?;
                let spec = spec.clone();
                drop(guard);
                let (processes, next) = crate::process_list::page(
                    &request.handle.workload_id,
                    &spec,
                    request.after,
                    expires,
                )
                .map_err(|error| match error.kind() {
                    io::ErrorKind::NotFound => ("not_running", "native workload has exited"),
                    io::ErrorKind::TimedOut => {
                        ("deadline_exceeded", "native process list deadline exceeded")
                    }
                    _ => (
                        "process_list_failed",
                        "could not list owned workload processes",
                    ),
                })?;
                Ok((
                    Kind::ProcessList,
                    json!({"processes":processes,"next":next}),
                ))
            }
            Kind::ExecResize if self.oci => {
                let request: ExecResize = parse(frame)?;
                let expiry = deadline(request.budget_ms)?;
                check(&guard, &request.handle)?;
                if request.height == 0 || request.width == 0 {
                    return Err(("invalid_spec", "invalid terminal dimensions"));
                }
                if guard.closing || Instant::now() >= expiry {
                    return Err(("busy", "native exec terminal is unavailable"));
                }
                let (_, _, master) = guard
                    .exec_terminals
                    .iter()
                    .find(|(handle, id, _)| *handle == request.handle && *id == request.console_id)
                    .ok_or(("not_running", "native exec terminal is not active"))?;
                master
                    .resize(request.height, request.width)
                    .map_err(|_| ("control_failed", "native exec terminal resize failed"))?;
                Ok((
                    Kind::ExecResize,
                    json!({
                        "handle": request.handle, "console_id": request.console_id,
                        "height": request.height, "width": request.width,
                    }),
                ))
            }
            Kind::ExecOutput if self.oci => {
                let request: ExecOutput = parse(frame)?;
                if request.boot_id != boot {
                    return Err(("stale_generation", "unexpected native exec output boot ID"));
                }
                if guard.closing || Instant::now() >= deadline(request.budget_ms)? {
                    return Err((
                        "busy",
                        "native exec output request expired or guest is draining",
                    ));
                }
                guard.read_exec_output(request, connection)
            }
            Kind::ImageCopy if self.oci => {
                let request: ImageCopy = parse(frame)?;
                if request.boot_id != boot {
                    return Err((
                        "stale_generation",
                        "unexpected native image archive boot ID",
                    ));
                }
                if guard.closing || Instant::now() >= deadline(request.budget_ms)? {
                    return Err(("busy", "native image archive service is draining"));
                }
                if !matches!(
                    request.operation,
                    crate::workload_copy::Operation::Stat { .. }
                        | crate::workload_copy::Operation::List { .. }
                        | crate::workload_copy::Operation::Read { .. }
                ) {
                    return Err(("invalid_spec", "image archive is read-only"));
                }
                let (lower, _) = crate::sandbox_fixture::image_lower(&request.digest)
                    .map_err(|_| ("not_found", "verified image root is unavailable"))?;
                let root = fs::File::open(lower)
                    .map_err(|_| ("not_found", "could not retain verified image root"))?;
                let reply = crate::workload_copy::Store::default()
                    .operate(&root, request.operation, connection, "", (0, 0))
                    .map_err(|error| match error.kind() {
                        io::ErrorKind::NotFound => {
                            ("not_found", "image archive path was not found")
                        }
                        _ => ("archive_rejected", "invalid verified image archive request"),
                    })?;
                Ok((Kind::ImageCopy, reply))
            }
            Kind::Copy if self.oci => {
                let request: WorkloadCopy = parse(frame)?;
                if request.boot_id != boot {
                    return Err(("stale_generation", "unexpected native archive boot ID"));
                }
                let expires = deadline(request.budget_ms)?;
                check(&guard, &request.handle)?;
                if matches!(
                    &request.operation,
                    crate::workload_copy::Operation::Stat { .. }
                        | crate::workload_copy::Operation::Begin(_)
                ) {
                    guard = self.wait_for_workload_start(guard, &request.handle, expires);
                    check(&guard, &request.handle)?;
                }
                if guard.closing {
                    return Err(("busy", "native archive service is draining"));
                }
                if Instant::now() >= expires {
                    return Err((
                        "deadline_exceeded",
                        "native workload archive request expired",
                    ));
                }
                let (spec, pidfd) = guard
                    .record(&request.handle.workload_id)
                    .filter(|record| record.phase == Phase::Running)
                    .and_then(|record| record.exec_context.as_ref())
                    .ok_or(("not_running", "archive requires a running native workload"))?;
                let ids = (spec.uid, spec.gid);
                let target = pidfd
                    .try_clone()
                    .map_err(|_| ("busy", "cannot retain native archive target"))?;
                let root = crate::exec_fixture::target_root(&target)
                    .map_err(|_| ("not_running", "cannot retain native archive root"))?;
                if Instant::now() >= expires {
                    return Err((
                        "deadline_exceeded",
                        "native workload archive request expired",
                    ));
                }
                let reply = guard
                    .copies
                    .operate(
                        &root,
                        request.operation,
                        connection,
                        &request.handle.workload_id,
                        ids,
                    )
                    .map_err(archive_failure)?;
                Ok((Kind::Copy, reply))
            }
            Kind::Account if self.oci => {
                let request: ImageAccount = parse(frame)?;
                if request.boot_id != boot {
                    return Err(("stale_generation", "unexpected image account boot ID"));
                }
                if request.image_digest != self.image_digest
                    && !guard.images.contains(&request.image_digest)
                {
                    return Err(("not_found", "image is not installed for account resolution"));
                }
                let (uid, gid) =
                    crate::image_account::resolve_image(&request.image_digest, &request.account)
                        .map_err(|_| {
                            ("unknown_account", "unknown or unmapped OCI image account")
                        })?;
                Ok((Kind::Account, json!({"uid":uid,"gid":gid})))
            }
            Kind::Input if self.oci => {
                let request: WorkloadInput = parse(frame)?;
                let expires = deadline(request.budget_ms)?;
                check(&guard, &request.handle)?;
                if guard.closing || Instant::now() >= expires {
                    return Err(("busy", "native workload input is unavailable"));
                }
                let record = guard
                    .record_mut(&request.handle.workload_id)
                    .filter(|record| record.phase == Phase::Running)
                    .ok_or(("not_running", "input requires a running native workload"))?;
                let Some(writer) = record.input.as_mut() else {
                    return Err(("input_closed", "native workload input is closed"));
                };
                let accepted = if let Some(data) = request.data {
                    const LIMIT: usize = crate::workload_input::CHUNK;
                    if data.is_empty() || data.len() > LIMIT.div_ceil(3) * 4 {
                        return Err(("malformed", "invalid workload input size"));
                    }
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(|_| ("malformed", "invalid workload input encoding"))?;
                    if bytes.is_empty() || bytes.len() > LIMIT {
                        return Err(("malformed", "invalid workload input size"));
                    }
                    match crate::workload_input::write(writer, &bytes) {
                        Ok(accepted) => accepted,
                        Err(_) => {
                            record.input = None;
                            return Err(("input_closed", "native workload input pipe closed"));
                        }
                    }
                } else {
                    record.input = None;
                    true
                };
                Ok((Kind::Input, json!({"accepted":accepted})))
            }
            Kind::Status | Kind::Cancel => {
                let request: Control = parse(frame)?;
                deadline(request.budget_ms)?;
                check(&guard, &request.handle)?;
                let record = guard
                    .record_mut(&request.handle.workload_id)
                    .expect("checked record");
                match (frame.kind, request.signal) {
                    (Kind::Cancel, None | Some(9)) => {
                        record.cancel();
                        self.changed.notify_all();
                    }
                    (Kind::Cancel, Some(signal))
                        if self.oci && crate::spec::valid_workload_signal(signal) =>
                    {
                        record
                            .terminate(signal)
                            .map_err(|_| ("control_failed", "native termination channel failed"))?;
                        if self.core_admission {
                            self.changed.notify_all();
                        }
                    }
                    (Kind::Status, None) => {}
                    _ => return Err(("unsupported_option", "unsupported native control signal")),
                }
                Ok((Kind::State, record.state()))
            }
            Kind::Wait => {
                let request: Wait = parse(frame)?;
                let expires = deadline(request.budget_ms)?;
                check(&guard, &request.handle)?;
                if guard.waiting >= crate::handshake::MAX_CONNECTIONS - 1 {
                    return Err(("busy", "one connection is reserved for cancellation"));
                }
                guard.waiting += 1;
                let mut sampled = false;
                let reply = loop {
                    if let Err(error) = check(&guard, &request.handle) {
                        break Err(error);
                    }
                    let record = guard
                        .record(&request.handle.workload_id)
                        .expect("checked record");
                    let cursors = request.live_output.as_ref();
                    if cursors.is_some_and(|cursors| {
                        cursors.stdout > record.stdout.bytes.len()
                            || cursors.stderr > record.stderr.bytes.len()
                    }) {
                        break Err(("malformed", "live output cursor exceeds captured data"));
                    }
                    // Piggyback on an existing host observation. Read at most
                    // once per Wait, outside the ledger. Recheck the generation
                    // and activity token before committing the sample.
                    if !sampled
                        && cursors.is_some()
                        && record.phase == Phase::Running
                        && record.service_cgroup
                        && record.cache.sample_due()
                        && Instant::now() < expires
                    {
                        sampled = true;
                        let epoch = record.cache.epoch();
                        let path = record.cgroup_path(true);
                        drop(guard);
                        let stat = fs::read_to_string(path.join("memory.stat")).unwrap_or_default();
                        guard = self.ledger.lock().expect("fresh ledger");
                        if !guard.closing
                            && let Some(record) = guard.record_mut(&request.handle.workload_id)
                            && record.handle == request.handle
                            && record.phase == Phase::Running
                            && record.cache.quiet(epoch)
                            && record.cache.sample_due()
                            && record.cache.observe(&stat)
                        {
                            let mut state = record.state();
                            state["idle_service_cache"] = json!(true);
                            break Ok((Kind::State, state));
                        }
                        continue;
                    }
                    if record.revision > request.after_revision || record.phase.terminal() {
                        let mut state = record.state();
                        if request.terminal_output && record.phase == Phase::Removed {
                            let (stdout, stderr) =
                                cursors.map_or((0, 0), |cursors| (cursors.stdout, cursors.stderr));
                            state["terminal_output"] = output_bundle(record, stdout, stderr, true);
                        }
                        if record.phase.terminal()
                            && self.trace_core_latency
                            && let Some(trace) = &record.trace
                        {
                            state["guest_phase_ns"]["terminal_reply"] =
                                json!(trace.admitted.elapsed().as_nanos());
                        }
                        break Ok((Kind::State, state));
                    }
                    if let Some(cursors) = cursors.filter(|cursors| {
                        cursors.stdout < record.stdout.bytes.len()
                            || cursors.stderr < record.stderr.bytes.len()
                    }) {
                        let mut state = record.state();
                        state["live_output"] =
                            output_bundle(record, cursors.stdout, cursors.stderr, false);
                        break Ok((Kind::State, state));
                    }
                    let remaining = expires.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break Err(("deadline_exceeded", "workload remains admitted"));
                    }
                    guard = self
                        .changed
                        .wait_timeout(guard, remaining)
                        .expect("fresh ledger")
                        .0;
                };
                guard.waiting -= 1;
                reply
            }
            Kind::Output => {
                let request: Output = parse(frame)?;
                let expires = deadline(request.budget_ms)?;
                if !matches!(request.stream.as_str(), "stdout" | "stderr")
                    || !(1..=OUTPUT_CHUNK_LIMIT).contains(&request.max_bytes)
                {
                    return Err(("malformed", "invalid output stream or reply bound"));
                }
                loop {
                    check(&guard, &request.handle)?;
                    let record = guard
                        .record(&request.handle.workload_id)
                        .expect("checked record");
                    let output = if request.stream == "stdout" {
                        &record.stdout
                    } else {
                        &record.stderr
                    };
                    if request.offset > output.bytes.len() {
                        return Err(("malformed", "invalid output cursor"));
                    }
                    if !request.follow
                        || request.offset < output.bytes.len()
                        || output.dropped != 0
                        || record.phase.terminal()
                    {
                        return Ok((
                            Kind::OutputChunk,
                            output_chunk(
                                output,
                                request.offset,
                                request.max_bytes,
                                record.phase.terminal(),
                            ),
                        ));
                    }
                    let remaining = expires.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(("deadline_exceeded", "no further output is available"));
                    }
                    if guard.waiting >= crate::handshake::MAX_CONNECTIONS - 1 {
                        return Err(("busy", "one connection is reserved for cancellation"));
                    }
                    guard.waiting += 1;
                    guard = self
                        .changed
                        .wait_timeout(guard, remaining)
                        .expect("fresh ledger")
                        .0;
                    guard.waiting -= 1;
                }
            }
            _ => Err((
                "unsupported_option",
                "operation is not available in this fixture",
            )),
        }
    }

    pub(crate) fn prepare_layer_stream(
        &self,
        frame: Frame,
        stream: &mut Stream,
        boot: &str,
        connection: ConnectionId,
    ) -> Result<(), WireError> {
        self.note_activity();
        let request: crate::wire::LayerPrepare = frame.decode()?;
        if request.boot_id != boot || !request.valid() {
            return write_error(
                stream,
                frame.id,
                "malformed",
                "invalid streamed layer request",
            );
        }
        let end = Instant::now() + Duration::from_millis(request.budget_ms);
        stream.deadline(Some(end));
        let fd = stream.as_raw_fd();
        let check = || -> anyhow::Result<()> {
            anyhow::ensure!(
                Instant::now() < end,
                "streamed preparation deadline elapsed"
            );
            anyhow::ensure!(!self.ledger.lock().unwrap().closing, "guest is draining");
            let mut event = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let result = unsafe { libc::poll(&mut event, 1, 0) };
            anyhow::ensure!(
                result >= 0
                    && event.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0,
                "streamed preparation disconnected"
            );
            Ok(())
        };
        let correlation = format!(
            "{}:{}",
            crate::handshake::hex(&connection),
            crate::handshake::hex(&frame.id)
        );
        let profile =
            crate::startup_profile::Scope::with_devices(request.profile, correlation.clone());
        let phase =
            crate::startup_profile::Span::new("streamed_layer_request", &request.manifest, true);
        let service = self.layers.as_ref().expect("negotiated layer store");
        let mut result = service.prepare_stream(&request, connection, frame.id, stream, &check);
        if result.is_ok() {
            phase.success(0);
        } else {
            drop(phase);
        }
        if let Some(report) = profile.finish(result.is_ok()) {
            let summary = service.save_profile(connection, report);
            if let Ok(reply) = &mut result {
                reply["profile"] = summary;
            }
        }
        match result {
            Ok(reply) => {
                Frame::write(stream, Kind::LayerPrepare, frame.id, &reply).map_err(|error| {
                    error.at_request("verified layer completion write", frame.kind, frame.id)
                })
            }
            Err(error) => {
                // Never parse another frame after a possibly incomplete body.
                // Return the correlated rejection before dropping the socket.
                crate::layer_stream::reject(stream, frame.id, &error, Instant::now() >= end)?;
                Err(io::Error::other(format!(
                    "layer_stream_failed request={correlation} index={} error={error:#}",
                    request.index
                ))
                .into())
            }
        }
    }

    pub(crate) fn image_upload(
        &self,
        frame: Frame,
        stream: &mut Stream,
        boot: &str,
        connection: ConnectionId,
    ) -> Result<(), WireError> {
        let prepare = || -> Result<crate::wire::ImageUpload, Failure> {
            let request: crate::wire::ImageUpload = frame
                .decode()
                .map_err(|_| ("malformed", "invalid image upload header"))?;
            if request.boot_id != boot {
                return Err(("stale_generation", "unexpected boot ID"));
            }
            if !request.valid() {
                return Err(("malformed", "invalid image upload bounds"));
            }
            let guard = self.ledger.lock().expect("fresh ledger");
            if guard.closing {
                return Err(("busy", "fresh fixture is draining"));
            }
            drop(guard);
            if let Some(layers) = &self.layers
                && layers.owns(&request.transfer, connection)
            {
                layers
                    .check_write(
                        &request.transfer,
                        connection,
                        request.offset,
                        request.length,
                    )
                    .map_err(|_| ("malformed", "invalid layer upload"))?;
            } else {
                self.ledger.lock().unwrap().images.check_write(
                    &request.transfer,
                    connection,
                    request.offset,
                    request.length,
                )?;
            }
            Ok(request)
        };
        let request = match prepare() {
            Ok(request) => request,
            Err((code, message)) => {
                write_error(stream, frame.id, code, message)?;
                return Ok(());
            }
        };
        crate::image_upload::receive(&request, frame.id, stream, |bytes| {
            let guard = self.ledger.lock().expect("fresh ledger");
            if guard.closing {
                Err(("busy", "fresh fixture is draining"))
            } else {
                drop(guard);
                if let Some(layers) = &self.layers
                    && layers.owns(&request.transfer, connection)
                {
                    layers
                        .write(&request.transfer, connection, request.offset, bytes)
                        .map_err(|error| {
                            if let Some(reply) = crate::layer_stream::storage_error(&error) {
                                reply
                            } else if error.to_string().contains("quota")
                                || error.to_string().contains("image limit exceeded")
                            {
                                ("capacity", "layer store disk quota exceeded")
                            } else {
                                ("layer_write_failed", "layer transfer write failed")
                            }
                        })
                } else {
                    self.ledger.lock().unwrap().images.write_bytes(
                        &request.transfer,
                        connection,
                        request.offset,
                        bytes,
                    )
                }
            }
        })
    }

    pub(crate) fn has_layers(&self) -> bool {
        self.layers.is_some()
    }

    fn layer_operation(
        &self,
        frame: &Frame,
        stream: &mut Stream,
        boot: &str,
        connection: ConnectionId,
        profiling: bool,
    ) -> Result<(), WireError> {
        use anyhow::{Context, ensure};
        let profile = crate::startup_profile::Scope::with_devices(
            profiling,
            if profiling {
                format!(
                    "{}:{}",
                    crate::handshake::hex(&connection),
                    crate::handshake::hex(&frame.id)
                )
            } else {
                String::new()
            },
        );
        let phase = crate::startup_profile::Span::new("layer_request", boot, true);
        let mut outcome = (|| -> anyhow::Result<Value> {
            let service = self.layers.as_ref().context("layer store is unavailable")?;
            let request: crate::layer_service::Request = frame.decode()?;
            ensure!(request.boot_id == boot, "stale layer-store generation");
            ensure!(
                (1..=30000).contains(&request.budget_ms),
                "invalid layer deadline"
            );
            let end = Instant::now() + Duration::from_millis(request.budget_ms);
            let check = || -> anyhow::Result<()> {
                ensure!(Instant::now() < end, "layer preparation deadline elapsed");
                ensure!(!self.ledger.lock().unwrap().closing, "guest is draining");
                let mut event = libc::pollfd {
                    fd: stream.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let result = unsafe { libc::poll(&mut event, 1, 0) };
                ensure!(
                    result >= 0
                        && event.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) == 0,
                    "layer preparation connection closed"
                );
                if event.revents & libc::POLLIN != 0 {
                    let mut byte = 0u8;
                    let size = unsafe {
                        libc::recv(
                            stream.as_raw_fd(),
                            (&mut byte as *mut u8).cast(),
                            1,
                            libc::MSG_PEEK | libc::MSG_DONTWAIT,
                        )
                    };
                    ensure!(size != 0, "layer preparation disconnected");
                }
                Ok(())
            };
            service.handle(
                request,
                connection,
                end,
                check,
                |config, chain| {
                    let mut ledger = self.ledger.lock().unwrap();
                    ensure!(
                        !ledger.closing && config != self.image_digest,
                        "cannot publish guest image"
                    );
                    ledger.images.register_layer(config, chain);
                    Ok(())
                },
                |config| {
                    let mut ledger = self.ledger.lock().unwrap();
                    ensure!(
                        !ledger.closing
                            && config != self.image_digest
                            && !ledger.active().any(|record| record.image_digest == config),
                        "image is pinned by a container"
                    );
                    ledger.images.forget_layer(config);
                    Ok(())
                },
            )
        })();
        if outcome.is_ok() {
            phase.success(0);
        } else {
            drop(phase);
        }
        if let Some(report) = profile.finish(outcome.is_ok())
            && let Some(service) = &self.layers
        {
            let summary = service.save_profile(connection, report);
            if let Ok(value) = &mut outcome {
                value["profile"] = summary;
            }
        }
        stream.deadline(Some(Instant::now() + Duration::from_secs(2)));
        match outcome {
            Ok(value) => Frame::write(stream, Kind::Image, frame.id, &value),
            Err(error) => {
                let code = if let Some((code, _)) = crate::layer_stream::storage_error(&error) {
                    code
                } else if error.to_string().contains("quota")
                    || error.to_string().contains("image limit exceeded")
                {
                    "capacity"
                } else {
                    "layer_preparation_failed"
                };
                write_error(stream, frame.id, code, &format!("{error:#}"))
            }
        }
        .map_err(|error| error.at_request("layer operation reply write", frame.kind, frame.id))
    }

    pub(crate) fn dispatch(
        self: &Arc<Self>,
        frame: Frame,
        stream: &mut Stream,
        boot: &str,
        connection: ConnectionId,
    ) -> Result<(), WireError> {
        if frame.kind == Kind::Image {
            self.note_activity();
        }
        if frame.kind == Kind::Image
            && let Ok(value) = frame.decode::<Value>()
            && value["operation"]["action"]
                .as_str()
                .is_some_and(|action| action.starts_with("layer_"))
        {
            let profiling = value["operation"]["profile"].as_bool().unwrap_or(false)
                && value["operation"]["action"] != "layer_profile_read";
            return self.layer_operation(&frame, stream, boot, connection, profiling);
        }
        let reply = self.operation(&frame, boot, connection);
        if let Some(dropped) = &self.lost_exec_reply
            && frame.kind == Kind::Exec
            && matches!(&reply, Ok((Kind::Exec, state)) if state["exit_code"] == 0)
            && frame
                .decode::<Exec>()
                .is_ok_and(|request| request.argv == ["/bin/echo", "conjet-owned-daemon-reply"])
            && !dropped.swap(true, Ordering::AcqRel)
        {
            // The successful exec has completed. Returning without its frame
            // leaves the caller to detect the missing reply on this connection.
            return Ok(());
        }
        stream.deadline(Some(Instant::now() + Duration::from_secs(2)));
        match reply {
            Ok((kind, reply)) => Frame::write(stream, kind, frame.id, &reply),
            Err((code, message)) => write_error(stream, frame.id, code, message),
        }
        .map_err(|error| error.at_request("guest operation reply write", frame.kind, frame.id))
    }

    pub(crate) fn dispatch_build(
        self: &Arc<Self>,
        frame: Frame,
        stream: &mut Stream,
        boot: &str,
        worker_cgroup: Option<&str>,
    ) -> Result<(), WireError> {
        stream.deadline(Some(Instant::now() + Duration::from_secs(2)));
        let reply = frame
            .decode()
            .map_err(|_| ("malformed", "invalid build runtime request"))
            .and_then(|request| {
                let owner = worker_cgroup
                    .map(|cgroup| {
                        self.ledger
                            .lock()
                            .expect("fresh ledger")
                            .build_worker(cgroup)
                            .map(|record| record.handle.workload_id.clone())
                            .ok_or(("stale_generation", "BuildKit worker lease ended"))
                    })
                    .transpose()?;
                self.build_operation(request, boot, owner)
            });
        match reply {
            Ok(body) => Frame::write(stream, Kind::BuildRuntime, frame.id, &body),
            Err((code, detail)) => write_error(stream, frame.id, code, detail),
        }
    }

    pub(crate) fn owns_build_worker(&self, cgroup: &str) -> bool {
        self.ledger
            .lock()
            .expect("fresh ledger")
            .build_worker(cgroup)
            .is_some()
    }

    pub(crate) fn build_registry_current(&self, owner: &str) -> bool {
        let current = self
            .build_registry
            .read()
            .expect("build registry")
            .as_ref()
            .is_some_and(|registry| registry.owner == owner && !registry.stop.requested());
        current
            && self
                .ledger
                .lock()
                .expect("fresh ledger")
                .record(owner)
                .is_some_and(|record| {
                    record.buildkit_registry
                        && !record.cancelled
                        && record.terminate_requested.is_none()
                        && !record.phase.terminal()
                })
    }

    pub(crate) fn accept_build_registry(&self) -> io::Result<(String, std::net::TcpStream)> {
        let (owner, expected, stream, peer) = {
            let registry = self.build_registry.read().expect("build registry");
            let registry = registry.as_ref().ok_or(io::ErrorKind::WouldBlock)?;
            crate::socket::wait(
                registry.listener.as_raw_fd(),
                libc::POLLIN,
                Some(&registry.stop),
                Some(Instant::now() + Duration::from_millis(150)),
            )?;
            let (stream, peer) = registry.listener.accept()?;
            (registry.owner.clone(), registry.address, stream, peer)
        };
        if peer.ip() != std::net::IpAddr::V4(expected) || !self.build_registry_current(&owner) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok((owner, stream))
    }

    fn prepare_worker_build(
        &self,
        owner: &str,
        id: &str,
    ) -> Result<(LaunchSpec, WorkerBuild), Failure> {
        let (pidfd, volume, worker_image, snapshotter) = {
            let ledger = self.ledger.lock().expect("fresh ledger");
            let record = ledger
                .record(owner)
                .filter(|record| {
                    record.phase == Phase::Running
                        && record.buildkit_worker
                        && !record.cancelled
                        && record.terminate_requested.is_none()
                })
                .ok_or(("stale_generation", "BuildKit worker lease ended"))?;
            let (worker, pidfd) = record
                .exec_context
                .as_ref()
                .ok_or(("stale_generation", "missing BuildKit worker process lease"))?;
            let snapshotter = worker
                .buildkit_snapshotter()
                .ok_or(("stale_generation", "missing BuildKit snapshotter identity"))?;
            let volume = record
                .worker_cache()
                .cloned()
                .ok_or(("stale_generation", "missing BuildKit worker cache lease"))?;
            (
                pidfd
                    .try_clone()
                    .map_err(|_| ("busy", "could not retain BuildKit process lease"))?,
                volume,
                worker.image_digest.clone(),
                snapshotter,
            )
        };
        let root = crate::exec_fixture::target_root(&pidfd).map_err(|_| {
            (
                "stale_generation",
                "could not open live BuildKit worker root",
            )
        })?;
        let mountinfo = crate::exec_fixture::target_mountinfo(&pidfd).map_err(|_| {
            (
                "stale_generation",
                "could not open live BuildKit worker mounts",
            )
        })?;
        let bundle = crate::build_snapshot::guest::read_worker_config(
            &root,
            &mountinfo,
            &volume,
            id,
            snapshotter,
        )
        .map_err(|error| {
            eprintln!("BuildKit bundle verification failed: {error}");
            (
                "stale_generation",
                "could not verify live BuildKit bundle and rootfs",
            )
        })?;
        let snapshot = bundle.identity(id.to_owned()).map_err(|_| {
            (
                "stale_generation",
                "could not retain live BuildKit root identity",
            )
        })?;
        let mut intake = crate::build_snapshot::bundle::parse_live(
            &bundle.config,
            snapshot,
            &self.image_digest,
            &worker_image,
            snapshotter,
        )
        .map_err(|reason| ("unsupported_option", reason))?;
        let spec = &mut intake.spec;
        if intake.inherit_worker_network {
            let proxy = format!(
                "http://{}:{}",
                BridgeScope::BuiltIn.gateway(),
                crate::spec::BUILDKIT_REGISTRY_PORT
            );
            for name in ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"] {
                if !spec
                    .env
                    .iter()
                    .any(|value| value.starts_with(&format!("{name}=")))
                {
                    spec.env.push(format!("{name}={proxy}"));
                }
            }
        }
        let home = spec.env.iter().position(|value| value.starts_with("HOME="));
        if home.is_none_or(|index| spec.env[index] == "HOME=") {
            let home_value = bundle.default_home(spec.uid).map_err(|_| {
                (
                    "invalid_spec",
                    "could not read BuildKit snapshot home directory",
                )
            })?;
            let home_value = format!("HOME={home_value}");
            if let Some(index) = home {
                spec.env[index] = home_value;
            } else {
                spec.env.push(home_value);
            }
        }
        let detached = bundle.clone_root(&pidfd).map_err(|error| {
            eprintln!("BuildKit detach verification failed: {error}");
            (
                "invalid_spec",
                "could not detach verified BuildKit snapshot",
            )
        })?;
        let mounts = LiveMounts::capture(
            detached,
            &bundle.executor,
            &bundle.cache,
            &root,
            &pidfd,
            &intake,
        )
        .map_err(|error| {
            eprintln!("BuildKit auxiliary mount verification failed: {error}");
            (
                "invalid_spec",
                "could not pin verified BuildKit auxiliary mounts",
            )
        })?
        .with_session_mounts(&root, &pidfd, &intake)
        .map_err(|reason| ("invalid_spec", reason))?
        .with_data_mounts(
            &bundle,
            crate::build_snapshot::guest::WorkerMountScope {
                root: &root,
                pidfd: &pidfd,
                mountinfo: &mountinfo,
                volume_name: &volume.name,
                snapshotter,
            },
            &intake,
        )
        .map_err(|error| {
            eprintln!("BuildKit RUN data mount verification failed: {error}");
            (
                "invalid_spec",
                "could not pin verified BuildKit RUN data mount",
            )
        })?;
        Ok((
            intake.spec,
            WorkerBuild {
                owner: owner.to_owned(),
                frontend: intake.metadata.is_some(),
                volume,
                mounts,
            },
        ))
    }

    fn build_operation(
        self: &Arc<Self>,
        request: BuildRuntimeRequest,
        boot: &str,
        owner: Option<String>,
    ) -> Result<Value, Failure> {
        if !self.oci || !self.core_admission {
            return Err(("unsupported_option", "build runtime requires native Core"));
        }
        if request.boot_id != boot {
            return Err(("stale_generation", "unexpected build runtime boot"));
        }
        if !crate::build_snapshot::valid_id(&request.id) {
            return Err(("malformed", "invalid build runtime ID"));
        }
        let mut runtime = self.build_runtime.lock().expect("build runtime");
        if runtime
            .deleted
            .iter()
            .any(|(scope, id)| scope == &owner && id == &request.id)
        {
            return match request.operation {
                BuildOperation::Delete => Ok(json!({"deleted": true})),
                _ => Err(("stale_generation", "build runtime was already deleted")),
            };
        }
        if matches!(request.operation, BuildOperation::Run)
            && !runtime
                .active
                .iter()
                .any(|b| b.id == request.id && b.owner == owner)
        {
            if runtime.sequence >= BUILD_GENERATIONS as u64
                || runtime.active.len() >= OCI_CONCURRENCY
            {
                return Err(("busy", "build runtime boot generation budget is exhausted"));
            }
            let (spec, live) = if let Some(owner) = &owner {
                let (spec, live) = self.prepare_worker_build(owner, &request.id)?;
                (spec, Some(live))
            } else {
                let bundle = crate::build_snapshot::guest::seal_worker_bundle(
                    &request.id,
                    &self.image_digest,
                )
                .map_err(|reason| ("unsupported_option", reason))?;
                (bundle.spec, None)
            };
            let intent: [u8; 16] = random().map_err(|_| ("busy", "unavailable build identity"))?;
            let expires = Instant::now() + Duration::from_secs(3);
            // A locally allocated sequence must not consume the host
            // adapter's authenticated request sequence.
            runtime.sequence += 1;
            let launch = LaunchRequest {
                initial_files: Vec::new(),
                boot_id: boot.to_owned(),
                sequence: BUILD_SEQUENCE_BASE + runtime.sequence,
                operation_id: Some(hex(&intent)),
                budget_ms: 3000,
                spec,
            };
            let launch = launch
                .validate()
                .map_err(|error| (error.code(), "invalid build launch"))?;
            let open_stdin = launch.request().spec.open_stdin;
            let (_, mut state) = self.admit(launch, boot, expires, false, true, live)?;
            state["stdin"] = json!(open_stdin);
            let handle = serde_json::from_value(state["handle"].clone())
                .expect("typed build workload handle");
            runtime.active.push(ActiveBuild {
                open_stdin,
                offsets: [0, 0],
                id: request.id,
                handle,
                owner,
            });
            return Ok(state);
        }
        let index = runtime
            .active
            .iter()
            .position(|b| b.id == request.id && b.owner == owner)
            .ok_or(("not_found", "unknown build runtime ID"))?;
        let active = &mut runtime.active[index];
        let handle = &active.handle;
        let mut ledger = self.ledger.lock().expect("fresh ledger");
        let record = ledger
            .record_mut(&handle.workload_id)
            .filter(|record| record.handle == *handle)
            .ok_or((
                "cleanup_failed",
                "build runtime ownership could not be reconciled",
            ))?;
        match request.operation {
            BuildOperation::Run => {
                let mut state = record.state();
                state["stdin"] = json!(active.open_stdin);
                Ok(state)
            }
            BuildOperation::Status { stdout, stderr } => {
                if stdout < active.offsets[0]
                    || stdout - active.offsets[0] > record.stdout.bytes.len()
                {
                    return Err(("malformed", "invalid build output cursor"));
                }
                if stderr < active.offsets[1]
                    || stderr - active.offsets[1] > record.stderr.bytes.len()
                {
                    return Err(("malformed", "invalid build output cursor"));
                }
                record
                    .stdout
                    .acknowledge(&mut active.offsets[0], stdout)
                    .map_err(|_| ("malformed", "invalid build stdout cursor"))?;
                record
                    .stderr
                    .acknowledge(&mut active.offsets[1], stderr)
                    .map_err(|_| ("malformed", "invalid build stderr cursor"))?;
                self.changed.notify_all();
                let mut state = record.state();
                state["cancelled"] = json!(record.cancelled);
                let mut output = output_bundle(record, 0, 0, record.phase.terminal());
                for (name, base) in [("stdout", stdout), ("stderr", stderr)] {
                    let next = output[name]["next_offset"].as_u64().unwrap();
                    output[name]["offset"] = json!(base);
                    output[name]["next_offset"] = json!(base as u64 + next);
                }
                state["build_output"] = output;
                Ok(state)
            }
            BuildOperation::Input { data } => {
                if record.phase.terminal() {
                    return Err(("input_closed", "build already exited"));
                }
                let Some(writer) = record.input.as_mut() else {
                    return Ok(json!({"accepted": false}));
                };
                let accepted = if let Some(data) = data {
                    const LIMIT: usize = crate::workload_input::CHUNK;
                    if data.len() > LIMIT.div_ceil(3) * 4 {
                        return Err(("malformed", "build input too large"));
                    }
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(data)
                        .map_err(|_| ("malformed", "invalid build input encoding"))?;
                    if bytes.is_empty() || bytes.len() > LIMIT {
                        return Err(("malformed", "invalid build input size"));
                    }
                    crate::workload_input::write(writer, &bytes)
                        .map_err(|_| ("input_closed", "build input pipe closed"))?
                } else {
                    record.input = None;
                    true
                };
                Ok(json!({"accepted": accepted}))
            }
            BuildOperation::Kill => {
                record.cancel();
                self.changed.notify_all();
                Ok(record.state())
            }
            BuildOperation::Delete => {
                if record.phase != Phase::Removed {
                    return Err(("busy", "build runtime cleanup has not been verified"));
                }
                record.build_runtime_owned = false;
                runtime.active.remove(index);
                runtime.deleted.push((owner, request.id));
                Ok(json!({"deleted": true}))
            }
        }
    }

    pub(crate) fn drain(&self, deadline: Instant) -> bool {
        let mut ledger = self.ledger.lock().expect("fresh ledger");
        ledger.closing = true;
        let pressure_cleaned = ledger.set_pressure_fixture(false).is_ok();
        loop {
            if !ledger.exec_active
                && ledger.exec_streams == 0
                && ledger.archive_downloads == 0
                && !ledger.copies.stream_active()
                && ledger.records.iter().all(|record| record.phase.terminal())
            {
                let cleaned = !ledger
                    .active()
                    .any(|record| record.phase == Phase::CleanupFailed);
                drop(ledger);
                let resolvers = std::mem::take(
                    &mut *self.private_resolvers.lock().expect("workload resolvers"),
                );
                let leaked = !resolvers.is_empty();
                for (_, resolver) in resolvers {
                    let _ = resolver.close();
                }
                let cleaned = cleaned && !leaked && pressure_cleaned;
                let mut networks = self.private_networks.lock().expect("private bridges");
                let fabrics =
                    std::mem::take(&mut *self.overlays.lock().expect("private overlay registry"));
                let cleaned = fabrics.into_values().fold(cleaned, |result, runtime| {
                    runtime.fabric.close().is_ok() && result
                });
                return networks
                    .iter_mut()
                    .filter_map(Option::take)
                    .fold(cleaned, |clean, network| network.close().is_ok() && clean);
            }
            for record in &mut ledger.records {
                record.cancel();
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            ledger = self
                .changed
                .wait_timeout(ledger, remaining)
                .expect("fresh ledger")
                .0;
        }
    }
}

fn spec_digest(spec: &LaunchSpec) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(spec).expect("typed specification")).into()
}
