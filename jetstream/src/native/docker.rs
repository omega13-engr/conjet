//! Bounded Docker compatibility endpoint for the isolated OCI candidate.
mod archive;
mod bind;
mod bind_fuse;
mod build_api;
mod build_mirror;
mod build_pressure;
mod build_proxy;
mod build_registry;
mod buildkit;
mod buildkit_hijack;
mod commit;
mod container_store;
mod discovery;
mod events;
mod exec;
mod health;
mod host_gateway;
mod http;
mod image;
mod image_summary;
mod image_time;
mod managed_companion;
mod namespace;
mod network;
mod network_ipam;
mod node_pid1;
mod overlay;
mod platform;
mod port;
mod process_list;
mod project_bind;
pub(super) use project_bind::{serve_qemu, ProjectOptions};
mod prune;
mod public_registry;
mod registry;
mod registry_auth;
mod registry_push;
mod registry_tls;
mod request;
mod restart_policy;
mod swarm;
pub(super) mod timing;
mod volume;
mod websocket;
mod workload_copy;
mod workload_input;

pub(super) use image::{install, InstallOptions};
pub(super) use platform::LinuxPlatform;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context};
use base64::Engine;
use clap::Args;
use conjet_launch_service::handshake::{hex, random, Key};
use conjet_launch_service::spec::{workload_output_limit, BridgeScope, REGISTRY_CONFIG};
use conjet_launch_service::wire::{Kind, WireError, IMAGE_STORAGE_FULL, LAYER_STORE_FULL};
use serde_json::{json, Value};

use super::{client, session};

pub(super) const COMPARISON_SCRATCH: &str = "/Volumes/ExternalSSD/dev_workspace/tmp";
const BACKEND: &str = "jetstream-native-oci";
const PLATFORM: &str = "Conjet Native OCI";
// Match the built-in gateway's 17 control/session pairs, plus eight API
// requests for worker exec, status and cleanup. Both layers remain bounded.
const CONNECTIONS: usize = 2 * 17 + 8;
const CONTAINERS: usize = 8;
const KILL: u8 = 9;
const TERM: u8 = 15;
// ManagedNativeDocker gives the adapter 15 seconds to stop, including
// worker cleanup and persisting exit codes.
const SHUTDOWN_GRACE_SECS: u64 = 10;
const CHUNK: usize = 8192;
static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Args)]
pub(super) struct Options {
    #[arg(long)]
    native_session: PathBuf,
    #[arg(long)]
    socket: PathBuf,
    #[arg(long)]
    receipt: PathBuf,
    #[arg(long)]
    image: String,
    #[arg(long)]
    image_store: Option<PathBuf>,
    #[arg(long, requires = "image_store")]
    registry: Option<SocketAddr>,
    /// Use the profile's explicitly trusted private HTTPS registry authorities.
    #[arg(long, requires = "image_store")]
    registry_trust: Option<PathBuf>,
    /// Enable the isolated comparison's immutable public image references.
    #[arg(long, requires = "image_store")]
    pinned_public_registry: bool,
    /// Allow the pinned BuildKit worker to retrieve immutable public objects.
    #[arg(long, requires = "pinned_public_registry")]
    pinned_build_registry: bool,
    /// Pinned local Docker client for translating uploaded build contexts.
    #[arg(long, requires_all = ["pinned_build_registry", "build_client_config"])]
    build_client_docker: Option<PathBuf>,
    /// Private Docker configuration holding the pinned Buildx plug-in.
    #[arg(long, requires = "build_client_docker")]
    build_client_config: Option<PathBuf>,
    /// Packaged bridge for the default Docker Buildx driver.
    #[arg(long, requires_all = ["build_client_docker", "build_client_seed"])]
    build_client_companion: Option<PathBuf>,
    /// Verified OCI source for the package's private default BuildKit worker.
    #[arg(long, requires = "build_client_companion")]
    build_client_seed: Option<PathBuf>,
    /// Packaged Swarm controller for this managed profile.
    #[arg(long, requires = "swarm_state")]
    swarm_companion: Option<PathBuf>,
    /// Canonical private directory retaining this Swarm profile's node state.
    #[arg(long, requires = "swarm_companion")]
    swarm_state: Option<PathBuf>,
    /// Retain verified source layers for exporting the base image.
    #[arg(long, requires = "image_store")]
    boot_layout: Option<PathBuf>,
    /// Seed a verified frozen image from a private offline OCI layout.
    #[arg(long, requires = "pinned_public_registry")]
    seed_layout: Vec<PathBuf>,
    /// Existing private ExternalSSD directory authorized for native host binds.
    #[arg(long)]
    bind_root: Option<PathBuf>,
    /// Allow the local Docker client's own project to supply individual binds.
    #[arg(long, requires = "bind_root")]
    project_binds: bool,
    /// Exact user-authorized host directory offered only as a read-only mount.
    #[arg(long, requires = "bind_root")]
    read_only_bind_directory: Option<PathBuf>,
    /// Explicit canonical shared folders, repeatable and enforced per mount.
    #[arg(long, requires = "bind_root")]
    shared_directory_read_only: Vec<PathBuf>,
    #[arg(long, requires = "bind_root")]
    shared_directory_read_write: Vec<PathBuf>,
    #[arg(long, requires = "bind_root")]
    allow_removable_shares: bool,
    /// Allow explicit private IPv4 port bindings under the profile's Docker strict policy.
    #[arg(long)]
    explicit_lan_bindings: bool,
    /// Record methods, paths and parameter names in the isolated diagnostic.
    #[arg(long)]
    trace_requests: bool,
}

extern "C" fn stop_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Release);
}

fn signal_handlers() -> io::Result<()> {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = stop_signal as *const () as usize;
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(super) fn session_root(profile: Option<&Path>) -> anyhow::Result<&Path> {
    let Some(profile) = profile else {
        return Ok(Path::new(COMPARISON_SCRATCH));
    };
    private_directory(profile, profile)?;
    Ok(profile)
}

fn private_directory(directory: &Path, root: &Path) -> anyhow::Result<()> {
    let info = directory.symlink_metadata()?;
    ensure!(
        directory.starts_with(root)
            && directory.canonicalize()? == directory
            && info.is_dir()
            && info.uid() == unsafe { libc::geteuid() }
            && info.mode() & 0o077 == 0,
        "expected a canonical private directory inside the native Docker root"
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn managed_paths_require_the_same_canonical_private_profile_root() {
    use std::os::unix::fs::{symlink, DirBuilderExt};

    let workspace = tempfile::tempdir().unwrap();
    let directory = workspace.path().canonicalize().unwrap();
    let profile = directory.join("profile");
    let session = profile.join("session");
    let other = directory.join("profile-other");
    for directory in [&profile, &session, &other] {
        fs::DirBuilder::new().mode(0o700).create(directory).unwrap();
    }
    assert_eq!(session_root(Some(&profile)).unwrap(), profile);
    private_directory(&session, &profile).unwrap();
    assert!(private_directory(&other, &profile).is_err());

    let alias = profile.join("alias");
    symlink(&session, &alias).unwrap();
    assert!(private_directory(&alias, &profile).is_err());
    fs::set_permissions(&session, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(private_directory(&session, &profile).is_err());
    assert_eq!(session_root(None).unwrap(), Path::new(COMPARISON_SCRATCH));
}

pub(super) fn stop(directory: &Path, root: &Path) -> anyhow::Result<()> {
    private_directory(directory, root)?;
    let (identity, key) = client::load(directory)?;
    let peer = client::Connection::open(directory, &identity, &key)?;
    ensure!(peer.oci, "Docker stop requires an OCI guest");
    client::stop_peer(peer)
}

pub(super) fn boot(
    options: session::Options,
    root: &Path,
    parent: Option<libc::pid_t>,
) -> anyhow::Result<()> {
    ensure!(
        options.oci_package.is_some() && options.scratch.canonicalize()? == root,
        "Docker boot requires an OCI package and the configured native Docker root"
    );
    session::serve(options, Some(root), parent)
}

struct OwnedSocket(PathBuf);

impl Drop for OwnedSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(super) fn serve(
    options: Options,
    root: &Path,
    parent: Option<libc::pid_t>,
) -> anyhow::Result<()> {
    if let Some(registry) = options.registry.filter(|_| parent.is_some()) {
        ensure!(
            root.starts_with(COMPARISON_SCRATCH)
                && registry.ip() == std::net::Ipv4Addr::LOCALHOST
                && registry.port() >= 1024,
            "managed fixture registries require an ExternalSSD qualification profile and a private loopback authority"
        );
    }
    private_directory(&options.native_session, root)?;
    private_directory(
        options
            .socket
            .parent()
            .context("missing Docker socket directory")?,
        root,
    )?;
    ensure_endpoint_available(&options.socket, parent.is_some())?;
    let receipt = options.receipt.canonicalize()?;
    ensure!(
        receipt == options.receipt && receipt.starts_with(root),
        "receipt must reside inside the native Docker root"
    );
    let admitted = fs::File::open(&receipt)?;
    ensure!(
        admitted.metadata()?.is_file() && admitted.metadata()?.len() <= 65536,
        "invalid OCI receipt"
    );
    let mut bytes = Vec::new();
    admitted.take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536, "OCI receipt exceeds its bound");
    let metadata = request::Image::new(options.image, &serde_json::from_slice(&bytes)?)?;

    let _lock = admission_lock(&options.native_session)?;
    let (identity, key) = client::load(&options.native_session)?;
    let mut peer = client::Connection::open(&options.native_session, &identity, &key)?;
    ensure!(peer.oci, "native Docker requires OCI capability");
    let status = peer.inspect()?;
    ensure!(
        status["image_digest"] == identity.image_digest
            && (status["image_digest"] == metadata.config_digest
                || status["installed_images"].as_array().is_some_and(|images| {
                    images
                        .iter()
                        .any(|image| image["config_digest"] == metadata.config_digest)
                }))
            && (status["workload"].is_null() || status["workload"]["cleanup"] == "complete")
            && status["active_workloads"]
                .as_array()
                .map_or(true, Vec::is_empty),
        "native guest must be dedicated, idle and own the requested image"
    );
    let store = options
        .image_store
        .map(|store_root| {
            let mut store = registry::Store::open(
                store_root,
                root,
                options.registry,
                options.pinned_public_registry,
                &status,
            )?;
            if let Some(file) = &options.registry_trust {
                ensure!(
                    parent.is_some(),
                    "registry trust requires a managed native profile"
                );
                store.use_trusted_tls(registry_tls::Trust::load(
                    root.parent().context("missing registry trust profile")?,
                    file,
                )?);
            }
            Ok::<_, anyhow::Error>(store)
        })
        .transpose()?;
    if let Some(layout) = options.boot_layout {
        store
            .as_ref()
            .expect("boot layout requires a store")
            .seed_layout(&layout, &metadata.reference, &metadata.config_digest)?;
    }
    for layout in options.seed_layout {
        store
            .as_ref()
            .context("offline layouts require an image store")?
            .seed_frozen_layout(&layout)?;
    }
    let sequence = status["last_sequence"]
        .as_u64()
        .context("missing sequence")?;
    let native = Native {
        mapped_ids: peer.mapped_ids,
        pool: vec![peer],
        peer_directory: options.native_session,
        identity,
        key,
        boot: status["boot_id"]
            .as_str()
            .context("missing boot ID")?
            .to_owned(),
        sequence,
        pending: BTreeMap::new(),
        broken: false,
        supervisor_pid: parent,
        explicit_lan_bindings: options.explicit_lan_bindings,
    };
    let build_client = options
        .build_client_docker
        .zip(options.build_client_config)
        .map(|(docker, config)| {
            build_api::Client::new(
                docker,
                config,
                &options.socket,
                root,
                options
                    .build_client_companion
                    .zip(options.build_client_seed),
            )
        })
        .transpose()?;
    let swarm = options
        .swarm_companion
        .zip(options.swarm_state)
        .map(|(program, state)| {
            private_directory(&state, root)?;
            ensure!(
                state != root,
                "Swarm state must have a dedicated private directory"
            );
            Ok::<_, anyhow::Error>(swarm::Gateway::new(
                program,
                &options.socket,
                state,
                native.identity.vcpu_count,
            ))
        })
        .transpose()?;
    serve_endpoint(
        options.socket,
        metadata,
        native,
        store,
        options
            .bind_root
            .map(|path| {
                let mut bind = bind::Root::open(path, root)?;
                if options.project_binds {
                    bind.allow_projects(options.allow_removable_shares);
                }
                let read_only = options
                    .shared_directory_read_only
                    .into_iter()
                    .chain(options.read_only_bind_directory);
                for shared in read_only {
                    bind = bind.share(shared, true, options.allow_removable_shares)?;
                }
                for shared in options.shared_directory_read_write {
                    bind = bind.share(shared, false, options.allow_removable_shares)?;
                }
                Ok::<_, anyhow::Error>(bind)
            })
            .transpose()?,
        options.trace_requests,
        options.pinned_build_registry,
        (build_client, swarm),
    )
}

fn ensure_endpoint_available(path: &Path, managed: bool) -> anyhow::Result<()> {
    let existing = match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        metadata => metadata?,
    };
    ensure!(
        managed && existing.file_type().is_socket() && existing.uid() == unsafe { libc::geteuid() },
        "Docker endpoint already exists or is inaccessible"
    );
    ensure!(
        socket_connection_refused(path)?,
        "Docker endpoint still has a listener; stop its engine before starting native Docker"
    );
    let current = path.symlink_metadata()?;
    ensure!(
        current.file_type().is_socket()
            && current.dev() == existing.dev()
            && current.ino() == existing.ino(),
        "Docker endpoint changed during ownership verification"
    );
    fs::remove_file(path).context("could not remove the stopped profile's Docker endpoint")
}

fn socket_connection_refused(path: &Path) -> io::Result<bool> {
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let path = path.as_os_str().as_bytes();
    if path.contains(&0) || path.len() >= address.sun_path.len() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (byte, target) in path.iter().zip(&mut address.sun_path) {
        *target = *byte as libc::c_char;
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1;
    #[cfg(target_os = "macos")]
    {
        address.sun_len = length as u8;
    }
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let result = unsafe {
        libc::connect(
            socket.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            length as libc::socklen_t,
        )
    };
    Ok(result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::ConnectionRefused)
}

#[cfg(test)]
#[test]
fn managed_endpoint_recovers_only_a_stopped_socket() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("docker.sock");
    let listener = UnixListener::bind(&path).unwrap();
    assert!(ensure_endpoint_available(&path, true).is_err());
    assert!(path.exists());
    drop(listener);
    assert!(ensure_endpoint_available(&path, false).is_err());
    ensure_endpoint_available(&path, true).unwrap();
    assert!(!path.exists());

    let file = directory.path().join("keep");
    fs::write(&file, b"retained").unwrap();
    symlink(&file, &path).unwrap();
    assert!(ensure_endpoint_available(&path, true).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"retained");
}

fn admission_lock(directory: &Path) -> anyhow::Result<fs::File> {
    let lock = client::open_private(&directory.join(session::LOCK))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error()).context("native admission already owned");
    }
    Ok(lock)
}

fn serve_endpoint(
    socket: PathBuf,
    metadata: request::Image,
    native: Native,
    store: Option<registry::Store>,
    bind_root: Option<bind::Root>,
    trace_requests: bool,
    pinned_build_registry: bool,
    (build_client, swarm): (Option<build_api::Client>, Option<swarm::Gateway>),
) -> anyhow::Result<()> {
    let boot = &native.boot;
    let supervisor_pid = native.supervisor_pid;
    // The VM and the Docker listener can outlive one another even while
    // their common supervisor is alive. Connection::open verified this PID.
    let vm_pid = native.identity.pid;
    let vm_exit = build_api::ExitWatch::for_pid(vm_pid).ok();
    let mut vm_exited = false;
    let mut check_vm_at = Instant::now();
    signal_handlers()?;
    let listener = UnixListener::bind(&socket)?;
    let _socket = OwnedSocket(socket);
    fs::set_permissions(&_socket.0, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let ready = json!({"socket":_socket.0, "boot_id":boot, "backend":BACKEND});
    let owner = Arc::new(Owner::new(
        metadata,
        native,
        store,
        bind_root,
        pinned_build_registry,
        build_client,
        swarm,
    )?);
    // Managed boot logs retain the pinned registry's source and digest without
    // enabling the standalone diagnostic trace for general Docker requests.
    let _registry = pinned_build_registry
        .then(|| build_registry::Relay::start(&owner, trace_requests || supervisor_pid.is_some()))
        .transpose()?;
    let _host_gateway = host_gateway::Relay::start(&owner)?;
    owner.resume_restart_policies();
    println!("{ready}");
    let memory_cleanup = {
        let owner = owner.clone();
        thread::Builder::new()
            .name("native-memory-events".into())
            .spawn(move || {
                let _pressure = build_pressure::Monitor::start(owner.memory_events.clone());
                while let Some(work) = owner.memory_events.wait() {
                    if work.build {
                        if let Some(gateway) =
                            owner.build_client.as_ref().and_then(|c| c.gateway.as_ref())
                        {
                            if let Err(Rejected(_, error)) = gateway.reclaim(&owner, work.critical)
                            {
                                eprintln!("default BuildKit idle cleanup: {error}");
                            }
                        }
                    }
                    if work.services {
                        owner.reclaim_services(work.pressure);
                    }
                }
            })?
    };
    let mut handlers: Vec<JoinHandle<()>> = Vec::with_capacity(CONNECTIONS);
    let result = loop {
        for i in (0..handlers.len()).rev() {
            if handlers[i].is_finished() {
                let _ = handlers.swap_remove(i).join();
            }
        }
        if STOP.load(Ordering::Acquire)
            || supervisor_pid.is_some_and(|pid| unsafe { libc::getppid() } != pid)
        {
            STOP.store(true, Ordering::Release);
            break Ok(());
        }
        if Instant::now() >= check_vm_at {
            check_vm_at = Instant::now() + Duration::from_millis(100);
            vm_exited = vm_exit
                .as_ref()
                .and_then(|watch| watch.wait(Duration::ZERO).ok())
                .unwrap_or_else(|| {
                    // Signal zero only checks existence. Permission errors
                    // or interruptions do not establish that the VM exited.
                    (unsafe { libc::kill(vm_pid, 0) }) == -1
                        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                });
            if vm_exited {
                break Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "native VM exited",
                ));
            }
        }
        match listener.accept() {
            Ok((stream, _)) if handlers.len() < CONNECTIONS => {
                let owner = owner.clone();
                match thread::Builder::new().spawn(move || {
                    let _ = http::serve(stream, &owner, trace_requests);
                }) {
                    Ok(handler) => handlers.push(handler),
                    Err(error) => break Err(error),
                }
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut poll = libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // The timeout also bounds how long we take to observe shutdown.
                unsafe { libc::poll(&mut poll, 1, 100) };
            }
            Err(error) => break Err(error),
        }
    };
    STOP.store(true, Ordering::Release);
    drop(listener);
    owner.memory_events.stop();
    let _ = memory_cleanup.join();
    let gateway_cleanup = owner
        .build_client
        .as_ref()
        .and_then(|client| client.gateway.as_ref())
        .map(|gateway| gateway.stop((!vm_exited).then_some(owner.as_ref())))
        .transpose();
    if let Some(swarm) = &owner.swarm {
        swarm.stop();
    }
    owner.shutdown(!vm_exited);
    for handler in handlers {
        let _ = handler.join();
    }
    timing::footer();
    gateway_cleanup
        .map_err(|Rejected(_, error)| anyhow::anyhow!("default BuildKit shutdown: {error}"))?;
    result.context("native Docker listener stopped")
}

struct Native {
    mapped_ids: bool,
    pool: Vec<client::Connection>,
    peer_directory: PathBuf,
    identity: session::Identity,
    key: Key,
    boot: String,
    sequence: u64,
    pending: BTreeMap<u64, Value>,
    broken: bool,
    supervisor_pid: Option<libc::pid_t>,
    explicit_lan_bindings: bool,
}

struct Admission {
    peer: client::Connection,
    state: Value,
    sequence: u64,
    began: Instant,
    admitted: Instant,
}

struct Terminal {
    code: i64,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    witness: Value,
    delivery_error: Option<String>,
}

fn read_stream(
    peer: &mut client::Connection,
    handle: &Value,
    name: &str,
    inline: Option<Value>,
    mut data: Vec<u8>,
    calls: &mut u32,
    capacity: usize,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let mut initial = inline;
    let mut truncated = false;
    loop {
        let from_bundle = initial.is_some();
        let chunk = match initial.take() {
            Some(chunk) => chunk,
            None => {
                *calls += 1;
                peer.exchange(
                    Kind::Output,
                    Kind::OutputChunk,
                    &json!({"handle":handle, "budget_ms":1000, "stream":name,
                            "offset":data.len(), "max_bytes":CHUNK}),
                    Duration::from_secs(2),
                )?
            }
        };
        let piece = base64::engine::general_purpose::STANDARD
            .decode(chunk["data"].as_str().context("missing native output")?)?;
        let next = data.len() + piece.len();
        ensure!(
            chunk["offset"].as_u64() == Some(data.len() as u64)
                && chunk["next_offset"].as_u64() == Some(next as u64)
                && piece.len() <= CHUNK
                && next <= capacity,
            "invalid native output cursor or chunk bound"
        );
        truncated |= chunk["dropped_bytes"]
            .as_u64()
            .context("missing dropped-byte count")?
            > 0;
        data.extend_from_slice(&piece);
        if chunk["eof"].as_bool().context("missing native EOF flag")? {
            return Ok((data, truncated));
        }
        ensure!(
            from_bundle || !piece.is_empty(),
            "native output did not advance"
        );
    }
}

fn namespace_rejection(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<WireError>(), Some(WireError::PeerError(code)) if code == "namespace_unavailable")
}

impl Native {
    fn begin(
        &mut self,
        spec: &Value,
        initial_files: &[conjet_launch_service::initial_files::InitialFile],
    ) -> anyhow::Result<Admission> {
        ensure!(
            !self.broken && self.pending.len() < CONTAINERS,
            "native admission is exhausted or unresolved"
        );
        let began = Instant::now();
        let mut peer = match self.pool.pop() {
            Some(peer) => peer,
            None => client::Connection::open(&self.peer_directory, &self.identity, &self.key)?,
        };
        ensure!(
            peer.boot == self.boot && peer.oci,
            "native guest generation changed"
        );
        let operation = hex(&random::<16>()?);
        self.sequence = self
            .sequence
            .checked_add(1)
            .context("native sequence exhausted")?;
        let sequence = self.sequence;
        let identity = json!({"boot_id":peer.boot,"sequence":sequence,"operation_id":operation});
        self.pending.insert(sequence, identity);
        // This is an upper bound, not a delay. A cold Core restore can exceed
        // the old fixture's one-second grant budget at larger memory ceilings.
        let mut request = json!({"boot_id":peer.boot,"sequence":sequence,
                                 "operation_id":operation,"budget_ms":30_000,"spec":spec});
        if !initial_files.is_empty() {
            request["initial_files"] = json!(initial_files);
        }
        let result = peer
            .exchange(Kind::Launch, Kind::State, &request, Duration::from_secs(2))
            .context("native launch outcome is unresolved");
        if result.as_ref().is_err_and(namespace_rejection) {
            self.pending.remove(&sequence);
            return Err(result.expect_err("known namespace rejection"));
        }
        let state = match result {
            Ok(state)
                if state["handle"]["boot_id"] == peer.boot
                    && state["handle"]["workload_id"].is_string() =>
            {
                state
            }
            other => {
                self.broken = true;
                return other.and_then(|_| anyhow::bail!("unexpected native launch identity"));
            }
        };
        self.pending.get_mut(&sequence).expect("pending launch")["handle"] =
            state["handle"].clone();
        Ok(Admission {
            peer,
            state,
            sequence,
            began,
            admitted: Instant::now(),
        })
    }

    fn finish(&mut self, admission: Admission, verified: bool) {
        if verified {
            self.pending.remove(&admission.sequence);
            self.pool.push(admission.peer);
        } else {
            self.broken = true;
        }
    }
}

fn wait_for_native(
    owner: &Owner,
    admission: &mut Admission,
    item: &Item,
    generation: u64,
    mut initial_files_pending: bool,
) -> anyhow::Result<Terminal> {
    const TRANSITION_TIMEOUT: Duration = Duration::from_secs(32);
    const OBSERVE_INTERVAL: Duration = Duration::from_secs(2);
    let mut execution = Some(timing::Span::new(
        &item.container.id,
        generation,
        "execution_confirmation_wait",
    ));
    let mut state = std::mem::take(&mut admission.state);
    let peer = &mut admission.peer;
    let began = admission.began;
    let admitted = admission.admitted;
    let handle = state["handle"].clone();
    let mut sent_signal = 0;
    let mut waits = 0;
    let mut awaiting_address = !item.state().networks.is_empty();
    let mut awaiting_health = item.container.healthcheck.is_some();
    let mut observed_running = false;
    let mut next_observation = admitted + OBSERVE_INTERVAL;
    let mut teardown_deadline = None;
    let mut reconnected = false;
    while state["cleanup"] != "complete" {
        let now = Instant::now();
        let requested = item.container.cancel.load(Ordering::Acquire);
        if requested != 0 || matches!(state["phase"].as_str(), Some("exiting" | "cleaning")) {
            teardown_deadline.get_or_insert(now + TRANSITION_TIMEOUT);
        }
        ensure!(
            state["cleanup"] != "failed" && teardown_deadline.is_none_or(|deadline| now < deadline),
            "native guest cleanup remains unresolved"
        );
        ensure!(
            teardown_deadline.is_some()
                || state["exec"] == "confirmed"
                || now < admitted + TRANSITION_TIMEOUT,
            "native guest startup remained unresolved"
        );
        if state["exec"] == "confirmed" {
            if execution.is_some() {
                timing::guest(&item.container.id, &state);
            }
            drop(execution.take());
        }
        if requested == 0 && item.container.healthcheck.is_some() && state["phase"] == "running" {
            awaiting_health = false;
            health::probe(owner, item, generation, &handle);
        }
        let cancelling = requested != 0 && requested != sent_signal;
        let result = if cancelling {
            sent_signal = requested;
            peer.exchange(
                Kind::Cancel,
                Kind::State,
                &json!({"handle":handle,"budget_ms":1000,"signal":requested}),
                Duration::from_secs(2),
            )
        } else {
            waits += 1;
            let (stdout, stderr, awaiting_exec, wait_ms) = {
                let status = item.state();
                let wait_ms = status
                    .health
                    .as_ref()
                    .filter(|_| requested == 0 && !status.paused && state["phase"] == "running")
                    .and_then(health::State::next_probe)
                    .map_or(100, |next| {
                        next.saturating_duration_since(Instant::now())
                            .as_millis()
                            .clamp(1, 100) as u64
                    });
                (
                    status.live[0].len(),
                    status.live[1].len(),
                    status.exec_startup == ExecStartup::Awaiting,
                    wait_ms,
                )
            };
            // Probe intermediary states only for longer-running workloads so
            // short operations can keep using the terminal-output fast path
            // until a network, health check or exec needs the running state.
            let after_revision = if now >= next_observation {
                next_observation = now + OBSERVE_INTERVAL;
                0
            } else if awaiting_address || awaiting_health || awaiting_exec {
                state["revision"]
                    .as_u64()
                    .context("invalid workload revision")?
            } else {
                u64::MAX
            };
            peer.exchange(
                Kind::Wait, Kind::State,
                &json!({"handle":handle,"after_revision":after_revision,"budget_ms":wait_ms,"terminal_output":true,
                        "live_output":{"stdout":stdout,"stderr":stderr}}),
                Duration::from_secs(2),
            )
        };
        match result {
            Err(WireError::PeerError(code)) if code == "deadline_exceeded" => {
                reconnected = false;
                continue;
            }
            Err(error)
                if item.container.buildkit_worker
                    && !cancelling
                    && !reconnected
                    && interrupted_worker_observation(&error) =>
            {
                // Wait reads the admitted generation. Reopen a fresh
                // authenticated channel before reading it again, since the
                // old socket may still contain a partial or late reply.
                peer.disconnect();
                *peer = owner
                    .scoped_peer()
                    .map_err(|error| anyhow::anyhow!(error.1))
                    .context("reconnect native BuildKit worker observation")?;
                ensure!(
                    handle["boot_id"] == peer.boot,
                    "native worker observation generation changed"
                );
                reconnected = true;
                continue;
            }
            other => {
                state = other.context("observe native workload generation")?;
                reconnected = false;
            }
        }
        ensure!(
            state["handle"] == handle,
            "native workload identity changed"
        );
        if initial_files_pending && state["exec"] == "confirmed" {
            owner
                .initial_files_installed(item, generation)
                .map_err(|error| anyhow::anyhow!(error.1))?;
            initial_files_pending = false;
        }
        if !observed_running && state["phase"] == "running" && state["exec"] == "confirmed" {
            let mut lifecycle = item.state();
            if awaiting_address {
                lifecycle.network_addresses = registered_network_addresses(
                    &lifecycle.networks,
                    state["network_addresses"].clone(),
                )?;
                if let Some(port) = item.published.lock().unwrap().as_ref() {
                    port.set_target(Some(handle.clone()));
                }
                awaiting_address = false;
            }
            lifecycle.pid = state["pid"]
                .as_i64()
                .and_then(|pid| i32::try_from(pid).ok())
                .filter(|pid| *pid > 1)
                .unwrap_or_default();
            lifecycle.exec_startup = ExecStartup::Ready;
            if let (Some(health), Some(config)) =
                (&mut lifecycle.health, &item.container.healthcheck)
            {
                health.activate(Instant::now(), config);
            }
            item.changed.notify_all();
            observed_running = true;
        }
        if state["idle_service_cache"] == true && state["phase"] == "running" {
            let mut lifecycle = item.state();
            if lifecycle.generation == generation && !lifecycle.paused && lifecycle.is_live() {
                owner.service_idle(item, &mut lifecycle);
            }
        }
        if let Some(live) = state.get("live_output") {
            item.publish_output(generation, live)?;
        }
    }
    let terminal = Instant::now();
    if let Some(stamp) = state
        .get("trace_sequence")
        .and_then(|_| super::session::host_monotonic_ns())
    {
        state["host_terminal_ns"] = json!(stamp);
    }
    let (code, failed_exec) = terminal_code(&state, sent_signal)?;
    let bundle = state
        .as_object_mut()
        .and_then(|map| map.remove("terminal_output"));
    let mut calls = 0;
    let mut streams = bundle
        .map(|value| -> anyhow::Result<_> {
            let map = value
                .as_object()
                .context("invalid terminal stream bundle")?;
            ensure!(
                map.len() == 2 && map.contains_key("stdout") && map.contains_key("stderr"),
                "terminal output lacks a stream"
            );
            Ok(map.clone())
        })
        .transpose()?
        .unwrap_or_default();
    let [live_stdout, live_stderr] = item.state().live.clone();
    let capacity = item.container.output_capacity();
    let (stdout, stdout_dropped) = read_stream(
        peer,
        &handle,
        "stdout",
        streams.remove("stdout"),
        live_stdout,
        &mut calls,
        capacity,
    )
    .context("drain native workload stdout")?;
    let (stderr, stderr_dropped) = read_stream(
        peer,
        &handle,
        "stderr",
        streams.remove("stderr"),
        live_stderr,
        &mut calls,
        capacity,
    )
    .context("drain native workload stderr")?;
    let delivery_error = if failed_exec {
        Some(format!(
            "native guest could not execute the OCI command (exit {code})"
        ))
    } else {
        (stdout_dropped || stderr_dropped)
            .then(|| "OCI output exceeds the Docker adapter limit".into())
    };
    state["adapter_timings_ns"] = json!({
        "authenticate":0, "admit":(admitted-began).as_nanos(),
        "terminal":(terminal-admitted).as_nanos(), "output":terminal.elapsed().as_nanos(),
    });
    state["adapter_wait_calls"] = json!(waits);
    state["adapter_output_calls"] = json!(calls);
    Ok(Terminal {
        code,
        stdout,
        stderr,
        witness: state,
        delivery_error,
    })
}

fn terminal_code(state: &Value, sent_signal: u8) -> anyhow::Result<(i64, bool)> {
    ensure!(
        state["cleanup"] == "complete" && state["helper_failed"] == false,
        "native guest did not verify OCI teardown (helper_failed={}, cleanup={})",
        state["helper_failed"],
        state["cleanup"]
    );
    if sent_signal != 0 && state["exit"].is_null() {
        return Ok((128 + i64::from(sent_signal), false));
    }
    let code = state["exit"]["code"].as_i64();
    // The helper reported an execution failure and the guest proved teardown.
    // Release this admission without treating the rest of the engine as lost.
    if let (Some("failed"), Some(code @ (126 | 127))) = (state["exec"].as_str(), code) {
        return Ok((code, true));
    }
    ensure!(
        state["exec"] == "confirmed",
        "native guest did not confirm OCI exec (exec={}, exit={})",
        state["exec"],
        state["exit"]
    );
    let code = match code {
        Some(code) => code,
        None => {
            128 + state["exit"]["signal"]
                .as_i64()
                .context("missing guest exit status")?
        }
    };
    Ok((code, false))
}

#[cfg(test)]
#[test]
fn only_verified_command_failures_are_releasable_terminal_results() {
    let state = json!({"exec": "failed", "exit": {"code": 127},
                       "cleanup": "complete", "helper_failed": false});
    assert_eq!(terminal_code(&state, 0).unwrap(), (127, true));
    for (field, value) in [
        ("exec", json!("indeterminate")),
        ("cleanup", json!("failed")),
        ("helper_failed", json!(true)),
        ("exit", json!({"code": 0})),
        ("exit", Value::Null),
    ] {
        let mut invalid = state.clone();
        invalid[field] = value;
        assert!(terminal_code(&invalid, 0).is_err(), "{invalid}");
    }
}

fn interrupted_worker_observation(error: &WireError) -> bool {
    matches!(error, WireError::Io(error) if matches!(
        error.kind(),
        io::ErrorKind::TimedOut
            | io::ErrorKind::UnexpectedEof
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionReset
    ))
}

#[cfg(test)]
#[test]
fn worker_observation_recovers_transport_loss_without_accepting_invalid_replies() {
    assert!(interrupted_worker_observation(
        &io::Error::from(io::ErrorKind::TimedOut).into()
    ));
    assert!(interrupted_worker_observation(
        &io::Error::from(io::ErrorKind::UnexpectedEof).into()
    ));
    assert!(!interrupted_worker_observation(&WireError::Unauthorized));
    assert!(!interrupted_worker_observation(
        &WireError::UnexpectedMessage
    ));
    assert!(!interrupted_worker_observation(&WireError::PeerError(
        "stale_generation".into()
    )));
}

const INSUFFICIENT_STORAGE: u16 = 507;

fn image_capacity(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref::<WireError>(), Some(WireError::PeerError(code))
        if matches!(code.as_str(), "capacity" | LAYER_STORE_FULL))
}

#[derive(Debug)]
struct Rejected(u16, String);

impl Rejected {
    fn bad(message: impl Into<String>) -> Self {
        Self(400, message.into())
    }
    fn internal(message: impl Into<String>) -> Self {
        Self(500, message.into())
    }

    fn guest(error: anyhow::Error) -> Self {
        match error.downcast_ref::<WireError>() {
            Some(WireError::PeerError(code)) if code == IMAGE_STORAGE_FULL => {
                Self(INSUFFICIENT_STORAGE, "no space left on device".into())
            }
            Some(WireError::PeerError(code)) if code == LAYER_STORE_FULL => Self(
                INSUFFICIENT_STORAGE,
                "Conjet image layer store quota exceeded. Remove unused images to free space."
                    .into(),
            ),
            _ => Self::internal(format!("{error:#}")),
        }
    }
}

struct ContainerImage {
    reference: String,
    manifest: String,
    id: String,
    node_entrypoint: bool,
}

impl ContainerImage {
    fn new(image: &request::Image, manifest: Option<&str>) -> Self {
        let target = image
            .reference
            .rsplit_once('@')
            .expect("immutable container image")
            .1;
        let manifest = manifest.unwrap_or(target);
        let id = if target == manifest {
            &image.config_digest
        } else {
            target
        };
        Self {
            reference: image.reference.clone(),
            manifest: manifest.to_owned(),
            id: id.to_owned(),
            node_entrypoint: node_pid1::standard_image(&image.defaults),
        }
    }

    fn target(&self) -> &str {
        self.reference
            .rsplit_once('@')
            .expect("immutable container image")
            .1
    }
}

struct Container {
    id: String,
    name: Mutex<String>,
    config: Value,
    spec: Value,
    image: ContainerImage,
    volumes: Vec<volume::Mounted>,
    bind: Option<bind::Binding>,
    created: Duration,
    healthcheck: Option<health::Config>,
    auto_remove: bool,
    buildkit_worker: bool,
    restart_policy: restart_policy::Policy,
    cancel: AtomicU8,
}

impl Container {
    fn name(&self) -> MutexGuard<'_, String> {
        self.name.lock().unwrap()
    }

    fn output_capacity(&self) -> usize {
        workload_output_limit(self.spec["image_digest"].as_str().unwrap_or_default())
    }

    fn mounts(&self) -> Vec<Value> {
        self.volumes
            .iter()
            .map(|v| volume::mount_metadata(&v.mount))
            .chain(self.bind.iter().flat_map(bind::Binding::metadata))
            .collect()
    }

    fn owns_registry(&self) -> bool {
        self.spec["image_digest"] == REGISTRY_CONFIG
            && self.spec["argv"] == json!(["/entrypoint.sh", "/etc/docker/registry/config.yml"])
            && self.spec["env"]
                == json!(["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"])
            && matches!(self.volumes.as_slice(), [v] if !v.mount.read_only
                && v.mount.target == "/var/lib/registry")
    }
}

#[derive(Default, PartialEq)]
enum ExecStartup {
    #[default]
    Unobserved,
    Awaiting,
    Ready,
}

#[derive(Default)]
struct Lifecycle {
    started: bool,
    started_at: Option<String>,
    finished_at: Option<String>,
    terminal: Option<Arc<Terminal>>,
    error: Option<String>,
    removed: bool,
    generation: u64,
    restart_count: u64,
    manually_stopped: bool,
    restarting: bool,
    paused: bool,
    resource_override: Option<(Value, conjet_launch_service::spec::ResourceLimits)>,
    previous: VecDeque<(u64, Arc<Terminal>)>,
    live: [Vec<u8>; 2],
    native_handle: Option<Value>,
    pid: i32,
    exec_startup: ExecStartup,
    networks: Vec<network::Attachment>,
    network_addresses: BTreeMap<String, conjet_launch_service::bridge_ipam::AssignedAddresses>,
    health: Option<health::State>,
    replacement_name: Option<String>,
    initial_files: Vec<conjet_launch_service::initial_files::InitialFile>,
    retain_swarm_result: bool,
    reclaim_pending: bool,
}

impl Lifecycle {
    fn is_live(&self) -> bool {
        self.started && self.terminal.is_none() && self.error.is_none() && !self.removed
    }

    fn network_settings(&self) -> Value {
        Value::Object(
            self.networks
                .iter()
                .map(|entry| {
                    let address = self.network_addresses.get(&entry.network.id);
                    (entry.network.name.clone(), entry.inspect(address))
                })
                .collect(),
        )
    }

    fn status(&self) -> &'static str {
        if self.paused {
            "paused"
        } else if self.restarting {
            "restarting"
        } else if self.terminal.is_some() || self.error.is_some() {
            "exited"
        } else if self.started {
            "running"
        } else {
            "created"
        }
    }

    fn terminal_for(&self, generation: u64) -> Option<&Arc<Terminal>> {
        if self.generation == generation {
            self.terminal.as_ref()
        } else {
            self.previous
                .iter()
                .find(|(id, _)| *id == generation)
                .map(|(_, terminal)| terminal)
        }
    }
}

struct Item {
    container: Container,
    state: Mutex<Lifecycle>,
    control: Mutex<()>,
    input_attachment: Mutex<()>,
    changed: Condvar,
    published: Mutex<Option<port::PublishedPort>>,
}

impl Item {
    fn state(&self) -> MutexGuard<'_, Lifecycle> {
        self.state.lock().unwrap()
    }

    // Docker wait, attach and follow subscriptions live for the selected
    // execution. Wake on output or exit, and free the handler slot even
    // when the client disconnects or shutdown starts during a quiet period.
    fn next_update<'a>(
        &'a self,
        state: MutexGuard<'a, Lifecycle>,
        disconnected: impl FnOnce() -> bool,
    ) -> Option<MutexGuard<'a, Lifecycle>> {
        if STOP.load(Ordering::Acquire) || disconnected() {
            return None;
        }
        let (updated, _) = self
            .changed
            .wait_timeout(state, Duration::from_millis(200))
            .unwrap();
        Some(updated)
    }

    fn request_stop(&self, signal: u8, grace: u64) -> Option<Duration> {
        if signal == KILL || grace == 0 {
            self.container.cancel.store(KILL, Ordering::Release);
            return None;
        }
        // An explicit stop or kill already in flight takes priority.
        let requested =
            self.container
                .cancel
                .compare_exchange(0, signal, Ordering::AcqRel, Ordering::Acquire);
        (requested != Err(KILL)).then(|| Duration::from_secs(grace))
    }

    fn begin_shutdown(&self, guest_available: bool) -> Option<Duration> {
        let mut state = self.state();
        state.restarting = false;
        // Wake subscribers even for unstarted admissions, which have no
        // guest resources. A VM stop must not mark a service manually stopped.
        if !state.started {
            state.error = Some("native Docker owner is shutting down".into());
        }
        self.changed.notify_all();
        if !state.is_live() {
            return None;
        }
        if !guest_available || state.paused {
            return self.request_stop(KILL, 0);
        }
        let config = &self.container.config;
        let signal = request::stop_signal(config["StopSignal"].as_str()).unwrap_or(TERM);
        let grace = request::stop_grace(config, None).unwrap_or(SHUTDOWN_GRACE_SECS);
        self.request_stop(signal, grace.min(SHUTDOWN_GRACE_SECS))
    }

    fn port_metadata(&self, active: bool) -> Value {
        self.published
            .lock()
            .unwrap()
            .as_ref()
            .map_or_else(|| json!({}), |published| published.inspect(active))
    }

    fn publish_output(&self, generation: u64, bundle: &Value) -> anyhow::Result<()> {
        let mut state = self.state();
        ensure!(
            state.generation == generation,
            "live output generation changed"
        );
        let mut total = 0;
        for (index, name) in ["stdout", "stderr"].iter().enumerate() {
            let chunk = &bundle[*name];
            let stream = &mut state.live[index];
            let data = base64::engine::general_purpose::STANDARD
                .decode(chunk["data"].as_str().context("missing live output data")?)?;
            let next = stream.len() + data.len();
            total += data.len();
            ensure!(
                chunk["offset"].as_u64() == Some(stream.len() as u64)
                    && chunk["next_offset"].as_u64() == Some(next as u64)
                    && chunk["eof"] == false
                    && next <= self.container.output_capacity()
                    && total <= CHUNK,
                "invalid live output cursor or bounds"
            );
            stream.extend(data);
        }
        ensure!(total != 0, "native live output did not advance");
        self.changed.notify_all();
        Ok(())
    }

    fn wait_for(
        &self,
        until: impl Fn(&Lifecycle) -> bool,
        seconds: u64,
    ) -> Result<MutexGuard<'_, Lifecycle>, Rejected> {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.state(), Duration::from_secs(seconds), |state| {
                !until(state)
            })
            .unwrap();
        if until(&state) {
            Ok(state)
        } else {
            Err(Rejected::internal("wait deadline elapsed"))
        }
    }
}

#[derive(Default)]
struct Ledger {
    active: Vec<Arc<Item>>,
    tags: image::Tags,
    saved_containers: container_store::Records,
    transient_build_archives: BTreeSet<String>,
    registry_images: BTreeMap<String, String>,
    history: VecDeque<Arc<Item>>,
    events: VecDeque<Value>,
    discarded_events: usize,
    workers: Vec<JoinHandle<()>>,
    execs: VecDeque<Arc<exec::Entry>>,
    poisoned: bool,
    closing: bool,
    networks: Vec<network::Network>,
}

impl Ledger {
    fn has_build_registry_worker(&self) -> bool {
        !self.closing
            && self
                .active
                .iter()
                .any(|item| item.container.buildkit_worker && item.state().is_live())
    }

    fn references_volume(&self, name: &str) -> bool {
        self.active.iter().any(|item| {
            item.container
                .volumes
                .iter()
                .any(|volume| volume.mount.name == name)
        })
    }
}

fn checked_network_address(
    assigned: conjet_launch_service::bridge_ipam::AssignedAddresses,
    endpoint: &network::Attachment,
) -> anyhow::Result<conjet_launch_service::bridge_ipam::AssignedAddresses> {
    let valid = endpoint.ipam.map_or_else(
        || {
            assigned.ipv6.is_none()
                && matches!(assigned.address.octets(),
            [198, 18, subnet, 2..=9] if subnet == endpoint.network.scope.subnet())
        },
        |ipam| ipam.accepts_report(assigned),
    );
    ensure!(valid, "invalid private bridge address");
    Ok(assigned)
}

fn registered_network_addresses(
    attachments: &[network::Attachment],
    value: Value,
) -> anyhow::Result<BTreeMap<String, conjet_launch_service::bridge_ipam::AssignedAddresses>> {
    use conjet_launch_service::bridge_ipam::AssignedAddresses;

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Address {
        scope: BridgeScope,
        address: std::net::Ipv4Addr,
        #[serde(default)]
        ipv6: Option<std::net::Ipv6Addr>,
    }
    let addresses: Vec<Address> = serde_json::from_value(value)?;
    ensure!(
        addresses.len() == attachments.len(),
        "incomplete private bridge report"
    );
    let mut registered = BTreeMap::new();
    for address in addresses {
        let attachment = attachments
            .iter()
            .find(|entry| entry.network.scope == address.scope)
            .context("guest returned an unowned private bridge")?;
        let ip = checked_network_address(
            AssignedAddresses {
                address: address.address,
                ipv6: address.ipv6,
            },
            attachment,
        )?;
        ensure!(
            registered
                .insert(attachment.network.id.clone(), ip)
                .is_none(),
            "guest returned a duplicate private bridge"
        );
    }
    Ok(registered)
}

struct ImagePreparation<'a>(&'a Owner);
impl Drop for ImagePreparation<'_> {
    fn drop(&mut self) {
        self.0.image_preparations.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Removal {
    Explicit { force: bool },
    Prune,
}

struct Owner {
    vcpu_count: u8,
    memory_bytes: u64,
    image: request::Image,
    boot_image_recorded: archive::ImageTimestamp,
    mapped_ids: bool,
    native: Mutex<Native>,
    ledger: Mutex<Ledger>,
    volume_prune: Mutex<()>,
    image_preparations: AtomicUsize,
    layer_store: bool,
    store: Option<Mutex<registry::Store>>,
    archive_root: Option<PathBuf>,
    retain_containers: bool,
    bind_root: Option<bind::Root>,
    pinned_build_registry: bool,
    qemu_x86_64: bool,
    build_client: Option<build_api::Client>,
    swarm: Option<swarm::Gateway>,
    explicit_lan_bindings: bool,
    built_in_bridge: network::Network,
    exec_peer: Mutex<Option<client::Connection>>,
    event_changed: Condvar,
    memory_events: Arc<build_pressure::Events>,
}

impl Owner {
    fn new(
        image: request::Image,
        native: Native,
        store: Option<registry::Store>,
        bind_root: Option<bind::Root>,
        pinned_build_registry: bool,
        build_client: Option<build_api::Client>,
        swarm: Option<swarm::Gateway>,
    ) -> anyhow::Result<Self> {
        let tags = store
            .as_ref()
            .map(|store| image::Tags::load(store.root()))
            .transpose()?
            .unwrap_or_default();
        let retain_containers = native.supervisor_pid.is_some() && store.is_some();
        let state_root = store
            .as_ref()
            .filter(|_| retain_containers)
            .map(registry::Store::root);
        let saved_containers = state_root
            .map(container_store::load)
            .transpose()?
            .unwrap_or_default();
        let networks = state_root
            .map(network::load)
            .transpose()?
            .unwrap_or_default();
        let owner = Self {
            vcpu_count: native.identity.vcpu_count,
            memory_bytes: native.identity.memory_mib * 1024 * 1024,
            image,
            boot_image_recorded: image_time::from_system_time(SystemTime::now()),
            mapped_ids: native.mapped_ids,
            layer_store: native.pool.first().is_some_and(|peer| peer.layer_store),
            image_preparations: AtomicUsize::new(0),
            archive_root: store.as_ref().map(|store| store.root().to_owned()),
            retain_containers,
            bind_root,
            pinned_build_registry,
            qemu_x86_64: store.as_ref().is_some_and(|store| store.qemu_x86_64),
            memory_events: build_client
                .as_ref()
                .and_then(|client| client.gateway.as_ref())
                .map(|gateway| gateway.events.clone())
                .unwrap_or_default(),
            build_client,
            swarm,
            built_in_bridge: network::Network::built_in(&native.boot),
            explicit_lan_bindings: native.explicit_lan_bindings,
            native: Mutex::new(native),
            ledger: Mutex::new(Ledger {
                tags,
                saved_containers: saved_containers.clone(),
                networks,
                ..Ledger::default()
            }),
            store: store.map(Mutex::new),
            volume_prune: Mutex::new(()),
            exec_peer: Mutex::new(None),
            event_changed: Condvar::new(),
        };
        // Pending Compose replacements can reuse the still-owned endpoint
        // of an existing container. Restore the original names first.
        let mut restore_order: Vec<_> = saved_containers.iter().collect();
        restore_order.sort_by_key(|(_, record)| record.replacement_name.is_some());
        for (id, record) in restore_order {
            let result = if record.removing {
                let mut ledger = owner.ledger.lock().unwrap();
                owner
                    .remove_saved_container(&mut ledger, id, false)
                    .map(|_| ())
            } else {
                owner
                    .create_item(
                        Some(&record.name),
                        record.config.clone(),
                        Some((id, record)),
                    )
                    .map(|_| ())
            };
            result.map_err(|error| {
                anyhow::anyhow!("cannot restore native container {id}: {}", error.1)
            })?;
        }
        {
            let mut ledger = owner.ledger.lock().unwrap();
            let targets: Vec<_> = ledger
                .tags
                .retired_targets()
                .map(|(target, _)| target.to_owned())
                .collect();
            for target in targets {
                owner.collect_retired_image(&mut ledger, &target);
            }
            let removed: Vec<_> = ledger.tags.removed_platforms().map(str::to_owned).collect();
            for manifest in removed {
                owner.collect_removed_platform(&mut ledger, &manifest);
            }
        }
        Ok(owner)
    }

    fn publish_containers(
        &self,
        ledger: &mut Ledger,
        records: container_store::Records,
    ) -> Result<container_store::Records, Rejected> {
        let root = self
            .archive_root
            .as_ref()
            .ok_or_else(|| Rejected::internal("container record store is unavailable"))?;
        container_store::save(root, &records).map_err(|error| {
            Rejected::internal(format!("cannot save native container records: {error:#}"))
        })?;
        // The previous snapshot remains available for rollback without a second deep copy.
        Ok(std::mem::replace(&mut ledger.saved_containers, records))
    }

    fn remove_saved_container(
        &self,
        ledger: &mut Ledger,
        id: &str,
        measure: bool,
    ) -> Result<u64, Rejected> {
        let mut records = ledger.saved_containers.clone();
        let Some(record) = records.get_mut(id) else {
            return Ok(0);
        };
        if !record.removing {
            record.removing = true;
            records = self.publish_containers(ledger, records)?;
        }
        let bytes = volume::remove_layer(self, id, measure)?;
        records.remove(id);
        self.publish_containers(ledger, records)?;
        Ok(bytes)
    }

    fn publish_tags(&self, ledger: &mut Ledger, mut tags: image::Tags) -> Result<(), Rejected> {
        if let Some(root) = &self.archive_root {
            tags.retain_stored_manifests(root);
            tags.save(root).map_err(|error| {
                Rejected::internal(format!("cannot persist image tags: {error:#}"))
            })?;
        }
        ledger.tags = tags;
        Ok(())
    }

    fn boot_reference(&self, reference: &str) -> bool {
        reference == self.image.reference || reference == self.image.config_digest
    }

    fn owned_registry(ledger: &Ledger) -> Option<std::net::SocketAddr> {
        let mut addresses = ledger.active.iter().filter_map(|item| {
            if !item.container.owns_registry() {
                return None;
            }
            item.published.lock().unwrap().as_ref()?.live_address(5000)
        });
        let address = addresses.next()?;
        addresses.next().is_none().then_some(address)
    }

    fn has_host_gateway_workload(&self) -> bool {
        let ledger = self.ledger.lock().unwrap();
        !ledger.closing
            && ledger.active.iter().any(|item| {
                let state = item.state();
                state.started
                    && !state.removed
                    && state.terminal.is_none()
                    && state
                        .network_addresses
                        .contains_key(&self.built_in_bridge.id)
            })
    }

    fn has_build_registry_worker(&self) -> bool {
        self.ledger.lock().unwrap().has_build_registry_worker()
    }

    fn image_store(&self, ledger: &Ledger) -> Result<MutexGuard<'_, registry::Store>, Rejected> {
        let mut store = self
            .store
            .as_ref()
            .map(|store| store.lock().unwrap())
            .ok_or_else(|| Rejected(501, "native registry store is not configured".into()))?;
        store.use_owned_registry(Self::owned_registry(ledger));
        Ok(store)
    }

    fn with_guest<T>(
        &self,
        call: impl FnOnce(&mut client::Connection) -> anyhow::Result<T>,
    ) -> Result<T, Rejected> {
        let mut native = self.native.lock().unwrap();
        if native.broken {
            return Err(Rejected::internal(
                "authenticated native channel is unresolved",
            ));
        }
        let Some(peer) = native.pool.last_mut() else {
            // A live container can retain the last pooled connection. Use a
            // separately authenticated channel, never retry a sent operation.
            drop(native);
            return call(&mut self.scoped_peer()?).map_err(Rejected::guest);
        };
        let result = call(peer);
        if let Err(error) = &result {
            if error
                .downcast_ref::<WireError>()
                .is_some_and(|err| !matches!(err, WireError::PeerError(_)))
            {
                native.broken = true;
                native.pool.clear();
            }
        }
        result.map_err(Rejected::guest)
    }

    fn scoped_peer(&self) -> Result<client::Connection, Rejected> {
        let native = self.native.lock().unwrap();
        if native.broken {
            return Err(Rejected::internal(
                "authenticated native channel is unresolved",
            ));
        }
        let peer = client::Connection::open(&native.peer_directory, &native.identity, &native.key)
            .map_err(|error| Rejected::internal(error.to_string()))?;
        if !peer.oci || peer.boot != native.boot {
            return Err(Rejected::internal("native control boot generation changed"));
        }
        Ok(peer)
    }

    fn resolve_create_image(
        store: &registry::Store,
        ledger: &Ledger,
        requested_name: &str,
        restoring: bool,
        platform: Option<LinuxPlatform>,
    ) -> Result<Option<registry::Image>, Rejected> {
        let reference = ledger.tags.resolve(requested_name);
        let image = if let Some(prefix) = image::id_prefix(reference) {
            Self::image_by_id(store, ledger, prefix)
        } else if let Some(manifest) = reference
            .rsplit_once('@')
            .filter(|_| restoring)
            .and_then(|(_, target)| ledger.tags.retired(target))
        {
            // Only a saved container may reopen its withdrawn image reference.
            store
                .get_manifest(reference, manifest)
                .map_err(|error| Rejected::internal(format!("restore retained image: {error:#}")))
        } else if !reference.contains('@') && store.tagged(reference).is_ok() {
            // Tags present in the ledger were resolved to digests by the caller.
            // An unknown valid tag must produce a 404 so Docker can pull it.
            Ok(None)
        } else {
            Self::staged_image(store, ledger, reference)
                .map_err(|error| Rejected::bad(error.to_string()))
        }?;
        if let (Some(requested), Some(current)) = (platform, &image) {
            if !current.matches(requested) {
                let child = store
                    .platform_child(current, ledger.tags.source_index(requested_name), requested)
                    .map_err(|error| Rejected::internal(error.to_string()))?;
                if let Some(child) = child {
                    if let Some(selected) = Self::staged_image(store, ledger, &child)
                        .map_err(|error| Rejected::bad(error.to_string()))?
                        .filter(|selected| selected.matches(requested))
                    {
                        return Ok(Some(selected));
                    }
                }
                // Docker retries a 404 with a platform-specific pull.
                return Err(Rejected(
                    404,
                    format!(
                        "image does not match the specified platform {}",
                        requested.name()
                    ),
                ));
            }
        }
        Ok(image)
    }

    fn process(
        &self,
        ledger: &Ledger,
        config: &Value,
        restoring: bool,
        platform: Option<LinuxPlatform>,
        installed: Option<registry::Image>,
    ) -> Result<(Value, ContainerImage), Rejected> {
        let requested = config["Image"]
            .as_str()
            .ok_or_else(|| Rejected::bad("missing Docker image reference"))?;
        let reference = ledger.tags.resolve(requested);
        let process = |image: &request::Image| {
            if requested == image.reference {
                image.process(config, self.mapped_ids, self.vcpu_count)
            } else {
                let mut canonical = config.clone();
                canonical["Image"] = json!(image.reference);
                image.process(&canonical, self.mapped_ids, self.vcpu_count)
            }
        };
        if self.boot_reference(reference) {
            if platform == Some(LinuxPlatform::Amd64) {
                return Err(Rejected(
                    404,
                    "boot image does not match the specified platform linux/amd64".into(),
                ));
            }
            return Ok((
                self.resolve_account(process(&self.image)?)?,
                ContainerImage::new(&self.image, None),
            ));
        }
        if self.store.is_none() {
            // Preserve the existing request validation on the boot-only route.
            return Ok((
                self.resolve_account(self.image.process(
                    config,
                    self.mapped_ids,
                    self.vcpu_count,
                )?)?,
                ContainerImage::new(&self.image, None),
            ));
        }
        let (image, store) = if let Some(image) = installed {
            (Some(image), None)
        } else {
            let store = self.image_store(ledger)?;
            let image = Self::resolve_create_image(&store, ledger, requested, restoring, platform)?;
            (image, Some(store))
        };
        let image = image
            .filter(|image| restoring || ledger.tags.removed_platform(&image.manifest).is_none())
            .ok_or_else(|| Rejected(404, "image is not staged".into()))?;
        let spec = process(&image.metadata)?;
        let mut container_image = ContainerImage::new(&image.metadata, Some(&image.manifest));
        if ledger.tags.parent(container_image.target()).is_some() {
            container_image.id = container_image.target().to_owned();
        }
        let Some(mut store) =
            store.filter(|_| image.metadata.config_digest != self.image.config_digest)
        else {
            return Ok((self.resolve_account(spec)?, container_image));
        };
        if !store
            .installed(&image)
            .map_err(|error| Rejected::internal(error.to_string()))?
        {
            if !ledger.active.is_empty() {
                // A running container can hold the pooled connection. Use
                // another authenticated channel without touching live roots.
                let mut peer = self.scoped_peer()?;
                let install = store.ensure_guest(&mut peer, &image);
                if let Some(error) = install.as_ref().err().filter(|error| {
                    image_capacity(error)
                        && image::Tags::local_digest(&image.metadata.reference).is_some()
                }) {
                    drop(peer);
                    let mut peer = self.scoped_peer()?;
                    let active = ledger
                        .active
                        .iter()
                        .filter_map(|item| item.container.spec["image_digest"].as_str())
                        .collect();
                    store
                        .evict_idle_guest_roots(&mut peer, &active, error)
                        .and_then(|()| store.ensure_guest(&mut peer, &image))
                        .map_err(Rejected::guest)?;
                } else {
                    install.map_err(Rejected::guest)?;
                }
            } else {
                self.with_guest(|peer| store.ensure_guest(peer, &image))?;
            }
        }
        Ok((self.resolve_account(spec)?, container_image))
    }

    fn resolve_account(&self, mut spec: Value) -> Result<Value, Rejected> {
        if spec["account"].is_null() {
            return Ok(spec);
        }
        let mut peer = self.scoped_peer()?;
        let reply = peer.exchange(Kind::Account, Kind::Account, &json!({
            "boot_id":peer.boot,"image_digest":spec["image_digest"],"account":spec["account"],
        }), Duration::from_secs(2)).map_err(|error| match error {
            WireError::PeerError(code) if code == "unknown_account" =>
                Rejected::bad("unknown or unmapped OCI image account"),
            _ => Rejected::internal(error.to_string()),
        })?;
        for field in ["uid", "gid"] {
            let id = reply[field]
                .as_u64()
                .filter(|id| *id < u64::from(conjet_launch_service::spec::ID_MAP_WIDTH))
                .ok_or_else(|| {
                    Rejected::internal("invalid native image account acknowledgement")
                })?;
            spec[field] = json!(id);
        }
        spec.as_object_mut()
            .expect("typed native process")
            .remove("account");
        Ok(spec)
    }

    fn check_network_aliases(
        ledger: &Ledger,
        attachment: &network::Attachment,
        replacing: Option<&str>,
    ) -> Result<(), Rejected> {
        let names = attachment.dns_names();
        if ledger.active.iter().any(|item| {
            if replacing == Some(item.container.id.as_str()) {
                return false;
            }
            item.state().networks.iter().any(|entry| {
                entry.network.id == attachment.network.id
                    && conjet_launch_service::spec::network_aliases_conflict(
                        &entry.dns_names(),
                        entry.alias_project.as_deref(),
                        &names,
                        attachment.alias_project.as_deref(),
                    )
            })
        }) {
            return Err(Rejected(409, "private DNS alias is already owned".into()));
        }
        Ok(())
    }

    fn check_network_address_lease(
        ledger: &Ledger,
        item: &Item,
        attachment: &network::Attachment,
    ) -> Result<(), Rejected> {
        let Some(requested) = attachment.ipam.map(|ipam| ipam.requested) else {
            return Ok(());
        };
        let network = &attachment.network.id;
        for other in &ledger.active {
            if std::ptr::eq(other.as_ref(), item) {
                continue;
            }
            let state = other.state();
            if !state.started || state.terminal.is_some() || state.removed {
                continue;
            }
            let Some(peer) = state
                .networks
                .iter()
                .find(|entry| &entry.network.id == network)
                .and_then(|entry| entry.ipam)
            else {
                continue;
            };
            let assigned = state.network_addresses.get(network);
            if requested.conflicts(peer.requested)
                || assigned.is_some_and(|address| requested.conflicts_with_assigned(*address))
            {
                return Err(Rejected(
                    409,
                    "private bridge address is already in use".into(),
                ));
            }
            if assigned.is_none()
                && (requested.ipv4.is_some() != peer.requested.ipv4.is_some()
                    || requested.ipv6.is_some() != peer.requested.ipv6.is_some())
            {
                return Err(Rejected(
                    409,
                    "private bridge address allocation is in progress".into(),
                ));
            }
        }
        Ok(())
    }

    fn compose_replacement(
        ledger: &Ledger,
        name: &str,
        config: &Value,
        attachments: &[network::Attachment],
    ) -> Option<(String, String)> {
        let (previous, final_name) = name.split_once('_')?;
        let project = config["Labels"]["com.docker.compose.project"].as_str()?;
        let service = config["Labels"]["com.docker.compose.service"].as_str()?;
        let number = config["Labels"]["com.docker.compose.container-number"].as_str()?;
        if previous.len() != 12 || final_name != format!("{project}-{service}-{number}") {
            return None;
        }
        let owned_network = if attachments.is_empty() {
            config["HostConfig"]["NetworkMode"] == "none"
        } else {
            attachments
                .iter()
                .all(|entry| entry.network.labels["com.docker.compose.project"] == project)
        };
        if !owned_network {
            return None;
        }
        ledger.active.iter().find_map(|item| {
            let old = &item.container;
            let labels = &old.config["Labels"];
            if &old.id[..12] != previous
                || old.name().as_str() != final_name
                || labels["com.docker.compose.project"] != project
                || labels["com.docker.compose.service"] != service
                || labels["com.docker.compose.container-number"] != number
            {
                return None;
            }
            let state = item.state();
            let same_network = state.networks.len() == attachments.len()
                && (!attachments.is_empty() || old.config["HostConfig"]["NetworkMode"] == "none")
                && state.networks.iter().zip(attachments).all(|(old, new)| {
                    old.network.id == new.network.id && old.aliases == new.aliases
                });
            same_network.then(|| (old.id.clone(), final_name.to_owned()))
        })
    }

    fn publish_networks(
        &self,
        ledger: &mut Ledger,
        networks: Vec<network::Network>,
    ) -> Result<(), Rejected> {
        if self.retain_containers {
            let root = self
                .archive_root
                .as_ref()
                .ok_or_else(|| Rejected::internal("private bridge record store is unavailable"))?;
            if let Err(error) = network::save(root, &networks) {
                // A failed directory sync may follow publication of the new record.
                ledger.poisoned = true;
                return Err(Rejected::internal(format!(
                    "cannot save private bridge records: {error:#}"
                )));
            }
        }
        ledger.networks = networks;
        Ok(())
    }

    fn create_network(&self, config: Value) -> Result<Value, Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(
                409,
                "private bridges are draining or unresolved".into(),
            ));
        }
        let id =
            hex(&random::<32>()
                .map_err(|_| Rejected::internal("cannot allocate network identity"))?);
        let existing = std::iter::once(&self.built_in_bridge).chain(&ledger.networks);
        let mut network = None;
        for subnet in 0..BridgeScope::SUBNET_COUNT {
            if existing
                .clone()
                .any(|network| network.scope.subnet() == subnet)
            {
                continue;
            }
            let candidate = network::Network::new(&config, id.clone(), subnet)?;
            let plan = candidate.address_plan();
            if existing
                .clone()
                .all(|network| !network.address_plan().overlaps(plan))
            {
                network = Some(candidate);
                break;
            }
        }
        let network = network.ok_or_else(|| {
            Rejected(
                409,
                "private bridge capacity is exhausted or its address pool overlaps".into(),
            )
        })?;
        if ledger
            .networks
            .iter()
            .any(|other| other.name == network.name)
        {
            return Err(Rejected(
                409,
                "private bridge name is already in use".into(),
            ));
        }
        let mut networks = ledger.networks.clone();
        networks.push(network);
        self.publish_networks(&mut ledger, networks)?;
        Ok(json!({"Id":id,"Warning":""}))
    }

    fn create_overlay_members(&self, vni: u32, config: overlay::Plan) -> Result<Value, Rejected> {
        self.require_owned_overlay(vni)?;
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing
            || ledger.poisoned
            || ledger.networks.iter().any(|net| net.overlay == Some(vni))
        {
            return Err(Rejected(
                409,
                "private overlay admission is unavailable".into(),
            ));
        }
        let existing = std::iter::once(&self.built_in_bridge).chain(&ledger.networks);
        let mut allocated = (0..BridgeScope::SUBNET_COUNT)
            .filter(|subnet| existing.clone().all(|net| net.scope.subnet() != *subnet));
        let mut created = Vec::with_capacity(config.members.len());
        for (index, member) in config.members.iter().enumerate() {
            if existing.clone().any(|net| net.name == member.name)
                || config.members[..index]
                    .iter()
                    .any(|prior| prior.name == member.name || prior.gateway == member.gateway)
            {
                return Err(Rejected::bad(
                    "private overlay member name or gateway is already in use",
                ));
            }
            let scope = allocated
                .next()
                .ok_or_else(|| Rejected(409, "private overlay bridge capacity exhausted".into()))?;
            let id =
                hex(&random::<32>()
                    .map_err(|_| Rejected::internal("allocate overlay member ID"))?);
            let mut candidate = network::Network::new(
                &json!({
                    "Name": member.name, "Driver": "bridge", "Internal": true,
                    "IPAM": {"Config": [{"Subnet": config.subnet, "Gateway": member.gateway}]},
                }),
                id,
                scope,
            )?;
            if existing
                .clone()
                .any(|net| net.address_plan().overlaps(candidate.address_plan()))
            {
                return Err(Rejected(
                    409,
                    "private overlay address pool overlaps another network".into(),
                ));
            }
            candidate.overlay = Some(vni);
            created.push(candidate);
        }
        let wire: Vec<_> = created
            .iter()
            .map(|net| json!({"scope": net.scope, "plan": net.address_plan()}))
            .collect();
        let reply =
            self.exchange_network(json!({"action":"link_overlay", "vni": vni, "members": wire}))?;
        if reply["linked"] != true {
            ledger.poisoned = true;
            return Err(Rejected::internal(
                "private overlay link acknowledgement was invalid",
            ));
        }
        let identifiers: Vec<_> = created
            .iter()
            .map(|net| json!({"Id": net.id, "Name": net.name}))
            .collect();
        ledger.networks.extend(created);
        Ok(json!({"members": identifiers}))
    }

    fn overlay_member_packets(&self, vni: u32) -> Result<Value, Rejected> {
        self.require_owned_overlay(vni)?;
        let ledger = self.ledger.lock().unwrap();
        if !ledger
            .networks
            .iter()
            .any(|network| network.overlay == Some(vni))
        {
            return Err(Rejected(404, "private overlay fabric is absent".into()));
        }
        self.exchange_network(json!({"action": "inspect_overlay", "vni": vni}))
    }

    fn delete_overlay_members(&self, vni: u32) -> Result<(), Rejected> {
        self.require_owned_overlay(vni)?;
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(
                409,
                "private overlay admission is unavailable".into(),
            ));
        }
        if ledger.active.iter().any(|item| {
            item.state()
                .networks
                .iter()
                .any(|entry| entry.network.overlay == Some(vni))
        }) {
            return Err(Rejected(409, "private overlay still owns tasks".into()));
        }
        if !ledger.networks.iter().any(|net| net.overlay == Some(vni)) {
            return Ok(());
        }
        let reply = self.exchange_network(json!({"action":"unlink_overlay", "vni": vni}))?;
        if reply["removed"] != true {
            ledger.poisoned = true;
            return Err(Rejected::internal(
                "private overlay removal acknowledgement was invalid",
            ));
        }
        ledger.networks.retain(|net| net.overlay != Some(vni));
        Ok(())
    }

    fn require_owned_overlay(&self, vni: u32) -> Result<(), Rejected> {
        if !(4096..(1 << 24)).contains(&vni)
            || !self
                .archive_root
                .as_ref()
                .is_some_and(|path| path.starts_with(COMPARISON_SCRATCH))
        {
            return Err(Rejected(
                403,
                "private overlay requires an owned compatibility profile".into(),
            ));
        }
        Ok(())
    }

    fn list_networks(&self, filters: &discovery::Filters) -> Value {
        let ledger = self.ledger.lock().unwrap();
        json!(std::iter::once(&self.built_in_bridge)
            .chain(&ledger.networks)
            .filter(|network| filters.matches_network(&network.name, &network.id, &network.labels))
            .map(|network| network.inspect(json!({})))
            .collect::<Vec<_>>())
    }

    fn list_containers(&self, filters: &discovery::Filters, all: bool) -> Value {
        let ledger = self.ledger.lock().unwrap();
        let selected = ledger
            .active
            .iter()
            .filter_map(|item| {
                let state = item.state();
                let container = &item.container;
                let labels = &container.config["Labels"];
                let name = container.name();
                if !filters.matches_container_status(state.status(), all)
                    || !filters.matches(&name, labels)
                {
                    return None;
                }
                let command = container.spec["argv"]
                    .as_array()
                    .expect("validated native argv")
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                let networks = state.network_settings();
                let ports = item
                    .published
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|_| !state.network_addresses.is_empty())
                    .map(port::PublishedPort::summary)
                    .unwrap_or_default();
                Some(json!({"Id":container.id,"Names":[format!("/{name}")],
                        "Image":container.config["Image"],"ImageID":container.image.id,
                        "Command":command,"Created":container.created.as_secs(),"Labels":labels,
                        "State":state.status(),"Status":state.status(),
                        "NetworkSettings":{"Networks":networks},"Ports":ports,
                        "Mounts":container.mounts() }))
            })
            .collect::<Vec<_>>();
        json!(selected)
    }

    fn find_network<'a>(
        &'a self,
        ledger: &'a Ledger,
        reference: &str,
    ) -> Option<&'a network::Network> {
        std::iter::once(&self.built_in_bridge)
            .chain(&ledger.networks)
            .find(|entry| entry.matches(reference))
    }

    fn inspect_network(&self, reference: &str) -> Result<Value, Rejected> {
        let ledger = self.ledger.lock().unwrap();
        let network = self
            .find_network(&ledger, reference)
            .ok_or_else(|| Rejected(404, "private bridge was not found".into()))?;
        let mut endpoints = serde_json::Map::new();
        for item in &ledger.active {
            if let Some(addresses) = item.state().network_addresses.get(&network.id) {
                let prefix = network.address_plan().ipv4.prefix;
                let ipv6 = addresses
                    .ipv6
                    .map(|ip| {
                        format!(
                            "{ip}/{}",
                            conjet_launch_service::bridge_ipam::PrivateIpv6::PREFIX
                        )
                    })
                    .unwrap_or_default();
                endpoints.insert(
                    item.container.id.clone(),
                    json!({
                        "Name":item.container.name().as_str(),
                        "IPv4Address":format!("{}/{prefix}", addresses.address),
                        "IPv6Address":ipv6,
                    }),
                );
            }
        }
        Ok(network.inspect(Value::Object(endpoints)))
    }

    fn remove_network(&self, reference: &str) -> Result<(), Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(
                409,
                "private bridges are draining or unresolved".into(),
            ));
        }
        if self.built_in_bridge.matches(reference) {
            return Err(Rejected(
                403,
                "the built-in bridge cannot be removed".into(),
            ));
        }
        let index = ledger
            .networks
            .iter()
            .position(|network| network.matches(reference))
            .ok_or_else(|| Rejected(404, "private bridge was not found".into()))?;
        if !self.remove_network_at(&mut ledger, index)? {
            return Err(Rejected(
                409,
                "private bridge still has attached containers".into(),
            ));
        }
        Ok(())
    }

    fn remove_network_at(&self, ledger: &mut Ledger, index: usize) -> Result<bool, Rejected> {
        let network = &ledger.networks[index];
        if network.overlay.is_some() {
            return Err(Rejected(
                409,
                "overlay member requires fabric teardown".into(),
            ));
        }
        if ledger.active.iter().any(|item| {
            item.state()
                .networks
                .iter()
                .any(|entry| entry.network.id == network.id)
        }) {
            return Ok(false);
        }
        let reply = self.exchange_network(json!({"action":"remove","scope":network.scope}))?;
        if reply["removed"] != true {
            ledger.poisoned = true;
            return Err(Rejected::internal(
                "bridge removal acknowledgement was invalid",
            ));
        }
        let mut networks = ledger.networks.clone();
        networks.remove(index);
        self.publish_networks(ledger, networks)?;
        Ok(true)
    }

    fn change_network(
        &self,
        reference: &str,
        item: &Item,
        endpoint: Option<&Value>,
    ) -> Result<(), Rejected> {
        let _control = item.control.lock().unwrap();
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(
                409,
                "private bridge is draining or unresolved".into(),
            ));
        }
        let network = self
            .find_network(&ledger, reference)
            .ok_or_else(|| Rejected(404, "private bridge was not found".into()))?;
        if item.container.buildkit_worker {
            return Err(Rejected::bad(
                "the verified BuildKit worker owns its bridge",
            ));
        }
        if endpoint.is_some() && network.overlay.is_some() && !item.container.auto_remove {
            return Err(Rejected::bad("private overlay tasks must be disposable"));
        }
        let attachment = endpoint
            .map(|endpoint| {
                network::configured_endpoint(
                    network,
                    endpoint,
                    &item.container.name(),
                    &item.container.config["Labels"],
                )
            })
            .transpose()?;
        if let Some(entry) = &attachment {
            Self::check_network_aliases(&ledger, entry, Some(item.container.id.as_str()))?;
        }
        let mut state = item.state();
        if state.removed || state.error.is_some() {
            return Err(Rejected(
                404,
                "container no longer owns an eligible lifecycle".into(),
            ));
        }
        let existing = state
            .networks
            .iter()
            .position(|current| current.network.id == network.id);
        // Preserve the implicit default bridge selection used by callers
        // that configure their first custom endpoint before start.
        let replacing_default = attachment.is_some()
            && existing.is_none()
            && !state.started
            && request::falsey(&item.container.config["HostConfig"]["NetworkMode"])
            && request::falsey(&item.container.config["NetworkingConfig"])
            && matches!(state.networks.as_slice(), [current] if current.network.scope == BridgeScope::BuiltIn);
        if attachment.is_some() && existing.is_some() {
            return Err(Rejected(
                409,
                "container is already attached to that bridge".into(),
            ));
        }
        if attachment.is_none() && existing.is_none() {
            return Err(Rejected(
                404,
                "container is not attached to that bridge".into(),
            ));
        }
        let live = state.started && state.terminal.is_none();
        let address = if live {
            if state.network_addresses.len() != state.networks.len() {
                return Err(Rejected(
                    409,
                    "container network launch is still pending".into(),
                ));
            }
            if let Some(attachment) = &attachment {
                Self::check_network_address_lease(&ledger, item, attachment)?;
            }
            let handle = state
                .native_handle
                .as_ref()
                .ok_or_else(|| Rejected(409, "container launch is still pending".into()))?;
            let operation = attachment.as_ref().map_or_else(
                || json!({"action":"disconnect","handle":handle,"scope":network.scope}),
                |entry| {
                    json!({"action":"connect","handle":handle,"aliases":entry.dns_names(),
                              "alias_project":entry.alias_project,"scope":entry.network.scope, "ipam":entry.ipam})
                },
            );
            let reply = self.exchange_network(operation)?;
            if let Some(endpoint) = &attachment {
                let reported = serde_json::from_value(json!({
                    "address":reply["network_address"],
                    "ipv6":reply["network_ipv6"],
                }))
                .map_err(anyhow::Error::from)
                .and_then(|assigned| checked_network_address(assigned, endpoint));
                match reported {
                    Ok(address) => Some(address),
                    Err(_) => {
                        ledger.poisoned = true;
                        return Err(Rejected::internal(
                            "bridge address acknowledgement was invalid",
                        ));
                    }
                }
            } else if reply["network_address"].is_null() && reply["network_ipv6"].is_null() {
                None
            } else {
                ledger.poisoned = true;
                return Err(Rejected::internal(
                    "bridge change acknowledgement was invalid",
                ));
            }
        } else {
            None
        };
        if let Some(attachment) = attachment {
            if replacing_default {
                state.networks.clear();
            }
            state.networks.push(attachment);
        } else {
            state.networks.remove(existing.expect("owned bridge"));
        }
        if let Some(address) = address {
            state.network_addresses.insert(network.id.clone(), address);
        } else if live {
            state.network_addresses.remove(&network.id);
        }
        if live {
            if let Some(published) = item.published.lock().unwrap().as_ref() {
                published.set_target(if state.network_addresses.is_empty() {
                    None
                } else {
                    state.native_handle.clone()
                });
            }
        }
        if ledger.saved_containers.contains_key(&item.container.id) {
            let mut records = ledger.saved_containers.clone();
            let record = records
                .get_mut(&item.container.id)
                .expect("saved container");
            network::record_attachments(&mut record.config, &state.networks);
            if let Err(error) = self.publish_containers(&mut ledger, records) {
                ledger.poisoned = true;
                return Err(error);
            }
        }
        Ok(())
    }

    fn exchange_network(&self, operation: Value) -> Result<Value, Rejected> {
        let mut native = self.native.lock().unwrap();
        if native.broken {
            return Err(Rejected::internal(
                "authenticated native channel is unresolved",
            ));
        }
        let mut transient;
        let boot = native.boot.clone();
        let peer = if let Some(peer) = native.pool.last_mut() {
            peer
        } else {
            transient =
                client::Connection::open(&native.peer_directory, &native.identity, &native.key)
                    .map_err(|error| Rejected::internal(error.to_string()))?;
            if transient.boot != boot {
                return Err(Rejected::internal(
                    "private bridge guest generation changed",
                ));
            }
            &mut transient
        };
        match peer.exchange(
            Kind::Network,
            Kind::Network,
            &json!({"boot_id":boot,"budget_ms":2500,"operation":operation}),
            Duration::from_secs(3),
        ) {
            Ok(reply) => Ok(reply),
            Err(WireError::PeerError(code)) => match code.as_str() {
                "not_found" | "not_running" | "busy" | "address_in_use" => {
                    Err(Rejected(409, format!("private bridge: {code}")))
                }
                "unsupported_option" => Err(Rejected::bad(
                    "container requires bridge permissions at start",
                )),
                "cleanup_failed" => {
                    native.broken = true;
                    Err(Rejected::internal("private bridge cleanup is unresolved"))
                }
                _ => Err(Rejected::internal(format!(
                    "private bridge rejected operation: {code}"
                ))),
            },
            Err(error) => {
                native.broken = true;
                native.pool.clear();
                Err(Rejected::internal(error.to_string()))
            }
        }
    }

    fn inspect_image(&self, source: &str) -> Result<Value, Rejected> {
        self.inspect_image_platform(source, None)
    }

    fn inspect_image_platform(
        &self,
        source: &str,
        platform: Option<LinuxPlatform>,
    ) -> Result<Value, Rejected> {
        let ledger = self.ledger.lock().unwrap();
        let reference = ledger.tags.resolve(source);
        let boot = self.boot_reference(reference);
        if boot && platform == Some(LinuxPlatform::Amd64) {
            return Err(Rejected(
                404,
                "boot image does not match the specified platform linux/amd64".into(),
            ));
        }
        if let Ok(store) = self.image_store(&ledger) {
            let reference = if boot {
                &self.image.reference
            } else {
                reference
            };
            let image = if platform.is_some() && !boot {
                Self::resolve_create_image(&store, &ledger, source, false, platform)?
                    .filter(|image| ledger.tags.removed_platform(&image.manifest).is_none())
                    .ok_or_else(|| Rejected(404, "image is not staged".into()))
            } else {
                Self::operation_image(&store, &ledger, reference)
            };
            match image {
                Ok(image) => {
                    let (_, target) = image
                        .metadata
                        .reference
                        .rsplit_once('@')
                        .expect("immutable image reference");
                    let mut info = Self::stored_image_info(&ledger, &store, &image, None)?;
                    if target != image.manifest {
                        info["Id"] = json!(target);
                    }
                    if target != image.manifest || image::id_prefix(reference).is_some() {
                        info["RepoTags"] =
                            json!(ledger.tags.names_for_digest(target).collect::<Vec<_>>());
                    }
                    return Ok(info);
                }
                Err(Rejected(404, _)) if boot => {}
                Err(Rejected(404, message)) if message == "image is not staged" => {
                    if let Some((target, _)) =
                        Self::removed_image_target(&ledger, &store, reference)?
                    {
                        return Ok(json!({
                            "Id":target, "RepoTags":ledger.tags.names_for_digest(&target).collect::<Vec<_>>(),
                            "RepoDigests":Self::image_digest_names(&ledger, &target).collect::<BTreeSet<_>>(),
                            "Architecture":"", "Os":"", "Size":0
                        }));
                    }
                }
                Err(error) => return Err(error),
            }
        }
        if boot {
            Ok(Self::image_info(&ledger, &self.image))
        } else {
            Err(Rejected(404, "image is not staged".into()))
        }
    }

    fn operation_image(
        store: &registry::Store,
        ledger: &Ledger,
        reference: &str,
    ) -> Result<registry::Image, Rejected> {
        let found = if let Some(prefix) = image::id_prefix(reference) {
            Self::image_by_id(store, ledger, prefix)?
        } else {
            Self::staged_image(store, ledger, reference).ok().flatten()
        };
        found
            .filter(|image| ledger.tags.removed_platform(&image.manifest).is_none())
            .ok_or_else(|| Rejected(404, "image is not staged".into()))
    }

    fn image_digest_names<'a>(
        ledger: &'a Ledger,
        target: &'a str,
    ) -> impl Iterator<Item = &'a str> {
        ledger
            .tags
            .digest_references()
            .chain(ledger.registry_images.keys().map(String::as_str))
            .filter(move |name| {
                name.rsplit_once('@')
                    .is_some_and(|(_, digest)| digest == target)
            })
    }

    fn removed_image_target(
        ledger: &Ledger,
        store: &registry::Store,
        reference: &str,
    ) -> Result<Option<(String, String)>, Rejected> {
        if !ledger.tags.has_removed_platforms() {
            return Ok(None);
        }
        let prefix = image::id_prefix(reference);
        let mut found: Option<(String, String)> = None;
        let references = Self::named_image_references(ledger)
            .map(str::to_owned)
            .chain(
                ledger
                    .tags
                    .dangling_targets()
                    .map(|target| format!("{}@{target}", archive::LOCAL)),
            );
        for name in references {
            let (_, target) = name.rsplit_once('@').expect("immutable image reference");
            let matches = prefix.map_or_else(
                || name == reference,
                |prefix| {
                    target
                        .strip_prefix("sha256:")
                        .is_some_and(|id| id.starts_with(prefix))
                },
            );
            if !matches {
                continue;
            }
            let manifest = store.manifest_for_reference(&name).map_err(|error| {
                Rejected::internal(format!("resolve removed image platform: {error:#}"))
            })?;
            if ledger.tags.removed_platform(&manifest).is_some() {
                if found
                    .as_ref()
                    .is_some_and(|(previous, _)| previous != target)
                {
                    return Err(Rejected(404, "ambiguous image ID".into()));
                }
                found = Some((target.to_owned(), manifest.into_owned()));
            }
        }
        Ok(found)
    }

    fn named_image_references(ledger: &Ledger) -> impl Iterator<Item = &str> {
        ledger
            .tags
            .entries()
            .map(|(_, target)| target)
            .chain(ledger.tags.digest_references())
            .chain(ledger.registry_images.keys().map(String::as_str))
    }

    fn image_by_id(
        store: &registry::Store,
        ledger: &Ledger,
        prefix: &str,
    ) -> Result<Option<registry::Image>, Rejected> {
        let failed = |error| Rejected::internal(format!("resolve image ID: {error:#}"));
        let staged = store.list(&ledger.registry_images).map_err(failed)?;
        let available: BTreeSet<_> = staged.iter().map(|image| image.manifest.as_str()).collect();
        let mut indexed_leaves = BTreeSet::new();
        let mut targets = BTreeMap::new();
        let published = Self::named_image_references(ledger)
            .map(str::to_owned)
            .chain(
                ledger
                    .tags
                    .dangling_targets()
                    .map(|digest| format!("{}@{digest}", archive::LOCAL)),
            );
        for reference in published {
            let (_, target) = reference
                .rsplit_once('@')
                .expect("immutable image reference");
            if targets.contains_key(target) {
                continue;
            }
            let manifest = store.manifest_for_reference(&reference).map_err(failed)?;
            if !available.contains(manifest.as_ref())
                && ledger.tags.removed_platform(&manifest).is_none()
            {
                continue;
            }
            if target != manifest {
                indexed_leaves.insert(manifest.to_string());
            }
            targets.insert(
                target.to_owned(),
                (reference.clone(), manifest.into_owned()),
            );
        }
        for image in &staged {
            if !indexed_leaves.contains(&image.manifest)
                && !ledger.tags.is_retained_leaf(&image.manifest)
            {
                targets
                    .entry(image.manifest.clone())
                    .or_insert_with(|| (image.metadata.reference.clone(), image.manifest.clone()));
            }
        }
        let matches = |digest: &str| {
            digest
                .strip_prefix("sha256:")
                .is_some_and(|id| id.starts_with(prefix))
        };
        let mut by_target = targets.iter().filter(|(target, _)| matches(target));
        let entry = if let Some((_, entry)) = by_target.next() {
            if by_target.next().is_some() {
                return Err(Rejected(404, "ambiguous image ID".into()));
            }
            Some(entry)
        } else {
            // Standalone legacy images expose their config digest as the ID.
            let mut by_config = staged
                .iter()
                .filter(|image| matches(&image.metadata.config_digest))
                .filter_map(|image| targets.get(&image.manifest));
            let entry = by_config.next();
            if by_config.next().is_some() {
                return Err(Rejected(404, "ambiguous image ID".into()));
            }
            entry
        };
        entry.map_or(Ok(None), |(reference, manifest)| {
            // A directly selected manifest was already validated in list().
            // Indexed targets still need get_manifest's index proof.
            if let Some(image) = staged
                .into_iter()
                .find(|image| image.manifest == *manifest && image.metadata.reference == *reference)
            {
                return Ok(Some(image));
            }
            store.get_manifest(reference, manifest).map_err(failed)
        })
    }

    fn staged_image(
        store: &registry::Store,
        ledger: &Ledger,
        reference: &str,
    ) -> anyhow::Result<Option<registry::Image>> {
        if let Some((_, target)) = reference.rsplit_once('@') {
            let private_leaf = ledger.tags.is_retained_leaf(target)
                && ledger.tags.dangling_since(target).is_none()
                && !Self::named_image_references(ledger).any(|name| {
                    name.rsplit_once('@')
                        .is_some_and(|(_, digest)| digest == target)
                });
            if ledger.tags.retired(target).is_some() || private_leaf {
                return Ok(None);
            }
        }
        if let Some(record) = ledger.tags.digest_record(reference) {
            return store.get_manifest(reference, &record.manifest);
        }
        let canonical = store.canonical_reference(reference).ok();
        if let Some((reference, record)) = canonical
            .as_deref()
            .and_then(|name| ledger.tags.digest_record(name).map(|record| (name, record)))
        {
            return store.get_manifest(reference, &record.manifest);
        }
        let image = store.get(reference)?;
        Ok(image.filter(|image| {
            // Managed content can outlive a registry name. Older stores still
            // resolve their legacy cached names until a digest is recorded.
            !ledger.tags.manages_digest_names(&image.manifest)
                || image::Tags::local_digest(reference).is_some()
                || [Some(reference), canonical.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|name| {
                        ledger.registry_images.contains_key(name)
                            || ledger.tags.names_for(name).next().is_some()
                    })
        }))
    }

    fn stored_image_info(
        ledger: &Ledger,
        store: &registry::Store,
        image: &registry::Image,
        content: Option<&mut BTreeMap<String, u64>>,
    ) -> Result<Value, Rejected> {
        let mut info = Self::image_info(ledger, &image.metadata);
        store
            .add_image_metadata(image, &mut info, content)
            .map_err(|error| Rejected::internal(format!("read image metadata: {error}")))?;
        if let Some(parent) = ledger.tags.parent(image.target()) {
            info["Id"] = json!(image.target());
            info["Parent"] = json!(parent);
        }
        Ok(info)
    }

    fn image_info(ledger: &Ledger, image: &request::Image) -> Value {
        json!({
            "Id":image.config_digest,"Os":"linux","Architecture":"arm64",
            "Config":image.defaults,"RepoDigests":[image.reference],
            "RootFS":{"Type":"layers","Layers":image.diff_ids},
            "RepoTags":ledger.tags.names_for(&image.reference).collect::<Vec<_>>(),
        })
    }

    fn list_images(
        &self,
        before: &[String],
        since: &[String],
        until: Option<archive::ImageTimestamp>,
        options: image_summary::Options,
    ) -> Result<Vec<image_summary::Entry>, Rejected> {
        let ledger = self.ledger.lock().unwrap();
        let store = self
            .store
            .as_ref()
            .map(|_| self.image_store(&ledger))
            .transpose()?;
        let mut images = vec![image_summary::Entry {
            info: Self::image_info(&ledger, &self.image),
            recorded: until.map(|_| self.boot_image_recorded),
            ..Default::default()
        }];
        if let Some(store) = store.as_deref() {
            let mut tags_by_manifest = BTreeMap::<_, BTreeMap<_, image_summary::Names<'_>>>::new();
            for (tag, target) in ledger.tags.entries() {
                let manifest = store.manifest_for_reference(target).map_err(|error| {
                    Rejected::internal(format!("resolve image tag content: {error}"))
                })?;
                let (_, digest) = target.rsplit_once('@').expect("validated image target");
                tags_by_manifest
                    .entry(manifest)
                    .or_default()
                    .entry(digest)
                    .or_default()
                    .tags
                    .push(tag);
            }
            for target in ledger.tags.dangling_targets() {
                let indexed = registry::index_child(store.root(), target).map_err(|error| {
                    Rejected::internal(format!("read untagged image index: {error:#}"))
                })?;
                if let Some(manifest) = indexed.map(std::borrow::Cow::Owned).or_else(|| {
                    ledger
                        .tags
                        .removed_platform(target)
                        .map(|_| std::borrow::Cow::Borrowed(target))
                }) {
                    tags_by_manifest
                        .entry(manifest)
                        .or_default()
                        .entry(target)
                        .or_default();
                }
            }
            for image in store
                .list(&ledger.registry_images)
                .map_err(|error| Rejected::internal(error.to_string()))?
            {
                if ledger.tags.removed_platform(&image.manifest).is_some() {
                    continue;
                }
                let mut content = BTreeMap::new();
                let mut info = Self::stored_image_info(
                    &ledger,
                    store,
                    &image,
                    options.shared_size.then_some(&mut content),
                )?;
                let mut targets = tags_by_manifest
                    .remove(image.manifest.as_str())
                    .unwrap_or_default();
                let tags: BTreeSet<_> = targets
                    .values()
                    .flat_map(|target| target.tags.iter().copied())
                    .collect();
                info["RepoTags"] = json!(tags);
                let digests: Vec<_> = ledger.tags.digest_records(&image.manifest).collect();
                for (name, _) in &digests {
                    let (_, target) = name.rsplit_once('@').expect("validated registry digest");
                    targets.entry(target).or_default().digests.push(*name);
                }
                if targets.is_empty()
                    && ledger.tags.dangling_since(&image.manifest).is_none()
                    && ledger.tags.is_retained_leaf(&image.manifest)
                {
                    continue;
                }
                if ledger.tags.manages_digest_names(&image.manifest) {
                    let archived = format!("{}@{}", archive::LOCAL, image.manifest);
                    if !digests.is_empty() {
                        info["RepoDigests"] =
                            json!(digests.iter().map(|(name, _)| *name).collect::<Vec<_>>());
                    } else if !ledger
                        .registry_images
                        .contains_key(&image.metadata.reference)
                        && !self.boot_reference(&image.metadata.reference)
                        && ledger
                            .tags
                            .names_for(&image.metadata.reference)
                            .next()
                            .is_none()
                    {
                        info["RepoDigests"] = json!([archived]);
                    }
                }
                if options.identity {
                    let origins: Vec<_> = ledger
                        .tags
                        .pull_origins(&image.manifest)
                        .map(|repository| json!({"Repository":repository}))
                        .collect();
                    if !origins.is_empty() {
                        info["Manifests"][0]["ImageData"]["Identity"] = json!({"Pull":origins});
                    }
                }
                let recorded = until
                    .filter(|_| {
                        info["RepoTags"]
                            .as_array()
                            .expect("image aliases")
                            .is_empty()
                    })
                    .map(|_| {
                        store.image_record_time(&image).map(|published| {
                            let is_local = info["RepoDigests"][0]
                                .as_str()
                                .and_then(image::Tags::local_digest)
                                .is_some();
                            let dangling = is_local
                                .then(|| ledger.tags.dangling_since(&image.manifest))
                                .flatten();
                            published.max(dangling.unwrap_or(published))
                        })
                    })
                    .transpose()
                    .map_err(|error| {
                        Rejected::internal(format!("read image record time: {error}"))
                    })?;
                let entry = image_summary::Entry {
                    info,
                    recorded,
                    content,
                };
                if targets.keys().any(|target| *target != image.manifest) {
                    for (target, names) in targets {
                        let mut target_entry = entry.clone();
                        target_entry.info["RepoTags"] = json!(names.tags);
                        target_entry.info["RepoDigests"] = json!(names.digests);
                        if target != image.manifest {
                            if let Some(dangling) =
                                until.and_then(|_| ledger.tags.dangling_since(target))
                            {
                                target_entry.recorded = Some(dangling);
                            }
                            Self::add_index_summary(
                                &ledger,
                                store,
                                &image.manifest,
                                target,
                                &mut target_entry,
                                options,
                            )
                            .map_err(|error| {
                                Rejected::internal(format!("read image index summary: {error}"))
                            })?;
                        }
                        if target == image.manifest
                            && image.metadata.reference == self.image.reference
                        {
                            images[0] = target_entry;
                        } else {
                            images.push(target_entry);
                        }
                    }
                } else if image.metadata.reference == self.image.reference {
                    images[0] = entry;
                } else {
                    images.push(entry);
                }
            }
            for manifest in ledger.tags.removed_platforms() {
                let mut targets = tags_by_manifest.remove(manifest).unwrap_or_default();
                for (name, _) in ledger.tags.digest_records(manifest) {
                    let (_, target) = name.rsplit_once('@').expect("validated registry digest");
                    targets.entry(target).or_default().digests.push(name);
                }
                for (target, names) in targets {
                    let mut entry = image_summary::Entry {
                        info: json!({
                            "Id":target, "RepoTags":names.tags, "RepoDigests":names.digests,
                            "Size":0, "Containers":0, "Manifests":[]
                        }),
                        recorded: ledger.tags.dangling_since(target),
                        ..Default::default()
                    };
                    if target == manifest {
                        let removed = ledger
                            .tags
                            .removed_platform(manifest)
                            .expect("removed platform");
                        let mut summary = Self::unavailable_manifest(manifest);
                        summary["Descriptor"] = json!({
                            "digest":manifest, "mediaType":removed.media_type, "size":removed.size
                        });
                        entry.info["Manifests"] = json!([summary]);
                    } else {
                        Self::add_index_summary(
                            &ledger, store, manifest, target, &mut entry, options,
                        )
                        .map_err(|error| {
                            Rejected::internal(format!("read image index summary: {error:#}"))
                        })?;
                    }
                    images.push(entry);
                }
            }
        }
        let anchor_times = |names: &[String]| -> Result<Vec<_>, Rejected> {
            names
                .iter()
                .filter_map(|name| {
                    Self::image_anchor_time(&ledger, store.as_deref(), &images, name).transpose()
                })
                .collect()
        };
        let before = anchor_times(before)?.into_iter().min();
        let since = anchor_times(since)?.into_iter().max();
        if before.is_some() || since.is_some() {
            images.retain(|entry| {
                Self::image_timestamp(&entry.info["Created"]).is_some_and(|created| {
                    before.is_none_or(|limit| created < limit)
                        && since.is_none_or(|limit| created > limit)
                })
            });
        }
        let mut summaries = Vec::with_capacity(images.len());
        for mut entry in images {
            let image = &mut entry.info;
            if let Some(cutoff) = until {
                let named_digests = image["RepoDigests"]
                    .as_array()
                    .expect("image digests")
                    .iter()
                    .any(|name| {
                        name.as_str()
                            .is_some_and(|name| ledger.tags.digest_record(name).is_some())
                    });
                let tags = image["RepoTags"].as_array_mut().expect("image aliases");
                if tags.is_empty() && !named_digests {
                    if entry.recorded.is_none_or(|created| created >= cutoff) {
                        continue;
                    }
                } else {
                    tags.retain(|tag| {
                        tag.as_str()
                            .and_then(|name| ledger.tags.recorded_by(name))
                            .is_some_and(|created| created < cutoff)
                    });
                    let any_tags = !tags.is_empty();
                    let digests = image["RepoDigests"].as_array_mut().expect("image digests");
                    if named_digests {
                        digests.retain(|name| {
                            name.as_str()
                                .and_then(|name| ledger.tags.digest_record(name))
                                .is_some_and(|record| record.created < cutoff)
                        });
                    }
                    if !any_tags && !(named_digests && !digests.is_empty()) {
                        continue;
                    }
                }
            }
            Self::finish_image_summary(image);
            if options.modern && image["Descriptor"].is_null() {
                let manifest = image["Manifests"][0]["ID"].as_str().unwrap_or_else(|| {
                    self.image
                        .reference
                        .rsplit_once('@')
                        .expect("immutable boot image")
                        .1
                });
                let containers = Self::image_containers(&ledger, manifest);
                image["Containers"] = json!(containers.len());
                if options.manifests && image["Manifests"][0].is_object() {
                    image["Manifests"][0]["ImageData"]["Containers"] = if containers.is_empty() {
                        Value::Null
                    } else {
                        json!(containers)
                    };
                }
            }
            summaries.push(entry);
        }
        Ok(summaries)
    }

    fn image_containers<'a>(ledger: &'a Ledger, manifest: &str) -> Vec<&'a str> {
        let mut containers: Vec<_> = ledger
            .active
            .iter()
            .filter(|item| item.container.image.manifest == manifest && !item.state().removed)
            .map(|item| item.container.id.as_str())
            .collect();
        containers.sort_unstable();
        containers
    }

    fn unavailable_manifest(digest: &str) -> Value {
        json!({"ID":digest, "Available":false, "Kind":"image", "Size":{"Content":0, "Total":0},
               "ImageData":{"Platform":{"os":"", "architecture":""}, "Containers":null, "Size":{"Unpacked":0}}})
    }

    fn add_index_summary(
        ledger: &Ledger,
        store: &registry::Store,
        selected: &str,
        target: &str,
        entry: &mut image_summary::Entry,
        options: image_summary::Options,
    ) -> anyhow::Result<()> {
        let (descriptor, children) = store.index_descriptors(target, selected)?;
        let mut total = 0;
        let mut containers = BTreeSet::new();
        let mut manifests = Vec::new();
        let mut seen = BTreeSet::new();
        for child in children {
            let digest = child["digest"]
                .as_str()
                .expect("validated child descriptor");
            if !seen.insert(digest.to_owned()) {
                continue;
            }
            let mut summary = if ledger.tags.removed_platform(digest).is_some() {
                Self::unavailable_manifest(digest)
            } else if digest == selected {
                let mut summary = entry.info["Manifests"][0].clone();
                let ids = Self::image_containers(ledger, digest);
                summary["ImageData"]["Containers"] = if ids.is_empty() {
                    Value::Null
                } else {
                    json!(ids)
                };
                containers.extend(ids);
                summary
            } else if let Some(image) =
                store.get_manifest(&format!("{}@{digest}", archive::LOCAL), digest)?
            {
                let mut info = Value::Object(Default::default());
                store.add_image_metadata(
                    &image,
                    &mut info,
                    options.shared_size.then_some(&mut entry.content),
                )?;
                let mut summary = info["Manifests"][0].clone();
                let ids = Self::image_containers(ledger, digest);
                summary["ImageData"]["Containers"] = if ids.is_empty() {
                    Value::Null
                } else {
                    json!(ids)
                };
                containers.extend(ids);
                if options.identity {
                    let origins: Vec<_> = ledger
                        .tags
                        .pull_origins(digest)
                        .map(|repository| json!({"Repository":repository}))
                        .collect();
                    if !origins.is_empty() {
                        summary["ImageData"]["Identity"] = json!({"Pull":origins});
                    }
                }
                summary
            } else {
                Self::unavailable_manifest(digest)
            };
            if child["platform"].is_object() {
                summary["ImageData"]["Platform"] = child["platform"].clone();
            }
            summary["Descriptor"] = child;
            total += summary["Size"]["Total"]
                .as_u64()
                .expect("manifest summary size");
            manifests.push(summary);
        }
        entry.info["Descriptor"] = descriptor;
        entry.info["Size"] = json!(total);
        entry.info["Containers"] = json!(containers.len());
        entry.info["Manifests"] = json!(manifests);
        Ok(())
    }

    fn image_timestamp(value: &Value) -> Option<archive::ImageTimestamp> {
        archive::image_timestamp(value.as_str()?).ok()
    }

    fn image_anchor_time(
        ledger: &Ledger,
        store: Option<&registry::Store>,
        images: &[image_summary::Entry],
        name: &str,
    ) -> Result<Option<archive::ImageTimestamp>, Rejected> {
        let reference = ledger.tags.resolve(name);
        if let Some(image) = images.iter().map(|entry| &entry.info).find(|image| {
            image["RepoDigests"]
                .as_array()
                .is_some_and(|digests| digests.iter().any(|digest| digest == reference))
        }) {
            return Ok(Self::image_timestamp(&image["Created"]));
        }
        if let Some(store) = store {
            let image = if let Some(prefix) = image::id_prefix(reference) {
                Self::image_by_id(store, ledger, prefix)?
            } else if reference.contains('@') {
                Self::staged_image(store, ledger, reference).ok().flatten()
            } else {
                None
            };
            if let Some(image) = image {
                let config = store.image_config(&image).map_err(|error| {
                    Rejected::internal(format!("read image creation time: {error}"))
                })?;
                return Ok(Self::image_timestamp(&config["created"]));
            }
        } else if let Some(prefix) = image::id_prefix(reference) {
            // A boot-only profile has no image store to resolve the boot ID.
            if let Some(image) = images.iter().map(|entry| &entry.info).find(|image| {
                image["Id"]
                    .as_str()
                    .and_then(|id| id.strip_prefix("sha256:"))
                    .is_some_and(|id| id.starts_with(prefix))
            }) {
                return Ok(Self::image_timestamp(&image["Created"]));
            }
        }
        Err(Rejected(404, format!("No such image: {name}")))
    }

    fn finish_image_summary(image: &mut Value) {
        image["Created"] = json!(
            Self::image_timestamp(&image["Created"])
                .unwrap_or_default()
                .0
        );
        let labels = image["Config"]["Labels"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        image["Labels"] = Value::Object(labels);
    }

    fn tag_image(&self, source: &str, repository: &str, tag: &str) -> Result<(), Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.poisoned || ledger.closing {
            return Err(Rejected(409, "native OCI state is unresolved".into()));
        }
        let reference = ledger.tags.resolve(source);
        let target = if self.boot_reference(reference) {
            self.image.reference.clone()
        } else {
            let store = self
                .image_store(&ledger)
                .map_err(|_| Rejected(404, "image is not staged".into()))?;
            Self::operation_image(&store, &ledger, reference)?
                .metadata
                .reference
        };
        let mut tags = ledger.tags.clone();
        tags.insert(repository, tag, target)?;
        self.publish_tags(&mut ledger, tags)
    }

    fn push_image(&self, repository: &str, tag: &str) -> Result<Value, Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(409, "native image store is unresolved".into()));
        }
        let reference = format!("{repository}:{tag}");
        let store = self.image_store(&ledger)?;
        let tagged = store
            .tagged(&reference)
            .map_err(|error| Rejected::bad(error.to_string()))?;
        let missing = || Rejected(404, "image is not staged".into());
        let image = store
            .get(ledger.tags.resolve(&reference))
            .map_err(|_| missing())?
            .filter(|image| ledger.tags.removed_platform(&image.manifest).is_none())
            .ok_or_else(missing)?;
        let mut tags = ledger.tags.clone();
        let published = format!("{}@{}", tagged.name, image.manifest);
        tags.insert(&tagged.name, tagged.tag, published.clone())?;
        let size = store
            .publish_owned_tag(&tagged, &image)
            .map_err(|error| Rejected::internal(format!("{error:#}")))?;
        self.publish_tags(&mut ledger, tags)?;
        ledger
            .registry_images
            .insert(published, image.metadata.config_digest);
        Ok(json!({"aux":{"Tag":tag,"Digest":image.manifest,"Size":size}}))
    }

    fn authenticate_registry(
        &self,
        credentials: &registry_auth::Credentials,
    ) -> Result<String, Rejected> {
        let ledger = self.ledger.lock().unwrap();
        if ledger.poisoned || ledger.closing {
            return Err(Rejected(409, "native image store is unresolved".into()));
        }
        let store = self.image_store(&ledger)?;
        drop(ledger);
        store.authenticate(credentials)
    }

    fn inspect_distribution(
        &self,
        reference: &str,
        credentials: Option<&registry_auth::Credentials>,
    ) -> Result<Value, Rejected> {
        let ledger = self.ledger.lock().unwrap();
        if ledger.poisoned || ledger.closing {
            return Err(Rejected(409, "native image store is unresolved".into()));
        }
        let store = self.image_store(&ledger)?;
        drop(ledger);
        store.inspect_distribution(reference, credentials.filter(|value| !value.is_anonymous()))
    }

    fn pull_image(
        &self,
        reference: &str,
        platform: LinuxPlatform,
        credentials: Option<&registry_auth::Credentials>,
        cancelled: impl Fn() -> bool + Sync,
    ) -> Result<Value, Rejected> {
        let connected = || {
            if cancelled() {
                Err(Rejected(409, "native image pull disconnected".into()))
            } else {
                Ok(())
            }
        };
        connected()?;
        let ledger = self.ledger.lock().unwrap();
        let owned = Self::owned_registry(&ledger).is_some_and(|address| {
            reference
                .split_once('/')
                .is_some_and(|(authority, _)| authority == address.to_string())
        });
        if ledger.poisoned || ledger.closing {
            return Err(Rejected(409, "native image store is unresolved".into()));
        }
        let credentials = credentials.filter(|value| !value.is_anonymous());
        if self.boot_reference(reference) {
            if platform != LinuxPlatform::Arm64 {
                return Err(Rejected::bad(
                    "boot image does not match the specified platform linux/amd64",
                ));
            }
            if credentials.is_some() {
                return Err(Rejected::bad(
                    "registry credentials require an allowlisted local origin",
                ));
            }
            return Ok(json!({"status":"Image is already staged","id":reference}));
        }
        let mut store = self.image_store(&ledger)?;
        if platform == LinuxPlatform::Amd64 && !store.qemu_x86_64 {
            return Err(Rejected::bad(
                "unsupported linux/amd64 platform, this guest lacks QEMU",
            ));
        }
        let tagged = if reference.contains('@') {
            store
                .validate_reference(reference)
                .map_err(|error| Rejected::bad(error.to_string()))?;
            None
        } else {
            Some(
                store
                    .tagged(reference)
                    .map_err(|error| Rejected::bad(error.to_string()))?,
            )
        };
        if let Some(reference) = &tagged {
            ledger.tags.check_tag(&reference.name, reference.tag)?;
        }
        self.image_preparations.fetch_add(1, Ordering::AcqRel);
        let _pin = ImagePreparation(self);
        drop(ledger);
        let (image, verified_pull) = match &tagged {
            Some(reference) => store
                .prepare_tagged(reference, platform, credentials)
                .map(|image| (image, true)),
            None => store.prepare(
                reference,
                platform,
                credentials,
                self.build_client
                    .as_ref()
                    .and_then(|client| client.gateway.as_ref())
                    .map(|gateway| gateway.seed.as_path()),
            ),
        }
        .map_err(|error| {
            if error
                .downcast_ref::<registry_auth::Unauthorized>()
                .is_some()
            {
                Rejected(401, "registry authentication failed".into())
            } else {
                Rejected::internal(format!("{error:#}"))
            }
        })?;
        connected()?;
        let plan = if self.layer_store
            && image.metadata.config_digest != self.image.config_digest
            && !store
                .installed(&image)
                .map_err(|e| Rejected::internal(e.to_string()))?
        {
            Some(
                store
                    .layer_plan(&image)
                    .map_err(|e| Rejected::internal(e.to_string()))?,
            )
        } else {
            None
        };
        drop(store);
        let mut layered = plan
            .as_ref()
            .map(|plan| self.install_layer_plan(plan, &cancelled));
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(409, "native state is unresolved".into()));
        }
        let mut store = self.image_store(&ledger)?;
        if let Some(error) = layered
            .as_ref()
            .and_then(|result| result.as_ref().err())
            .filter(|error| {
                !owned
                    && self.image_preparations.load(Ordering::Acquire) == 1
                    && image_capacity(error)
            })
        {
            connected()?;
            let active = ledger
                .active
                .iter()
                .filter_map(|item| item.container.spec["image_digest"].as_str())
                .collect();
            let mut peer = self.scoped_peer()?;
            store
                .evict_idle_guest_roots(&mut peer, &active, error)
                .map_err(Rejected::guest)?;
            drop(peer);
            drop(store);
            drop(ledger);
            layered = Some(
                self.install_layer_plan(plan.as_ref().expect("layered preparation"), &cancelled),
            );
            ledger = self.ledger.lock().unwrap();
            if ledger.closing || ledger.poisoned {
                return Err(Rejected(409, "native state is unresolved".into()));
            }
            store = self.image_store(&ledger)?;
        }
        if let Some(plan) = plan
            .as_ref()
            .filter(|_| layered.as_ref().is_some_and(Result::is_ok))
        {
            store.record_layer(plan);
        }
        // A running service can own a pooled channel and keeps its guest root.
        // A scoped channel can install new images without disturbing either.
        let active = ledger
            .active
            .iter()
            .filter_map(|item| item.container.spec["image_digest"].as_str())
            .collect();
        let install = if let Some(result) = layered {
            result.map_err(Rejected::guest)
        } else if image.metadata.config_digest == self.image.config_digest {
            // The verified image config includes the rootfs diff IDs. A
            // registry alias of the boot image shares the resident root.
            Ok(())
        } else {
            self.scoped_peer().and_then(|mut peer| {
                let install = store.ensure_guest(&mut peer, &image);
                if let Some(error) = install
                    .as_ref()
                    .err()
                    .filter(|e| !owned && image_capacity(e))
                {
                    drop(peer);
                    let mut peer = self.scoped_peer()?;
                    store
                        .evict_idle_guest_roots(&mut peer, &active, error)
                        .map_err(Rejected::guest)?;
                    return store
                        .ensure_guest(&mut peer, &image)
                        .map_err(Rejected::guest);
                }
                install.map_err(Rejected::guest)
            })
        };
        if matches!(&install, Err(Rejected(INSUFFICIENT_STORAGE, _))) {
            // ENOSPC confirms the guest did not publish the image. A lost
            // response can have a different outcome, so keep it reconcilable.
            store.rollback_full_pull(&image).map_err(|error| {
                Rejected::internal(format!("cannot roll back a full registry pull: {error:#}"))
            })?;
        } else if owned {
            ledger.registry_images.insert(
                image.metadata.reference.clone(),
                image.metadata.config_digest.clone(),
            );
        }
        install?;
        connected()?;
        let mut tags = ledger.tags.clone();
        tags.retain_stored_manifests(store.root());
        let record_changed = if let Some(reference) = tagged {
            tags.insert_pull(
                &reference.name,
                reference.tag,
                image.metadata.reference.clone(),
                image.source_index.clone(),
            )?;
            true
        } else {
            tags.record_digest(&image.metadata.reference, &image.manifest)?
        };
        let origin_changed =
            verified_pull && tags.record_pull_origin(&image.manifest, &image.metadata.reference);
        let restored = tags.restore_platform(&image.manifest);
        if record_changed || origin_changed || restored {
            if let Err(error) = self.publish_tags(&mut ledger, tags) {
                ledger.poisoned = true;
                return Err(error);
            }
        }
        Ok(json!({"status":"Image is staged","id":reference}))
    }

    fn load_archive(
        &self,
        file: &fs::File,
        platforms: &[archive::Platform],
    ) -> Result<Vec<u8>, Rejected> {
        let _import = timing::Span::new("", 0, "docker_load");
        let detail = timing::Detail::new("docker_load");
        let request_profile =
            conjet_launch_service::startup_profile::Span::new("import_request", "", false);
        let wait =
            conjet_launch_service::startup_profile::Span::new("import_ledger_wait", "", false);
        let mut ledger = self.ledger.lock().unwrap();
        wait.success(0);
        // Archive import publishes host content and tags under the ledger lock.
        // Existing containers retain their immutable image config and guest root.
        if ledger.poisoned || ledger.closing {
            return Err(Rejected(409, "native OCI state is unresolved".into()));
        }
        let mut store = self.image_store(&ledger)?;
        let decompressed = archive::decompress(file, store.root()).map_err(|error| {
            Rejected::bad(format!("cannot decompress Docker archive: {error:#}"))
        })?;
        let archives = archive::read(
            decompressed.as_ref().unwrap_or(file),
            store.archive_layer_limit(),
            platforms,
        )
        .map_err(|error| Rejected::bad(format!("{error:#}")))?;
        archive::require_platforms(&archives, platforms)
            .map_err(|error| Rejected::bad(format!("{error:#}")))?;
        let mut tags = ledger.tags.clone();
        let mut response = Vec::new();
        let mut tagged = BTreeSet::new();
        for archive in &archives {
            tags.restore_platform(&archive.manifest);
            let reference = archive.reference();
            for name in &archive.tags {
                let (repo, tag) = name
                    .rsplit_once(':')
                    .ok_or_else(|| Rejected::bad("untagged Docker archive name"))?;
                tags.insert(repo, tag, reference.clone())?;
                serde_json::to_writer(
                    &mut response,
                    &json!({"stream":format!("Loaded image: {name}\n")}),
                )
                .map_err(|_| Rejected::internal("cannot report loaded Docker tag"))?;
                response.push(b'\n');
            }
            if archive.tags.is_empty() {
                if tags.is_retained_leaf(archive.target()) {
                    tags.record_untagged(&reference);
                }
                let label = if !archive.indexes.is_empty() {
                    tags.record_untagged(&reference);
                    "Loaded image ID"
                } else {
                    "Loaded image"
                };
                serde_json::to_writer(
                    &mut response,
                    &json!({"stream":format!("{label}: {}\n", archive.target())}),
                )
                .map_err(|_| Rejected::internal("cannot report loaded Docker image"))?;
                response.push(b'\n');
            } else {
                tagged.insert(archive.manifest.clone());
            }
        }
        self.retire_build_archives(&mut ledger, &mut store)?;
        let imported = store
            .import(archives)
            .map_err(|error| Rejected::bad(format!("{error:#}")))?;
        if let Err(error) = self.publish_tags(&mut ledger, tags) {
            // The tag file rename may have happened before a failed sync.
            // Keep the content so either version still resolves.
            ledger.poisoned = true;
            return Err(error);
        }
        if ledger
            .active
            .iter()
            .any(|item| item.container.buildkit_worker)
        {
            ledger.transient_build_archives.extend(
                imported
                    .into_iter()
                    .filter(|manifest| tagged.contains(manifest))
                    .map(|manifest| format!("{}@{manifest}", archive::LOCAL)),
            );
        }
        request_profile.success(0);
        detail.success();
        Ok(response)
    }

    fn retire_build_archives(
        &self,
        ledger: &mut Ledger,
        store: &mut registry::Store,
    ) -> Result<(), Rejected> {
        // A tag can be removed while a workload still references the export.
        // Revisit those archives before a later load reserves host capacity.
        let untagged: Vec<_> = ledger
            .transient_build_archives
            .iter()
            .filter(|image| !ledger.tags.references_manifest(image))
            .cloned()
            .collect();
        for reference in untagged {
            self.retire_build_archive(ledger, store, &reference)?;
        }
        Ok(())
    }

    fn retire_build_archive(
        &self,
        ledger: &mut Ledger,
        store: &mut registry::Store,
        reference: &str,
    ) -> Result<Option<String>, Rejected> {
        let image = store
            .get(reference)
            .map_err(|error| Rejected::internal(error.to_string()))?
            .ok_or_else(|| Rejected::internal("tracked build archive is missing"))?;
        for (_, target) in ledger.tags.entries() {
            if store
                .uses_manifest(target, &image.manifest)
                .map_err(|error| {
                    Rejected::internal(format!("resolve tracked archive ownership: {error:#}"))
                })?
            {
                return Ok(None);
            }
        }
        if ledger
            .active
            .iter()
            .any(|item| item.container.spec["image_digest"] == image.metadata.config_digest)
        {
            return Ok(None);
        }
        let config = image.metadata.config_digest.clone();
        let mut peer = self.scoped_peer()?;
        store
            .remove(&mut peer, image)
            .map_err(|error| Rejected::internal(format!("{error:#}")))?;
        ledger.transient_build_archives.remove(reference);
        Ok(Some(config))
    }

    fn archived_image(
        &self,
        store: &registry::Store,
        ledger: &Ledger,
        name: &str,
        platforms: &[archive::Platform],
    ) -> Result<(String, String), Rejected> {
        let reference = ledger.tags.resolve(name);
        if self.boot_reference(reference) {
            let manifest = store
                .manifest_for_reference(&self.image.reference)
                .map_err(|error| Rejected::internal(format!("read boot manifest: {error:#}")))?;
            return Ok((self.image.reference.clone(), manifest.into_owned()));
        }
        // The visible tag can point at either materialized child of a
        // verified index. Match explicit platform requests just like create.
        let image = match platforms {
            [requested] => {
                let platform = LinuxPlatform::parse(&requested.to_string())?;
                Self::resolve_create_image(store, ledger, name, false, Some(platform))?
                    .filter(|image| ledger.tags.removed_platform(&image.manifest).is_none())
                    .ok_or_else(|| Rejected(404, "image is not staged".into()))?
            }
            _ => Self::operation_image(store, ledger, reference)?,
        };
        Ok((image.metadata.reference, image.manifest))
    }

    fn check_archive_platform(
        store: &registry::Store,
        manifest: &str,
        name: &str,
        platforms: &[archive::Platform],
    ) -> Result<(), Rejected> {
        if !archive::matches_platform(store.root(), manifest, platforms)
            .map_err(|error| Rejected::internal(format!("read image platform: {error:#}")))?
        {
            return Err(Rejected(
                404,
                format!(
                    "image with reference {name} was found but does not provide the specified platform ({})",
                    archive::platform_list(platforms)
                ),
            ));
        }
        Ok(())
    }

    fn image_history(
        &self,
        name: &str,
        platforms: &[archive::Platform],
        modern: bool,
    ) -> Result<Value, Rejected> {
        let ledger = self.ledger.lock().unwrap();
        let store = self.image_store(&ledger)?;
        let (canonical, manifest) = self.archived_image(&store, &ledger, name, platforms)?;
        Self::check_archive_platform(&store, &manifest, name, platforms)?;
        let target = canonical
            .rsplit_once('@')
            .expect("immutable image reference")
            .1;
        let tags = ledger
            .tags
            .names_for_digest(target)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        archive::history(store.root(), target, &manifest, &tags, modern)
            .map_err(|error| Rejected::internal(format!("image history unavailable: {error:#}")))
    }

    fn save_archives(
        &self,
        names: &[String],
        platforms: &[archive::Platform],
    ) -> Result<fs::File, Rejected> {
        let ledger = self.ledger.lock().unwrap();
        let store = self.image_store(&ledger)?;
        let mut targets = BTreeMap::<(String, String), BTreeSet<String>>::new();
        for name in names {
            let reference = ledger.tags.resolve(name);
            let (canonical, manifest) = self.archived_image(&store, &ledger, name, platforms)?;
            Self::check_archive_platform(&store, &manifest, name, platforms)?;
            let target = if platforms.len() == 1 {
                manifest.clone()
            } else {
                canonical
                    .rsplit_once('@')
                    .expect("immutable image reference")
                    .1
                    .to_owned()
            };
            let tags = targets.entry((target, manifest)).or_default();
            if name != reference {
                tags.insert(image::Tags::key(name).into_owned());
            }
        }
        archive::export(&store, targets)
            .map_err(|error| Rejected(404, format!("image archive source unavailable: {error:#}")))
    }

    fn prune_images(&self, mut filters: BTreeMap<String, Vec<String>>) -> Result<Value, Rejected> {
        let dangling = match filters.remove("dangling").as_deref() {
            None => true,
            Some([value]) if matches!(value.as_str(), "true" | "1") => true,
            Some([value]) if matches!(value.as_str(), "false" | "0") => false,
            _ => return Err(Rejected::bad("invalid dangling image prune filter")),
        };
        let required = filters.remove("label").unwrap_or_default();
        let excluded = filters.remove("label!").unwrap_or_default();
        let until = match filters.remove("until").as_deref() {
            None => None,
            Some([value]) => Some(
                value
                    .parse()
                    .or_else(|_| archive::image_time(value))
                    .map_err(|_| Rejected::bad("expected an image prune timestamp"))?,
            ),
            _ => return Err(Rejected::bad("invalid until image prune filter")),
        };
        if !filters.is_empty() {
            return Err(Rejected::bad("unsupported image prune filter"));
        }

        let mut ledger = self.ledger.lock().unwrap();
        if self.image_preparations.load(Ordering::Acquire) != 0 {
            return Err(Rejected(409, "image preparation pins are active".into()));
        }
        if ledger.poisoned || ledger.closing {
            return Err(Rejected(409, "native OCI state is unresolved".into()));
        }
        let mut store = self.image_store(&ledger)?;
        store
            .prune_guest_content(&mut self.scoped_peer()?)
            .map_err(Rejected::guest)?;
        let failed = |error| Rejected::internal(format!("cannot prune images: {error:#}"));
        let mut aliases = BTreeMap::<String, Vec<String>>::new();
        for (tag, reference) in ledger.tags.entries() {
            if !self.boot_reference(reference) {
                if let Some(image) = store.get(reference).map_err(failed)? {
                    aliases
                        .entry(image.manifest)
                        .or_default()
                        .push(tag.to_owned());
                }
            }
        }
        let mut candidates = Vec::new();
        for image in store.list(&ledger.registry_images).map_err(failed)? {
            if image.metadata.config_digest == self.image.config_digest
                || ledger
                    .active
                    .iter()
                    .any(|item| item.container.spec["image_digest"] == image.metadata.config_digest)
            {
                continue;
            }
            let tags = aliases.remove(&image.manifest).unwrap_or_default();
            if dangling
                && (!tags.is_empty()
                    || ledger.tags.digest_records(&image.manifest).next().is_some())
            {
                continue;
            }
            if !required.is_empty() || !excluded.is_empty() || until.is_some() {
                let config = store.image_config(&image).map_err(failed)?;
                let labels = &config["config"]["Labels"];
                if !discovery::labels_match(&required, labels)
                    || excluded
                        .iter()
                        .any(|key| discovery::labels_match(std::slice::from_ref(key), labels))
                {
                    continue;
                }
                if let (Some(until), Some(created)) = (until, config["created"].as_str()) {
                    if archive::image_time(created).map_err(failed)? >= until {
                        continue;
                    }
                }
            }
            candidates.push((image, tags));
        }

        let mut deleted = Vec::new();
        let mut bytes = 0u64;
        for (image, names) in candidates {
            if !names.is_empty() || ledger.tags.digest_records(&image.manifest).next().is_some() {
                let mut tags = ledger.tags.clone();
                for name in names {
                    tags.remove(&name);
                    deleted.push(json!({"Untagged": name}));
                }
                deleted.extend(
                    tags.digest_records(&image.manifest)
                        .map(|(name, _)| json!({"Untagged":name})),
                );
                tags.remove_manifest_digests(&image.manifest);
                self.publish_tags(&mut ledger, tags)?;
            }
            let target = image.metadata.reference.clone();
            let manifest = image.manifest.clone();
            let had_origin = ledger.tags.pull_origins(&manifest).next().is_some();
            bytes += self.with_guest(|peer| store.remove(peer, image))?;
            if had_origin {
                let tags = ledger.tags.clone();
                self.publish_tags(&mut ledger, tags)?;
            }
            ledger.registry_images.remove(&target);
            ledger.transient_build_archives.remove(&target);
            deleted.push(json!({"Deleted": manifest}));
        }
        Ok(json!({
            "ImagesDeleted": (!deleted.is_empty()).then_some(deleted),
            "SpaceReclaimed": bytes,
        }))
    }

    fn remove_image_platforms(
        &self,
        name: &str,
        platforms: &[archive::Platform],
    ) -> Result<Value, Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        if ledger.poisoned || ledger.closing {
            return Err(Rejected(409, "native OCI state is unresolved".into()));
        }
        let mut store = self.image_store(&ledger)?;
        let reference = ledger.tags.resolve(name);
        let (target, selected, unnamed) = match Self::operation_image(&store, &ledger, reference) {
            Ok(image) => {
                let target = image.target().to_owned();
                let unnamed = ledger.tags.names_for_digest(&target).next().is_none()
                    && Self::image_digest_names(&ledger, &target).next().is_none();
                (target, image.manifest, unnamed)
            }
            Err(Rejected(404, message)) if message == "image is not staged" => {
                let (target, selected) = Self::removed_image_target(&ledger, &store, reference)?
                    .ok_or_else(|| Rejected(404, format!("No such image: {name}")))?;
                (target, selected, false)
            }
            Err(error) => return Err(error),
        };
        let failed = |error| Rejected::internal(format!("resolve image platform: {error:#}"));
        let candidates = if target == selected {
            vec![selected]
        } else {
            store
                .index_descriptors(&target, &selected)
                .map_err(failed)?
                .1
                .iter()
                .filter_map(|descriptor| descriptor["digest"].as_str().map(str::to_owned))
                .collect()
        };
        let boot = store
            .manifest_for_reference(&self.image.reference)
            .map_err(failed)?;
        let mut deleted = Vec::new();
        for platform in platforms {
            let selection = std::slice::from_ref(platform);
            let mut matched = None;
            for manifest in &candidates {
                if ledger.tags.removed_platform(manifest).is_some() {
                    continue;
                }
                let reference = format!("{}@{manifest}", archive::LOCAL);
                let Some(image) = store.get_manifest(&reference, manifest).map_err(failed)? else {
                    continue;
                };
                if archive::matches_platform(store.root(), manifest, selection).map_err(failed)? {
                    matched = Some(image);
                    break;
                }
            }
            let image = matched.ok_or_else(|| Rejected(404, format!(
                "image with reference {name} was found but does not provide the specified platform ({})",
                archive::platform_list(selection)
            )))?;
            let manifest = image.manifest.clone();
            if manifest == boot {
                return Err(Rejected(409, "image is referenced by the boot".into()));
            }
            let data =
                super::oci_stage::blob(store.root(), &manifest, super::oci_stage::METADATA_LIMIT)
                    .map_err(failed)?;
            let media_type = super::oci_stage::parse_manifest(&data)
                .map_err(failed)?
                .media_type
                .unwrap_or_else(|| public_registry::DOCKER_MANIFEST.to_owned());
            let mut tags = ledger.tags.clone();
            if unnamed {
                tags.record_untagged(&format!("{}@{target}", archive::LOCAL));
            }
            tags.mark_platform_removed(
                &manifest,
                image::RemovedPlatform {
                    media_type,
                    size: data.len(),
                },
            )?;
            // Persist logical withdrawal before releasing cached content. A
            // restart can finish reclamation or restore a pinned container.
            if let Err(error) = self.publish_tags(&mut ledger, tags) {
                ledger.poisoned = true;
                return Err(error);
            }
            if !Self::container_uses_manifest(&ledger, &manifest) {
                self.remove_image_leaf(&mut ledger, &mut store, image)?;
            }
            deleted.push(json!({"Deleted":manifest}));
        }
        Ok(json!(deleted))
    }

    fn remove_image(&self, reference: &str, force: bool, prune: bool) -> Result<Value, Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        if self.image_preparations.load(Ordering::Acquire) != 0 {
            return Err(Rejected(409, "image preparation pins are active".into()));
        }
        if ledger.poisoned || ledger.closing {
            return Err(Rejected(409, "native OCI state is unresolved".into()));
        }
        let reference_target = ledger.tags.resolve(reference).to_owned();
        let mut tags = ledger.tags.clone();
        if let Some(tag) = tags.remove(reference) {
            let (_, target) = reference_target
                .rsplit_once('@')
                .expect("immutable image tag");
            let committed = ledger.tags.parent(target).is_some();
            if (force || committed) && !self.boot_reference(&reference_target) {
                let has_other_name = tags.references_manifest(&reference_target)
                    || tags
                        .digest_references()
                        .chain(ledger.registry_images.keys().map(String::as_str))
                        .any(|name| {
                            name.rsplit_once('@')
                                .is_some_and(|(_, digest)| digest == target)
                        });
                if !has_other_name {
                    if !Self::container_uses_image_target(&ledger, target) {
                        let id = image::id_prefix(target).expect("validated image digest");
                        return self.remove_image_by_id(&mut ledger, id, force, prune);
                    }
                    if !force {
                        return Err(Rejected(409, "image is referenced by a container".into()));
                    }
                }
            }
            let mut response = vec![json!({"Untagged":tag})];
            self.publish_tags(&mut ledger, tags)?;
            if ledger.transient_build_archives.contains(&reference_target)
                && !ledger.tags.references_manifest(&reference_target)
            {
                let mut store = self.image_store(&ledger)?;
                if let Some(config) =
                    self.retire_build_archive(&mut ledger, &mut store, &reference_target)?
                {
                    response.push(json!({"Deleted":config}));
                }
            }
            return Ok(json!(response));
        }
        if self.boot_reference(reference) {
            return Err(Rejected(409, "image is referenced by the boot".into()));
        }
        if let Some(prefix) = image::id_prefix(reference) {
            return self.remove_image_by_id(&mut ledger, prefix, force, prune);
        }
        let mut registered = ledger
            .registry_images
            .iter()
            .filter(|(name, config)| reference == name.as_str() || reference == config.as_str());
        let owned = registered.next().map(|(name, _)| name.clone());
        if registered.next().is_some() {
            return Err(Rejected(
                409,
                "image config belongs to several registry references".into(),
            ));
        }
        // A removed local tag is not a request to resolve a registry pull.
        if owned.is_none() && !reference.contains('@') {
            return Err(Rejected(404, "image is not staged".into()));
        }
        let mut store = self.image_store(&ledger)?;
        let requested = owned.as_deref().unwrap_or(reference);
        let canonical = store.canonical_reference(requested).ok();
        let registry_name = canonical
            .as_deref()
            .filter(|name| ledger.tags.digest_record(name).is_some())
            .unwrap_or(requested);
        let recorded = ledger.tags.digest_record(registry_name).is_some();
        if let Some((target, _)) = Self::removed_image_target(&ledger, &store, registry_name)? {
            let registry_name = registry_name.to_owned();
            drop(store);
            if force && (recorded || owned.is_some()) {
                return self.force_remove_registry_digest(
                    &mut ledger,
                    &registry_name,
                    &target,
                    prune,
                );
            }
            if recorded || owned.is_some() {
                tags.remove_digest(&registry_name);
                tags.record_untagged(&format!("{}@{target}", archive::LOCAL));
                self.publish_tags(&mut ledger, tags)?;
                ledger.registry_images.remove(&registry_name);
                return Ok(json!([{"Untagged":reference}]));
            }
            let id = image::id_prefix(&target).expect("validated image digest");
            return self.remove_image_by_id(&mut ledger, id, force, prune);
        }
        let image = Self::staged_image(&store, &ledger, registry_name)
            .map_err(|error| Rejected::bad(error.to_string()))?
            .ok_or_else(|| Rejected(404, "image is not staged".into()))?;
        if force && (recorded || owned.is_some()) {
            drop(store);
            return self.force_remove_registry_digest(
                &mut ledger,
                registry_name,
                image.target(),
                prune,
            );
        }
        let uses_manifest = |name| {
            store
                .uses_manifest(name, &image.manifest)
                .map_err(|error| Rejected::internal(format!("resolve image ownership: {error:#}")))
        };
        let mut protected = uses_manifest(&self.image.reference)?;
        for (_, name) in ledger.tags.entries() {
            if uses_manifest(name)? {
                if !recorded {
                    return Err(Rejected(409, "image has local tags".into()));
                }
                protected = true;
                break;
            }
        }
        protected |= ledger
            .tags
            .digest_records(&image.manifest)
            .any(|(name, _)| name != registry_name);
        for alias in ledger.registry_images.keys() {
            if alias != registry_name && uses_manifest(alias)? {
                protected = true;
                break;
            }
        }
        if protected {
            if recorded {
                tags.remove_digest(registry_name);
                self.publish_tags(&mut ledger, tags)?;
                ledger.registry_images.remove(registry_name);
                return Ok(json!([{"Untagged":reference}]));
            }
            let alias = owned.ok_or_else(|| Rejected(409, "image has another owner".into()))?;
            ledger.registry_images.remove(&alias);
            return Ok(json!([{"Untagged":reference}]));
        }
        if ledger
            .active
            .iter()
            .any(|item| item.container.spec["image_digest"] == image.metadata.config_digest)
        {
            return Err(Rejected(409, "image is referenced by a container".into()));
        }
        let config = image.metadata.config_digest.clone();
        let parent = ledger.tags.parent(image.target()).map(str::to_owned);
        let target = image.metadata.reference.clone();
        let had_origin = tags.pull_origins(&image.manifest).next().is_some();
        if owned.is_some() || !ledger.active.is_empty() {
            let mut peer = self.scoped_peer()?;
            store
                .remove(&mut peer, image)
                .map_err(|error| Rejected::internal(format!("{error:#}")))?;
        } else {
            self.with_guest(|peer| store.remove(peer, image))?;
        }
        if let Some(owned) = owned.as_ref() {
            ledger.registry_images.remove(owned);
        }
        if recorded || had_origin {
            if recorded {
                tags.remove_digest(registry_name);
            }
            if let Err(error) = self.publish_tags(&mut ledger, tags) {
                ledger.poisoned = true;
                return Err(error);
            }
        }
        ledger.transient_build_archives.remove(&target);
        drop(store);
        let mut response = vec![json!({"Untagged":reference}), json!({"Deleted":config})];
        if prune {
            self.prune_image_parents(&mut ledger, parent, &mut response);
        }
        Ok(json!(response))
    }

    fn force_remove_registry_digest(
        &self,
        ledger: &mut Ledger,
        reference: &str,
        target: &str,
        prune: bool,
    ) -> Result<Value, Rejected> {
        let (repository, _) = reference.rsplit_once('@').expect("qualified image digest");
        let repository = image::Tags::familiar(repository);
        let aliases: Vec<_> = ledger
            .tags
            .names_for_digest(target)
            .filter(|alias| {
                alias
                    .rsplit_once(':')
                    .is_some_and(|(repo, _)| repo == repository)
            })
            .map(str::to_owned)
            .collect();
        let has_other_name = ledger.tags.names_for_digest(target).count() > aliases.len()
            || ledger
                .tags
                .digest_references()
                .chain(ledger.registry_images.keys().map(String::as_str))
                .any(|name| {
                    name != reference
                        && name
                            .rsplit_once('@')
                            .is_some_and(|(_, digest)| digest == target)
                });
        let container_owned = Self::container_uses_image_target(ledger, target);
        let boot = self
            .image
            .reference
            .rsplit_once('@')
            .is_some_and(|(_, digest)| digest == target);
        if !has_other_name && !container_owned && !boot {
            let id = image::id_prefix(target).expect("validated image digest");
            return self.remove_image_by_id(ledger, id, true, prune);
        }

        let mut tags = ledger.tags.clone();
        let mut removed = vec![json!({"Untagged": reference})];
        for alias in aliases {
            tags.remove(&alias);
            removed.push(json!({"Untagged": alias}));
        }
        tags.remove_digest(reference);
        if container_owned && !has_other_name && !boot {
            tags.record_untagged(&format!("{}@{target}", archive::LOCAL));
            removed.truncate(1);
        }
        if let Err(error) = self.publish_tags(ledger, tags) {
            ledger.poisoned = true;
            return Err(error);
        }
        ledger.registry_images.remove(reference);
        Ok(json!(removed))
    }

    fn container_uses_image_target(ledger: &Ledger, target: &str) -> bool {
        ledger
            .active
            .iter()
            .any(|item| item.container.image.target() == target)
    }

    fn container_uses_manifest(ledger: &Ledger, manifest: &str) -> bool {
        ledger
            .active
            .iter()
            .any(|item| item.container.image.manifest == manifest)
    }

    fn remove_image_by_id(
        &self,
        ledger: &mut Ledger,
        prefix: &str,
        force: bool,
        prune: bool,
    ) -> Result<Value, Rejected> {
        let (mut deleted, parent) = self.remove_image_id(ledger, prefix, force, false)?;
        if prune {
            self.prune_image_parents(ledger, parent, &mut deleted);
        }
        Ok(json!(deleted))
    }

    fn prune_image_parents(
        &self,
        ledger: &mut Ledger,
        mut parent: Option<String>,
        deleted: &mut Vec<Value>,
    ) {
        let mut visited = BTreeSet::new();
        while let Some(target) = parent {
            if !visited.insert(target.clone()) || ledger.tags.retired(&target).is_some() {
                break;
            }
            let prefix = image::id_prefix(&target).expect("validated image parent digest");
            match self.remove_image_id(ledger, prefix, false, true) {
                Ok((records, ancestor)) => {
                    deleted.extend(records);
                    parent = ancestor;
                }
                Err(Rejected(404 | 409, _)) => break,
                Err(error) => {
                    eprintln!("image parent cleanup for {target}: {}", error.1);
                    break;
                }
            }
        }
    }

    fn remove_image_id(
        &self,
        ledger: &mut Ledger,
        prefix: &str,
        force: bool,
        dangling_only: bool,
    ) -> Result<(Vec<Value>, Option<String>), Rejected> {
        let mut store = self.image_store(ledger)?;
        let image = Self::image_by_id(&store, ledger, prefix)?;
        let (target, manifest) = match &image {
            Some(image) => (image.target().to_owned(), image.manifest.clone()),
            None => Self::removed_image_target(ledger, &store, prefix)?
                .ok_or_else(|| Rejected(404, "image is not staged".into()))?,
        };
        let indexed = target != manifest;
        let boot_target = self
            .image
            .reference
            .rsplit_once('@')
            .expect("immutable boot image")
            .1;
        if target == boot_target {
            return Err(Rejected(409, "image is referenced by the boot".into()));
        }
        let mut retained = false;
        for item in ledger
            .active
            .iter()
            .filter(|item| item.container.image.target() == target)
        {
            let state = item.state();
            if matches!(state.status(), "running" | "paused" | "restarting") {
                return Err(Rejected(
                    409,
                    format!(
                        "image is being used by running container {}",
                        item.container.id
                    ),
                ));
            }
            if state.error.is_some() {
                return Err(Rejected(
                    409,
                    "image is referenced by a container with unresolved cleanup".into(),
                ));
            }
            retained = true;
        }
        if retained && !force {
            return Err(Rejected(
                409,
                "image is referenced by a stopped container".into(),
            ));
        }
        let aliases: Vec<_> = ledger
            .tags
            .names_for_digest(&target)
            .map(str::to_owned)
            .collect();
        let registry_names: BTreeSet<_> = Self::image_digest_names(ledger, &target)
            .map(str::to_owned)
            .collect();
        if dangling_only
            && (target.strip_prefix("sha256:") != Some(prefix)
                || !aliases.is_empty()
                || !registry_names.is_empty())
        {
            return Err(Rejected(
                409,
                "ancestor still has an image reference".into(),
            ));
        }
        if !force && aliases.len() + registry_names.len() > 1 {
            return Err(Rejected(
                409,
                "image is referenced in multiple repositories".into(),
            ));
        }

        let parent = ledger.tags.parent(&target).map(str::to_owned);
        if let Some(image) = image {
            if !retained && !self.image_leaf_is_shared(ledger, &store, &target, &manifest)? {
                self.remove_image_leaf(ledger, &mut store, image)?;
            }
        }

        let mut tags = ledger.tags.clone();
        let mut deleted = Vec::new();
        for alias in aliases {
            tags.remove(&alias);
            deleted.push(json!({"Untagged":alias}));
        }
        for name in &registry_names {
            tags.remove_digest(name);
            deleted.push(json!({"Untagged":name}));
        }
        tags.remove_untagged(&target);
        if retained {
            tags.retire(&target, &manifest);
        }
        if let Err(error) = self.publish_tags(ledger, tags) {
            ledger.poisoned = true;
            return Err(error);
        }
        for name in registry_names {
            ledger.registry_images.remove(&name);
        }

        if indexed && !retained {
            store
                .remove_index(&target)
                .map_err(|error| Rejected::internal(format!("remove image index: {error:#}")))?;
        }
        deleted.push(json!({"Deleted":target}));
        Ok((deleted, parent))
    }

    fn image_leaf_is_shared(
        &self,
        ledger: &Ledger,
        store: &registry::Store,
        target: &str,
        manifest: &str,
    ) -> Result<bool, Rejected> {
        let named_targets = Self::named_image_references(ledger)
            .chain(std::iter::once(self.image.reference.as_str()))
            .map(|name| name.rsplit_once('@').expect("immutable image reference").1);
        for other in named_targets
            .chain(ledger.tags.dangling_targets())
            .chain(
                ledger
                    .active
                    .iter()
                    .map(|item| item.container.image.target()),
            )
            .chain(ledger.tags.retired_targets().map(|(target, _)| target))
            .filter(|other| *other != target)
        {
            if other == manifest
                || registry::index_child(store.root(), other)
                    .map_err(|error| {
                        Rejected::internal(format!("resolve shared image content: {error:#}"))
                    })?
                    .is_some_and(|selected| selected == manifest)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn remove_image_leaf(
        &self,
        ledger: &mut Ledger,
        store: &mut registry::Store,
        image: registry::Image,
    ) -> Result<(), Rejected> {
        let physical = format!("{}@{}", archive::LOCAL, image.manifest);
        if ledger.active.is_empty() {
            self.with_guest(|peer| store.remove(peer, image))?;
        } else {
            let mut peer = self.scoped_peer()?;
            store.remove(&mut peer, image).map_err(Rejected::guest)?;
        }
        ledger.transient_build_archives.remove(&physical);
        Ok(())
    }

    fn collect_retired_image(&self, ledger: &mut Ledger, target: &str) {
        let Some(manifest) = ledger.tags.retired(target).map(str::to_owned) else {
            return;
        };
        if Self::container_uses_image_target(ledger, target) {
            return;
        }
        let logged = (|| {
            let mut store = self.image_store(ledger)?;
            let failed = |error| Rejected::internal(format!("{error:#}"));
            let reference = format!("{}@{manifest}", archive::LOCAL);
            if !self.image_leaf_is_shared(ledger, &store, target, &manifest)? {
                if let Some(image) = store.get_manifest(&reference, &manifest).map_err(failed)? {
                    self.remove_image_leaf(ledger, &mut store, image)?;
                }
            }
            if target != manifest
                && registry::index_child(store.root(), target)
                    .map_err(failed)?
                    .is_some()
            {
                store.remove_index(target).map_err(failed)?;
            }
            let mut tags = ledger.tags.clone();
            tags.forget_retired(target);
            self.publish_tags(ledger, tags)
        })();
        if let Err(error) = logged {
            eprintln!("retired image cleanup for {target}: {}", error.1);
        }
    }

    fn collect_removed_platform(&self, ledger: &mut Ledger, manifest: &str) {
        if ledger.tags.removed_platform(manifest).is_none()
            || Self::container_uses_manifest(ledger, manifest)
        {
            return;
        }
        let result = (|| {
            let mut store = self.image_store(ledger)?;
            let reference = format!("{}@{manifest}", archive::LOCAL);
            let image = store
                .get_manifest(&reference, manifest)
                .map_err(|error| Rejected::internal(format!("{error:#}")))?;
            if let Some(image) = image {
                self.remove_image_leaf(ledger, &mut store, image)?;
                self.publish_tags(ledger, ledger.tags.clone())?;
            }
            Ok::<_, Rejected>(())
        })();
        if let Err(error) = result {
            eprintln!("removed platform cleanup for {manifest}: {}", error.1);
        }
    }

    fn event(&self, ledger: &mut Ledger, action: &str, item: &Item, terminal: Option<&Terminal>) {
        self.event_with_attributes(ledger, action, item, terminal, &[]);
    }

    fn event_with_attributes(
        &self,
        ledger: &mut Ledger,
        action: &str,
        item: &Item,
        terminal: Option<&Terminal>,
        extra: &[(&str, &str)],
    ) {
        let mut attributes = json!({"name":item.container.name().as_str(),"image":item.container.config["Image"],"conjet.backend":BACKEND});
        if let Some(labels) = item.container.config["Labels"].as_object() {
            let fields = attributes.as_object_mut().expect("event attributes");
            for (key, value) in labels {
                fields.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        for &(key, value) in extra {
            attributes[key] = json!(value);
        }
        if let Some(terminal) = terminal {
            let state = &terminal.witness;
            attributes["exitCode"] = json!(terminal.code.to_string());
            attributes["conjet.guest_cleanup"] =
                json!(state["cleanup"].as_str().unwrap_or("not_admitted"));
            attributes["conjet.native_handle"] =
                json!(state["handle"]["workload_id"].as_str().unwrap_or(""));
            if let Some(verified) = state["bind_cleanup"].as_str() {
                attributes["conjet.bind_cleanup"] = json!(verified);
            }
            if let Some(sequence) = state["trace_sequence"].as_u64() {
                let trace = json!({
                    "boot_id": state["handle"]["boot_id"],
                    "sequence": sequence,
                    "guest_phase_ns": state["guest_phase_ns"],
                    "h4_ns": state["host_terminal_ns"],
                });
                attributes["conjet.latency_trace"] = json!(trace.to_string());
            }
            for key in ["authenticate", "admit", "terminal", "output"] {
                if let Some(value) = state["adapter_timings_ns"][key].as_u64() {
                    attributes[format!("conjet.timing.{key}")] = json!(value.to_string());
                }
            }
            for (field, key) in [
                ("adapter_wait_calls", "conjet.wait_calls"),
                ("adapter_output_calls", "conjet.output_calls"),
            ] {
                if let Some(value) = state[field].as_u64() {
                    attributes[key] = json!(value.to_string());
                }
            }
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        if ledger.events.len() == 64 {
            ledger.events.pop_front();
            ledger.discarded_events += 1;
        }
        ledger
            .events
            .push_back(json!({"Type":"container","Action":action,
                                      "Actor":{"ID":item.container.id,"Attributes":attributes},
                                      "time":now.as_secs(),"timeNano":now.as_nanos()}));
        self.event_changed.notify_all();
    }

    fn create(
        &self,
        name: Option<&str>,
        config: Value,
        platform: Option<LinuxPlatform>,
        client: &std::os::unix::net::UnixStream,
    ) -> Result<Arc<Item>, Rejected> {
        if name.is_some_and(build_api::private_worker_name) {
            return Err(Rejected::bad("reserved default BuildKit worker name"));
        }
        // An explicit Buildx worker shares the default builder's single slot.
        // Validate the request before evicting any idle worker, and never take
        // the gateway lock while holding the ledger (worker removal needs it).
        if config["HostConfig"]["Privileged"] == true {
            if let Some(gateway) = self
                .build_client
                .as_ref()
                .and_then(|client| client.gateway.as_ref())
            {
                let mounts = volume::requested(&config)?;
                {
                    let ledger = self.ledger.lock().unwrap();
                    let reference = ledger
                        .tags
                        .resolve(config["Image"].as_str().unwrap_or_default());
                    buildkit::requested(name.unwrap_or_default(), &config, reference, &mounts)?;
                }
                gateway.release_idle(self)?;
            }
        }
        self.create_item_cancellable(name, config, None, platform, Some(client))
    }

    fn install_layer_plan(
        &self,
        plan: &registry::LayerPlan,
        cancelled: &(impl Fn() -> bool + Sync),
    ) -> anyhow::Result<()> {
        let mut peer = self
            .scoped_peer()
            .map_err(|Rejected(_, message)| anyhow::anyhow!(message))?;
        let cancellation = peer.cancellation_stream()?;
        let finished = Arc::new((Mutex::new(false), Condvar::new()));
        struct StopWatch(Arc<(Mutex<bool>, Condvar)>);
        impl Drop for StopWatch {
            fn drop(&mut self) {
                *self.0 .0.lock().unwrap() = true;
                self.0 .1.notify_all();
            }
        }
        thread::scope(|scope| {
            let watched = finished.clone();
            scope.spawn(move || {
                let mut done = watched.0.lock().unwrap();
                while !*done {
                    if STOP.load(Ordering::Acquire) || cancelled() {
                        let _ = cancellation.shutdown(std::net::Shutdown::Both);
                        break;
                    }
                    done = watched
                        .1
                        .wait_timeout(done, Duration::from_millis(25))
                        .unwrap()
                        .0;
                }
            });
            let _stop = StopWatch(finished);
            plan.install(&mut peer)
        })?;
        Ok(())
    }

    fn prepare_create_image(
        &self,
        id: &str,
        reference: &str,
        restoring: bool,
        platform: Option<LinuxPlatform>,
        client: Option<&std::os::unix::net::UnixStream>,
    ) -> Result<(MutexGuard<'_, Ledger>, Option<registry::Image>), Rejected> {
        let lock = || {
            let _queue = timing::Span::new(id, 0, "create_ledger_wait");
            self.ledger.lock().unwrap()
        };
        let ledger = lock();
        if !self.layer_store || self.store.is_none() {
            return Ok((ledger, None));
        }
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(409, "native state is unresolved".into()));
        }
        if self.boot_reference(ledger.tags.resolve(reference)) {
            return Ok((ledger, None));
        }
        let store = self.image_store(&ledger)?;
        let Some(image) =
            Self::resolve_create_image(&store, &ledger, reference, restoring, platform)?
        else {
            return Ok((ledger, None));
        };
        if image.metadata.config_digest == self.image.config_digest
            || store
                .installed(&image)
                .map_err(|e| Rejected::internal(e.to_string()))?
        {
            // Keep the ledger locked through creation. The tag, ID and guest
            // root cannot change, so process can reuse this validated receipt.
            return Ok((ledger, Some(image)));
        }
        let plan = store
            .layer_plan(&image)
            .map_err(|e| Rejected::internal(e.to_string()))?;
        self.image_preparations.fetch_add(1, Ordering::AcqRel);
        let _pin = ImagePreparation(self);
        drop(store);
        drop(ledger);
        let cancelled = || client.is_some_and(http::client_disconnected);
        let mut installed = self.install_layer_plan(&plan, &cancelled);
        if let Some(error) = installed.as_ref().err().filter(|error| {
            image_capacity(error) && image::Tags::local_digest(&image.metadata.reference).is_some()
        }) {
            let ledger = self.ledger.lock().unwrap();
            if self.image_preparations.load(Ordering::Acquire) == 1 && !cancelled() {
                let mut store = self.image_store(&ledger)?;
                let active = ledger
                    .active
                    .iter()
                    .filter_map(|item| item.container.spec["image_digest"].as_str())
                    .collect();
                store
                    .evict_idle_guest_roots(&mut self.scoped_peer()?, &active, error)
                    .map_err(Rejected::guest)?;
                drop(store);
                drop(ledger);
                installed = self.install_layer_plan(&plan, &cancelled);
            }
        }
        installed.map_err(Rejected::guest)?;
        // A pull may hold the store across network I/O. Finish recording
        // without blocking unrelated ledger operations on that transfer.
        self.store
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .record_layer(&plan);
        // Resolve again in process in case a tag moved or a new image
        // made a short ID ambiguous while the ledger was released.
        Ok((lock(), None))
    }

    fn create_item(
        &self,
        name: Option<&str>,
        config: Value,
        restored: Option<(&str, &container_store::Record)>,
    ) -> Result<Arc<Item>, Rejected> {
        self.create_item_cancellable(name, config, restored, None, None)
    }

    fn create_item_cancellable(
        &self,
        name: Option<&str>,
        mut config: Value,
        restored: Option<(&str, &container_store::Record)>,
        platform: Option<LinuxPlatform>,
        client: Option<&std::os::unix::net::UnixStream>,
    ) -> Result<Arc<Item>, Rejected> {
        if name.is_some_and(|name| !request::name(name)) {
            return Err(Rejected::bad("invalid container name"));
        }
        let id = match restored {
            Some((id, _)) => id.to_owned(),
            None => hex(&random::<32>()
                .map_err(|_| Rejected::internal("cannot allocate container identity"))?),
        };
        let _create = timing::Span::new(&id, 0, "create_total");
        let requested_image = config["Image"].clone();
        if let Some((_, record)) = restored {
            config["Image"] = json!(record.image);
        }
        request::default_service_parent(&mut config);
        if let Some(host) = config.get_mut("HostConfig") {
            request::default_memory_swap(host);
        }
        // Reject invalid mount requests before cold image transfer or extraction.
        // Volume identity lookups still run under the ledger after preparation.
        let preflight = timing::Span::new(&id, 0, "mount_validation");
        let host = &config["HostConfig"];
        let volume_config;
        let (bind, mounts) = if host["Binds"].is_null() && host["Mounts"].is_null() {
            (None, Vec::new())
        } else {
            let bind_config;
            (bind_config, volume_config) = bind::split_requests(host)?;
            (
                bind::Binding::requested(
                    &bind_config,
                    self.bind_root.as_ref(),
                    client,
                    restored.map_or(&[], |(_, record)| record.project_binds.as_slice()),
                )?,
                volume::requested(&volume_config)?,
            )
        };
        for mount in &mounts {
            if bind
                .as_ref()
                .is_some_and(|binding| binding.overlaps(mount.target))
            {
                return Err(Rejected::bad("volume and bind mount targets overlap"));
            }
            if host["Tmpfs"].as_object().is_some_and(|tmpfs| {
                tmpfs.keys().any(|target| {
                    conjet_launch_service::spec::mount_paths_overlap(mount.target, target)
                })
            }) {
                return Err(Rejected::bad("volume and tmpfs mount targets overlap"));
            }
            if host["Privileged"] != true && mount.name.is_some_and(build_api::private_cache_name) {
                return Err(Rejected::bad("the default BuildKit cache is private"));
            }
        }
        let source = volume::source(&host["VolumesFrom"])?;
        if source.is_some() && (bind.is_some() || !mounts.is_empty()) {
            return Err(Rejected::bad(
                "VolumesFrom cannot be combined with another native mount",
            ));
        }
        drop(preflight);
        let reference = config["Image"].as_str().unwrap_or_default();
        let (mut ledger, installed) =
            self.prepare_create_image(&id, reference, restored.is_some(), platform, client)?;
        if ledger.active.len() >= CONTAINERS || ledger.poisoned || ledger.closing {
            return Err(Rejected(
                409,
                "native OCI capacity is occupied or unresolved".into(),
            ));
        }
        if let Some(name) = name {
            if ledger
                .active
                .iter()
                .any(|item| item.container.name().as_str() == name)
            {
                return Err(Rejected(
                    409,
                    "native container name is already owned".into(),
                ));
            }
        }
        let name = name.unwrap_or(&id[..12]).to_owned();
        let preparation = timing::Span::new(&id, 0, "mount_preparation");
        let mut volumes = match (restored, source) {
            (Some((_, record)), _) => record.inherited_volumes().cloned().collect(),
            (None, Some(source)) => volume::inherit(&ledger, source)?,
            (None, None) => Vec::new(),
        };
        let worker_config = buildkit::requested(
            &name,
            &config,
            ledger
                .tags
                .resolve(config["Image"].as_str().unwrap_or_default()),
            &mounts,
        )?;
        let buildkit_worker = worker_config.is_some();
        if buildkit_worker
            && ledger
                .active
                .iter()
                .any(|item| item.container.buildkit_worker)
        {
            return Err(Rejected(
                409,
                "the native BuildKit worker slot is occupied".into(),
            ));
        }
        let anonymous = mounts.iter().find(|mount| mount.name.is_none());
        if !buildkit_worker {
            for mount in mounts.iter().filter(|mount| mount.name.is_some()) {
                volumes.push(volume::Mounted {
                    mount: self.volume_mount(mount, &id, false, false)?,
                    anonymous: false,
                });
            }
            if let Some(mount) = anonymous.filter(|_| restored.is_some()) {
                volumes.push(volume::Mounted {
                    mount: self.volume_mount(mount, &id, false, false)?,
                    anonymous: true,
                });
            }
        }
        drop(preparation);
        let networks = network::configured(
            &config,
            &self.built_in_bridge,
            &ledger.networks,
            if buildkit_worker { &id[..12] } else { &name },
        )?;
        if networks
            .iter()
            .any(|attachment| attachment.network.overlay.is_some())
            && config["HostConfig"]["AutoRemove"] != true
        {
            return Err(Rejected::bad("private overlay tasks must be disposable"));
        }
        if buildkit_worker && networks.len() > 1 {
            return Err(Rejected::bad(
                "the verified BuildKit worker requires one bridge",
            ));
        }
        let replacement = Self::compose_replacement(&ledger, &name, &config, &networks);
        for attachment in &networks {
            Self::check_network_aliases(
                &ledger,
                attachment,
                replacement.as_ref().map(|pair| pair.0.as_str()),
            )?;
        }
        let publication = port::RequestedPort::parse(&config, self.explicit_lan_bindings)?;
        if publication.is_some() && networks.is_empty() && restored.is_none() {
            return Err(Rejected::bad(
                "loopback port publication requires a private bridge",
            ));
        }
        let image = timing::Span::new(&id, 0, "image_preparation");
        let (mut spec, container_image) =
            if !networks.is_empty() || !mounts.is_empty() || bind.is_some() || source.is_some() {
                let mut process = config.clone();
                if !networks.is_empty() {
                    process["HostConfig"]["NetworkMode"] = json!("none");
                    process["NetworkingConfig"] = Value::Null;
                }
                if !mounts.is_empty() || bind.is_some() {
                    let host = process["HostConfig"]
                        .as_object_mut()
                        .expect("Docker host config");
                    host.remove("Mounts");
                    host.remove("Binds");
                }
                if source.is_some() {
                    process["HostConfig"]
                        .as_object_mut()
                        .expect("Docker host config")
                        .remove("VolumesFrom");
                }
                if buildkit_worker {
                    let host = process["HostConfig"]
                        .as_object_mut()
                        .expect("BuildKit host config");
                    for field in ["Privileged", "Init", "RestartPolicy"] {
                        host.remove(field);
                    }
                }
                if publication.is_some() {
                    process["HostConfig"]
                        .as_object_mut()
                        .expect("Docker host config")
                        .remove("PortBindings");
                    process
                        .as_object_mut()
                        .expect("Docker config")
                        .remove("ExposedPorts");
                }
                self.process(&ledger, &process, restored.is_some(), platform, installed)?
            } else {
                self.process(&ledger, &config, restored.is_some(), platform, installed)?
            };
        drop(image);
        if let Some(expected) = worker_config {
            if spec["image_digest"] != expected || spec["uid"] != 0 || spec["gid"] != 0 {
                return Err(Rejected::bad(
                    "BuildKit worker image has a different verified identity",
                ));
            }
            volumes.push(volume::Mounted {
                mount: self.volume_mount(&mounts[0], &id, true, true)?,
                anonymous: false,
            });
        }
        volume::set_spec(&mut spec, &volumes);
        if buildkit_worker {
            use conjet_launch_service::spec::{
                BUILDKIT_NATIVE_ARGS, BUILDKIT_PATH, BUILDKIT_REGISTRY_CONFIG,
                BUILDKIT_SNAPSHOTTER_ARG,
            };
            let mut args = BUILDKIT_NATIVE_ARGS.iter().copied().collect::<Vec<_>>();
            args[BUILDKIT_SNAPSHOTTER_ARG] =
                conjet_launch_service::build_snapshot::Snapshotter::Overlay.worker_arg();
            if self.pinned_build_registry {
                args.push(BUILDKIT_REGISTRY_CONFIG);
            }
            if self.qemu_x86_64 {
                args.extend(conjet_launch_service::spec::BUILDKIT_QEMU_PLATFORMS);
            }
            if let Some(flags) = config["Cmd"].as_array() {
                args.extend(flags.iter().filter_map(Value::as_str));
            }
            spec["argv"] = json!(args);
            spec["env"] = json!([BUILDKIT_PATH]);
            spec["buildkit_worker"] = json!(true);
            spec["docker_default_capabilities"] = json!(false);
        }
        if spec["image_digest"] == conjet_launch_service::spec::REDIS_CONFIG
            && anonymous.is_none()
            && config["HostConfig"]["CapDrop"] != json!(["ALL"])
            && serde_json::from_value::<conjet_launch_service::spec::LaunchSpec>(spec.clone())
                .is_ok_and(|spec| spec.can_bootstrap_redis())
        {
            spec["redis_bootstrap"] = json!(true);
        }
        if let Some(bind) = &bind {
            if !spec["account"].is_null()
                || ((spec["uid"] != 0 || spec["gid"] != 0)
                    && bind
                        .preview()
                        .map_err(|error| Rejected::internal(error.to_string()))?
                        .iter()
                        .any(|mount| mount.file))
            {
                return Err(Rejected::bad(
                    "host bind directories require a numeric identity and file binds require mapped root",
                ));
            }
        }
        if !spec["tmpfs"].is_null() {
            serde_json::from_value::<conjet_launch_service::spec::LaunchSpec>(spec.clone())
                .map_err(|error| Rejected::internal(error.to_string()))?
                .validate_exec()
                .map_err(|error| Rejected::bad(error.to_string()))?;
        }
        let healthcheck = health::Config::parse(&config["Healthcheck"], &spec)?;
        let published = publication
            .map(|request| {
                let endpoint = {
                    let native = self.native.lock().unwrap();
                    port::Endpoint {
                        directory: native.peer_directory.clone(),
                        identity: native.identity.clone(),
                        key: native.key,
                        boot: native.boot.clone(),
                    }
                };
                port::PublishedPort::bind(request, endpoint)
            })
            .transpose()?;
        let auto_remove = config["HostConfig"]["AutoRemove"] == true;
        let retained = self.retain_containers
            && !auto_remove
            && !buildkit_worker
            && bind.as_ref().map_or(true, bind::Binding::can_restore);
        let restart_policy = if buildkit_worker {
            restart_policy::Policy::No
        } else {
            restart_policy::Policy::parse(&config["HostConfig"]["RestartPolicy"])?
        };
        if restart_policy != restart_policy::Policy::No && !retained {
            return Err(Rejected::bad(
                "restart policy requires a retained native container",
            ));
        }
        if restored.is_some() && !retained {
            return Err(Rejected::internal(
                "saved container no longer supports retained state",
            ));
        }
        if retained {
            spec["retained_layer"] = json!(id);
        }
        // Defer anonymous allocation until all other admission checks pass.
        if let Some(mount) = anonymous.filter(|_| restored.is_none()) {
            volumes.push(volume::Mounted {
                mount: self.volume_mount(mount, &id, true, false)?,
                anonymous: true,
            });
            volume::set_spec(&mut spec, &volumes);
        }
        let created = restored.map_or_else(
            || {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
            },
            |(_, record)| Duration::new(record.created, record.created_nanos),
        );
        if let Some((_, _)) = restored {
            config["Image"] = requested_image;
        } else if retained {
            let image = container_image.reference.clone();
            let mut records = ledger.saved_containers.clone();
            let mut saved_config = config.clone();
            // Built-in bridge IDs are derived from the guest boot.
            network::record_attachments(&mut saved_config, &networks);
            let mut inherited = source.iter().flat_map(|_| volumes.iter().cloned());
            records.insert(
                id.clone(),
                container_store::Record {
                    name: name.clone(),
                    project_binds: bind.as_ref().map_or_else(Vec::new, bind::Binding::grants),
                    replacement_name: replacement.as_ref().map(|(_, name)| name.clone()),
                    created: created.as_secs(),
                    created_nanos: created.subsec_nanos(),
                    config: saved_config,
                    inherited_volume: inherited.next(),
                    additional_inherited_volumes: inherited.collect(),
                    initial_files: Vec::new(),
                    image,
                    generation: 0,
                    started_at: None,
                    exit_code: None,
                    restart_count: 0,
                    manually_stopped: false,
                    removing: false,
                },
            );
            if let Err(error) = self.publish_containers(&mut ledger, records) {
                // A failed directory sync can follow a successful rename.
                // Retain the anonymous volume for either metadata version.
                if anonymous.is_some() {
                    ledger.poisoned = true;
                }
                return Err(error);
            }
        }
        let mut state = Lifecycle {
            networks,
            replacement_name: replacement.map(|(_, final_name)| final_name),
            ..Lifecycle::default()
        };
        if let Some((_, record)) = restored {
            state.replacement_name.clone_from(&record.replacement_name);
            state.initial_files.clone_from(&record.initial_files);
            state.started = record.started_at.is_some();
            state.started_at = record.started_at.clone();
            state.generation = record.generation;
            state.restart_count = record.restart_count;
            state.manually_stopped = record.manually_stopped;
            if state.started {
                state.terminal = Some(Arc::new(Terminal {
                    code: record.exit_code.unwrap_or(137),
                    stdout: vec![],
                    stderr: vec![],
                    witness: json!({}),
                    delivery_error: None,
                }));
            }
        }
        let item = Arc::new(Item {
            container: Container {
                id: id.clone(),
                name: Mutex::new(name),
                config,
                spec,
                image: container_image,
                volumes,
                bind,
                created,
                healthcheck,
                auto_remove,
                buildkit_worker,
                restart_policy,
                cancel: AtomicU8::new(0),
            },
            state: Mutex::new(state),
            control: Mutex::new(()),
            input_attachment: Mutex::new(()),
            changed: Condvar::new(),
            published: Mutex::new(published),
        });
        ledger.active.push(item.clone());
        if restored.is_none() {
            self.event(&mut ledger, "create", &item, None);
        }
        Ok(item)
    }

    fn volume_mount(
        &self,
        mount: &volume::Mount<'_>,
        id: &str,
        create_if_missing: bool,
        buildkit_worker: bool,
    ) -> Result<conjet_launch_service::spec::VolumeMount, Rejected> {
        let name = mount.name.unwrap_or(id);
        if !buildkit_worker && build_api::private_cache_name(name) {
            return Err(Rejected::bad("the default BuildKit cache is private"));
        }
        let info = match volume::ask(self, "inspect", Some(name)) {
            Err(Rejected(404, _)) if create_if_missing && mount.name.is_none() => {
                volume::create_anonymous_mount(self, name)?
            }
            Err(Rejected(404, _)) if create_if_missing => volume::ask(self, "create", Some(name))?,
            result => result?,
        };
        let inode = info["inode"]
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| Rejected::internal("native volume has no inode identity"))?;
        Ok(conjet_launch_service::spec::VolumeMount {
            name: name.into(),
            read_only: mount.read_only,
            docker_copy_up: (!buildkit_worker).then_some(mount.copy_up),
            inode,
            target: mount.target.into(),
        })
    }

    fn accept_buildkit_config(
        &self,
        item: &Item,
        path: &str,
        archive: &fs::File,
    ) -> Result<bool, Rejected> {
        if !item.container.buildkit_worker {
            return Ok(false);
        }
        let _control = item.control.lock().unwrap();
        let state = item.state();
        if state.started || state.removed {
            return Err(Rejected(
                409,
                "BuildKit bootstrap requires an unstarted worker".into(),
            ));
        }
        buildkit::accept_empty_config(path, archive)?;
        Ok(true)
    }

    fn remove_volume(&self, name: &str) -> Result<(), Rejected> {
        self.remove_volume_storage(&self.ledger.lock().unwrap(), name, false)
            .map(|_| ())
    }

    fn remove_volume_storage(
        &self,
        ledger: &Ledger,
        name: &str,
        measure: bool,
    ) -> Result<u64, Rejected> {
        if ledger.references_volume(name) {
            return Err(Rejected(
                409,
                "native volume is referenced by a container".into(),
            ));
        }
        if measure {
            volume::remove_measured(self, name)
        } else {
            volume::ask(self, "remove", Some(name)).map(|_| 0)
        }
    }

    fn lookup(&self, id: &str) -> Result<Arc<Item>, Rejected> {
        let ledger = self.ledger.lock().unwrap();
        ledger
            .active
            .iter()
            .chain(&ledger.history)
            .find(|item| {
                let container = &item.container;
                id == container.id || id == &container.id[..12] || id == container.name().as_str()
            })
            .cloned()
            .ok_or_else(|| Rejected(404, "container was not found".into()))
    }

    fn start(self: &Arc<Self>, item: &Arc<Item>) -> Result<bool, Rejected> {
        let generation = {
            let state = item.state();
            if state.started {
                state.generation.saturating_add(1)
            } else {
                state.generation
            }
        };
        let _start = timing::Span::new(&item.container.id, generation, "start_response");
        let queue = timing::Span::new(&item.container.id, generation, "container_control_wait");
        let _control = item.control.lock().unwrap();
        drop(queue);
        {
            let state = item.state();
            if state.is_live() {
                return Ok(false);
            }
        }
        self.wait_for_namespace_donors(item)?;
        self.submit(item, false)?;
        let network = timing::Span::new(&item.container.id, generation, "network_readiness");
        Self::wait_for_network_start(item)?;
        drop(network);
        if !namespace::Request::parse(&item.container.config["HostConfig"])?.is_default() {
            let state = item.wait_for(
                |state| {
                    state.native_handle.is_some()
                        || state.terminal.is_some()
                        || state.error.is_some()
                },
                3,
            )?;
            if state
                .terminal
                .as_ref()
                .is_some_and(|result| result.witness["namespace_unavailable"] == true)
            {
                return Err(Rejected(
                    409,
                    "namespace owner changed before launch".into(),
                ));
            }
        }
        Ok(true)
    }

    fn wait_for_namespace_donors(&self, item: &Item) -> Result<(), Rejected> {
        for name in namespace::Request::parse(&item.container.config["HostConfig"])?.donors() {
            let donor = self.lookup(name)?;
            if std::ptr::eq(donor.as_ref(), item) {
                return Err(Rejected::bad("container cannot join its own namespace"));
            }
            let state = donor.wait_for(
                |state| {
                    !state.started
                        || state.terminal.is_some()
                        || state.removed
                        || state.error.is_some()
                        || state.native_handle.is_some()
                },
                2,
            )?;
            if !state.started || state.terminal.is_some() || state.removed || state.error.is_some()
            {
                return Err(Rejected(409, "namespace owner is not running".into()));
            }
        }
        Ok(())
    }

    fn resume_restart_policies(self: &Arc<Self>) {
        let items = self.ledger.lock().unwrap().active.clone();
        for item in items {
            let resume = {
                let state = item.state();
                item.container
                    .restart_policy
                    .after_daemon_restart(state.started, state.manually_stopped)
            };
            if resume {
                let _control = item.control.lock().unwrap();
                if let Err(error) = self
                    .wait_for_namespace_donors(&item)
                    .and_then(|()| self.submit(&item, false))
                {
                    item.state().error = Some(error.1);
                    item.changed.notify_all();
                }
            }
        }
    }

    fn wait_for_network_start(item: &Item) -> Result<(), Rejected> {
        let published = item.published.lock().unwrap().is_some();
        if item.state().networks.is_empty() {
            return Ok(());
        }
        let state = item.wait_for(
            |state| {
                !state.network_addresses.is_empty()
                    || state.terminal.is_some()
                    || state.error.is_some()
                    || state.removed
            },
            30,
        )?;
        if published && state.network_addresses.is_empty() {
            return Err(Rejected(
                409,
                "workload exited before loopback publication".into(),
            ));
        }
        Ok(())
    }

    fn service_idle(&self, item: &Item, state: &mut Lifecycle) {
        if item.container.spec["service_cgroup"] == true && !state.reclaim_pending {
            state.reclaim_pending = true;
            self.memory_events.service_ready();
        }
    }

    fn reclaim_services(&self, pressure: bool) {
        // Snapshot authenticated generation handles. A restart invalidates
        // the old handle, and no ledger or container lock spans a guest RPC.
        let handles = {
            let ledger = self.ledger.lock().unwrap();
            ledger
                .active
                .iter()
                .filter_map(|item| {
                    if item.container.spec["service_cgroup"] != true {
                        return None;
                    }
                    let mut state = item.state();
                    let pending = std::mem::take(&mut state.reclaim_pending);
                    if !state.is_live() || state.paused || state.exec_startup != ExecStartup::Ready
                    {
                        return None;
                    }
                    if !pending && !pressure {
                        return None;
                    }
                    Some((state.native_handle.clone()?, pending))
                })
                .collect::<Vec<_>>()
        };
        for (handle, pending) in handles {
            if STOP.load(Ordering::Acquire) {
                break;
            }
            // A previous RPC may have outlasted the pressure event. Retain
            // only independently observed idle work after recovery.
            use conjet_launch_service::wire::WorkloadControl;
            let action = if pressure && self.memory_events.under_pressure() {
                WorkloadControl::ReclaimServiceCache
            } else if pending {
                WorkloadControl::ReclaimIdleServiceCache
            } else {
                continue;
            };
            if let Err(Rejected(status, message)) = self.workload_control(&handle, action) {
                if status != 409 {
                    eprintln!("service cache reclaim: {message}");
                }
            }
        }
    }

    fn workload_control(
        &self,
        handle: &Value,
        operation: conjet_launch_service::wire::WorkloadControl,
    ) -> Result<(), Rejected> {
        let mut peer = self.scoped_peer()?;
        use conjet_launch_service::wire::WorkloadControl;
        if matches!(
            operation,
            WorkloadControl::ReclaimServiceCache | WorkloadControl::ReclaimIdleServiceCache
        ) && !peer.service_cache_observation
        {
            // Cache reclamation is optional on older boot assets.
            return Ok(());
        }
        let response = peer
            .exchange(
                Kind::WorkloadControl,
                Kind::WorkloadControl,
                &json!({"handle":handle,"operation":operation,"budget_ms":1000}),
                Duration::from_millis(1250),
            )
            .map_err(|error| match error {
                WireError::PeerError(code) if code == "not_running" || code == "busy" => {
                    Rejected(409, "native workload is no longer running".into())
                }
                WireError::PeerError(code) if code == "invalid_spec" => {
                    Rejected::bad("invalid resource update")
                }
                _ => Rejected::internal(format!("native cgroup operation failed: {error}")),
            })?;
        if response["handle"] != *handle || response["confirmed"] != true {
            return Err(Rejected::internal(
                "native cgroup operation lost its workload identity",
            ));
        }
        if std::env::var_os("CONJET_TRACE_RECLAIM").as_deref() == Some(std::ffi::OsStr::new("1")) {
            if let Some(stats) = response.get("build_reclaim") {
                eprintln!("BuildKit cache reclaim {stats}");
            }
            if let Some(stats) = response.get("service_reclaim") {
                eprintln!("Service cache reclaim {stats}");
            }
        }
        Ok(())
    }

    fn pause(&self, item: &Item, frozen: bool) -> Result<(), Rejected> {
        let _control = item.control.lock().unwrap();
        self.change_pause(item, frozen)
    }

    fn change_pause(&self, item: &Item, frozen: bool) -> Result<(), Rejected> {
        let (handle, generation) = {
            let state = item.state();
            if state.paused == frozen {
                return Err(Rejected(
                    409,
                    "workload already has that pause state".into(),
                ));
            }
            let handle = state
                .native_handle
                .clone()
                .ok_or_else(|| Rejected(409, "pause requires a running native container".into()))?;
            (handle, state.generation)
        };
        self.workload_control(
            &handle,
            conjet_launch_service::wire::WorkloadControl::Freeze { frozen },
        )?;
        let mut state = item.state();
        if state.generation != generation || state.removed || (frozen && state.terminal.is_some()) {
            return Err(Rejected(
                409,
                "workload stopped during the pause operation".into(),
            ));
        }
        state.paused = frozen;
        drop(state);
        self.event(
            &mut self.ledger.lock().unwrap(),
            if frozen { "pause" } else { "unpause" },
            item,
            None,
        );
        item.changed.notify_all();
        Ok(())
    }

    fn update_resources(&self, item: &Item, patch: &Value) -> Result<(), Rejected> {
        use conjet_launch_service::wire::WorkloadControl;
        const LIMITS: &[&str] = &[
            "Memory",
            "MemorySwap",
            "MemoryReservation",
            "NanoCpus",
            "PidsLimit",
            "CpuPeriod",
            "CpuQuota",
            "CpusetCpus",
        ];
        let fields = patch
            .as_object()
            .ok_or_else(|| Rejected::bad("expected a Docker resource update object"))?;
        if fields.keys().any(|field| !LIMITS.contains(&field.as_str())) {
            return Err(Rejected::bad("unsupported native Docker resource update"));
        }
        let _control = item.control.lock().unwrap();
        let (after, previous, handle) = {
            let state = item.state();
            if state.removed
                || state.error.is_some()
                || item.container.buildkit_worker
                || (state.started && state.terminal.is_none() && state.native_handle.is_none())
            {
                return Err(Rejected(
                    409,
                    "native workload is not available for resource update".into(),
                ));
            }
            let current = state
                .resource_override
                .as_ref()
                .map_or(&item.container.config["HostConfig"], |(host, _)| host);
            let previous = request::resource_limits(current, self.vcpu_count)?;
            let mut updated = current.clone();
            for (field, value) in fields {
                let omitted = match field.as_str() {
                    "CpusetCpus" => value == "",
                    "PidsLimit" => false,
                    _ => value == 0,
                };
                if !value.is_null() && !omitted {
                    updated[field] = value.clone();
                }
            }
            request::default_memory_swap(&mut updated);
            (updated, previous, state.native_handle.clone())
        };
        // Validate the complete resulting configuration before any kernel write.
        let updated = request::resource_limits(&after, self.vcpu_count)?;
        let apply = |handle: &Value, limits| {
            self.workload_control(
                handle,
                WorkloadControl::Limits {
                    limits,
                    disable_swap: false,
                },
            )
        };
        if let Some(handle) = &handle {
            apply(handle, updated)?;
        }
        let mut ledger = self.ledger.lock().unwrap();
        let mut records = ledger.saved_containers.clone();
        if let Some(record) = records.get_mut(&item.container.id) {
            record.config["HostConfig"] = after.clone();
            if let Err(error) = self.publish_containers(&mut ledger, records) {
                drop(ledger);
                if let Some(handle) = &handle {
                    apply(handle, previous)?;
                }
                return Err(error);
            }
        }
        item.state().resource_override = Some((after, updated));
        self.event(&mut ledger, "update", item, None);
        Ok(())
    }

    fn stats(&self, item: &Item, one_shot: bool) -> Result<Value, Rejected> {
        use conjet_launch_service::wire::CgroupUsage;

        let (handle, generation) = {
            let state = item.wait_for(
                |state| {
                    state.native_handle.is_some()
                        || !state.started
                        || state.terminal.is_some()
                        || state.error.is_some()
                        || state.removed
                },
                1,
            )?;
            let handle = state.native_handle.clone().ok_or_else(|| {
                Rejected(409, "statistics require a running native container".into())
            })?;
            (handle, state.generation)
        };
        let mut peer = self.scoped_peer()?;
        let request = json!({"workload": handle, "budget_ms": 500});
        let mut read = || {
            let reply = peer
                .exchange(
                    Kind::Inspect,
                    Kind::Inspect,
                    &request,
                    Duration::from_secs(1),
                )
                .map_err(|error| match error {
                    WireError::PeerError(code) if code == "not_running" => {
                        Rejected(409, "statistics require a running native container".into())
                    }
                    _ => Rejected::internal(error.to_string()),
                })?;
            if reply["handle"] != handle {
                return Err(Rejected::internal("statistics workload identity changed"));
            }
            serde_json::from_value::<CgroupUsage>(reply["usage"].clone())
                .map_err(|_| Rejected::internal("invalid native workload statistics"))
        };
        let started = events::daemon_time()?;
        let previous = if one_shot {
            None
        } else {
            let counters = read()?;
            thread::sleep(Duration::from_millis(100));
            Some(counters)
        };
        let current = read()?;
        let observed = events::daemon_time()?;
        let state = item.state();
        if state.generation != generation || state.native_handle.as_ref() != Some(&handle) {
            return Err(Rejected(
                409,
                "statistics target generation has exited".into(),
            ));
        }
        let cpu = |sample: &CgroupUsage| {
            json!({
                "cpu_usage":{"total_usage":sample.cpu_ns},
                "system_cpu_usage":sample.system_ns,"online_cpus":sample.cpus,
                "throttling_data":{
                    "periods":sample.cpu_periods,
                    "throttled_periods":sample.cpu_throttled_periods,
                    "throttled_time":sample.cpu_throttled_ns,
                },
            })
        };
        Ok(json!({
            "id":item.container.id, "name":format!("/{}", item.container.name().as_str()),
            "read":observed, "preread":started,
            "cpu_stats":cpu(&current),
            "precpu_stats":previous.as_ref().map(cpu).unwrap_or_else(|| json!({})),
            "memory_stats":{"usage":current.memory_bytes,"limit":current.memory_limit,
                            "stats":{"inactive_file":current.inactive_file}},
            "pids_stats":{"current":current.tasks},
        }))
    }

    fn rename(&self, item: &Arc<Item>, name: &str) -> Result<(), Rejected> {
        if build_api::private_worker_name(name) {
            return Err(Rejected::bad("reserved default BuildKit worker name"));
        }
        let _control = item.control.lock().unwrap();
        let mut ledger = self.ledger.lock().unwrap();
        let mut state = item.state();
        if state.removed {
            return Err(Rejected(404, "container was not found".into()));
        }
        if item.container.buildkit_worker {
            return Err(Rejected::bad("the verified BuildKit worker owns its name"));
        }
        let old_name = item.container.name().clone();
        if old_name == name {
            return Err(Rejected::bad(
                "renaming a container with the same name as its current name",
            ));
        }
        if let Some(replacement) = state.replacement_name.as_deref() {
            if state.started || replacement != name {
                return Err(Rejected::bad(
                    "rename requires the owned Compose replacement name",
                ));
            }
        }
        if ledger.closing
            || ledger.poisoned
            || ledger
                .active
                .iter()
                .any(|entry| entry.container.name().as_str() == name)
        {
            return Err(Rejected(
                409,
                "container name is occupied or unresolved".into(),
            ));
        }
        let renamed_networks = if !state.networks.is_empty() {
            if state.replacement_name.is_none()
                && !conjet_launch_service::spec::valid_network_alias(name)
            {
                return Err(Rejected::bad("invalid private DNS name"));
            }
            let mut networks = state.networks.clone();
            for attachment in &mut networks {
                attachment.container_name = name.to_owned();
                if attachment.implicit_name_alias {
                    attachment.aliases[0] = name.to_owned();
                }
                Self::check_network_aliases(&ledger, attachment, Some(&item.container.id))?;
            }
            Some(networks)
        } else {
            None
        };
        let live_handle = if renamed_networks.is_some() && state.started && state.terminal.is_none()
        {
            if state.network_addresses.len() != state.networks.len() {
                return Err(Rejected(
                    409,
                    "container network launch is still pending".into(),
                ));
            }
            Some(
                state
                    .native_handle
                    .as_ref()
                    .ok_or_else(|| Rejected(409, "container launch is still pending".into()))?,
            )
        } else {
            None
        };
        let update_live_aliases = |from: &[network::Attachment],
                                   to: &[network::Attachment]|
         -> Result<(), Rejected> {
            if let Some(handle) = live_handle {
                let changes: Vec<_> = from.iter().zip(to).map(|(before, after)| json!({
                    "scope":before.network.scope, "expected":before.dns_names(), "names":after.dns_names(),
                })).collect();
                let reply = self.exchange_network(json!({
                    "action": "replace_aliases", "handle": handle, "changes": changes,
                }))?;
                if reply["renamed"] != true {
                    return Err(Rejected::internal(
                        "private bridge rename acknowledgement was invalid",
                    ));
                }
            }
            Ok(())
        };
        let updated = renamed_networks.as_deref().unwrap_or(&state.networks);
        if let Err(error) = update_live_aliases(&state.networks, updated) {
            if error.0 >= 500 {
                ledger.poisoned = true;
            }
            return Err(error);
        }
        if ledger.saved_containers.contains_key(&item.container.id) {
            let previous = ledger.saved_containers.clone();
            let mut records = previous.clone();
            let record = records
                .get_mut(&item.container.id)
                .expect("saved container");
            record.name = name.to_owned();
            record.replacement_name = None;
            if let Some(networks) = &renamed_networks {
                network::record_attachments(&mut record.config, networks);
            }
            if let Err(error) = self.publish_containers(&mut ledger, records) {
                let guest_reverted = update_live_aliases(updated, &state.networks).is_ok();
                let storage_reverted = self.publish_containers(&mut ledger, previous).is_ok();
                ledger.poisoned |= !guest_reverted || !storage_reverted;
                return Err(error);
            }
        }
        if let Some(networks) = renamed_networks {
            state.networks = networks;
        }
        *item.container.name() = name.to_owned();
        state.replacement_name = None;
        self.event_with_attributes(
            &mut ledger,
            "rename",
            item,
            None,
            &[("oldName", &format!("/{old_name}"))],
        );
        Ok(())
    }

    fn submit(self: &Arc<Self>, item: &Arc<Item>, emit_restart: bool) -> Result<(), Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        let mut state = item.state();
        if !ledger.active.iter().any(|active| Arc::ptr_eq(active, item))
            || (state.started && state.terminal.is_none())
            || ledger.poisoned
            || ledger.closing
            || ledger
                .saved_containers
                .get(&item.container.id)
                .is_some_and(|record| record.removing)
        {
            return Err(Rejected(
                409,
                "container has already been submitted or removed".into(),
            ));
        }
        if state.replacement_name.is_some() {
            return Err(Rejected(
                409,
                "Compose replacement must be renamed before start".into(),
            ));
        }
        for index in (0..ledger.workers.len()).rev() {
            if ledger.workers[index].is_finished() {
                let _ = ledger.workers.swap_remove(index).join();
            }
        }
        if ledger.workers.len() >= CONTAINERS {
            return Err(Rejected(409, "native launch workers are occupied".into()));
        }
        let generation = if state.started {
            state
                .generation
                .checked_add(1)
                .ok_or_else(|| Rejected::internal("container generation exhausted"))?
        } else {
            state.generation
        };
        for attachment in &state.networks {
            Self::check_network_address_lease(&ledger, item, attachment)?;
        }
        let spec = Self::launch_spec(&ledger, item, &state)?;
        workload_copy::validate_initial_launch(item, spec.as_ref(), &state.initial_files)?;
        let started_at = events::daemon_time()?;
        let previous_records = if ledger.saved_containers.contains_key(&item.container.id) {
            let mut records = ledger.saved_containers.clone();
            let record = records
                .get_mut(&item.container.id)
                .expect("saved container");
            record.started_at = Some(started_at.clone());
            record.exit_code = None;
            record.generation = generation;
            record.restart_count = 0;
            record.manually_stopped = false;
            Some(self.publish_containers(&mut ledger, records)?)
        } else {
            None
        };
        item.container.cancel.store(0, Ordering::Release);
        let owner = self.clone();
        let work = item.clone();
        let worker = match thread::Builder::new().spawn(move || owner.run(work, generation, spec)) {
            Ok(worker) => worker,
            Err(_) => {
                if let Some(records) = previous_records {
                    self.publish_containers(&mut ledger, records)?;
                }
                return Err(Rejected::internal("native worker allocation failed"));
            }
        };
        ledger.workers.push(worker);
        state.started_at = Some(started_at);
        self.begin_generation(&mut ledger, item, &mut state, generation, emit_restart);
        Ok(())
    }

    fn generation_spec(item: &Item, state: &Lifecycle) -> Option<Value> {
        if state.networks.is_empty() && state.resource_override.is_none() {
            return None;
        }
        let mut spec = item.container.spec.clone();
        if let Some((attachment, additional)) = state.networks.split_first() {
            spec["network"] = json!(attachment.network.scope.wire_mode());
            let names = attachment.dns_names();
            spec["network_alias"] = json!(names[0]);
            spec["secondary_network_alias"] = json!(names.get(1));
            spec["tertiary_network_alias"] = json!(names.get(2));
            spec["network_alias_project"] = json!(attachment.alias_project);
            if let Some(ipam) = attachment.ipam {
                spec["bridge_ipam"] = json!(ipam);
            }
            if !additional.is_empty() {
                spec["additional_networks"] = json!(additional
                    .iter()
                    .map(network::Attachment::guest)
                    .collect::<Vec<_>>());
            }
        } else {
            spec["network"] = json!("none");
        }
        if let Some((_, resources)) = &state.resource_override {
            spec["limits"] = json!(resources);
            spec["docker_resource_defaults"] = json!(resources.has_unlimited());
        }
        Some(spec)
    }

    fn launch_spec(
        ledger: &Ledger,
        item: &Item,
        state: &Lifecycle,
    ) -> Result<Option<Value>, Rejected> {
        let mut spec = Self::generation_spec(item, state);
        let requested = namespace::Request::parse(&item.container.config["HostConfig"])?;
        // Only the main launch gets the fallback. Keep the saved specification,
        // Docker inspect, and subsequent exec commands unchanged.
        if item.container.image.node_entrypoint && requested.requires_private_pid() {
            if let Some(argv) = node_pid1::launch_argv(&item.container.config, &item.container.spec)
            {
                spec.get_or_insert_with(|| item.container.spec.clone())["argv"] = argv;
            }
        }
        if !requested.is_default() {
            let namespaces =
                requested.resolve(|name, ipc| Self::namespace_owner(ledger, item, name, ipc))?;
            let launch = spec.get_or_insert_with(|| item.container.spec.clone());
            launch["namespaces"] = json!(namespaces);
        }
        Ok(spec)
    }

    fn namespace_owner(
        ledger: &Ledger,
        consumer: &Item,
        reference: &str,
        ipc: bool,
    ) -> Result<conjet_launch_service::namespaces::NamespaceOwner, Rejected> {
        let owner = ledger
            .active
            .iter()
            .find(|item| {
                let container = &item.container;
                reference == container.id
                    || reference == &container.id[..12]
                    || reference == container.name().as_str()
            })
            .ok_or_else(|| Rejected(404, "container namespace owner was not found".into()))?;
        if std::ptr::eq(owner.as_ref(), consumer) {
            return Err(Rejected::bad("container cannot join its own namespace"));
        }
        if ipc && !namespace::Request::parse(&owner.container.config["HostConfig"])?.ipc_shareable()
        {
            return Err(Rejected(
                409,
                "IPC namespace owner must be shareable".into(),
            ));
        }
        let state = owner.state();
        let handle = state
            .native_handle
            .as_ref()
            .filter(|_| state.is_live())
            .ok_or_else(|| Rejected(409, "namespace owner has no active generation".into()))?;
        serde_json::from_value(handle.clone())
            .map_err(|_| Rejected::internal("invalid guest namespace owner identity"))
    }

    fn begin_generation(
        &self,
        ledger: &mut Ledger,
        item: &Item,
        state: &mut Lifecycle,
        generation: u64,
        emit_restart: bool,
    ) {
        if let Some(record) = ledger.saved_containers.get(&item.container.id) {
            state.started_at.clone_from(&record.started_at);
            state.restart_count = record.restart_count;
        }
        if let Some(terminal) = state.terminal.take() {
            if state.previous.len() == 4 {
                state.previous.pop_front();
            }
            state.previous.push_back((state.generation, terminal));
        }
        state.generation = generation;
        state.finished_at = None;
        state.error = None;
        state.manually_stopped = false;
        state.restarting = false;
        state.paused = false;
        state.live = Default::default();
        state.reclaim_pending = false;
        state.native_handle = None;
        state.pid = 0;
        state.exec_startup = ExecStartup::Unobserved;
        state.network_addresses.clear();
        state.health = item
            .container
            .healthcheck
            .as_ref()
            .map(|_| health::State::starting());
        state.started = true;
        if emit_restart {
            self.event(ledger, "restart", item, None);
        }
        self.event(ledger, "start", item, None);
        item.changed.notify_all();
    }

    fn run(&self, item: Arc<Item>, mut generation: u64, mut spec: Option<Value>) {
        let mut delay = Duration::ZERO;
        loop {
            let began = Instant::now();
            if !self.run_generation(&item, generation, spec.as_ref()) {
                return;
            }
            delay = restart_policy::backoff(delay, began.elapsed());
            if !self.wait_restart_delay(&item, generation, delay) {
                return;
            }
            let _control = item.control.lock().unwrap();
            let mut ledger = self.ledger.lock().unwrap();
            let mut state = item.state();
            if ledger.closing
                || ledger.poisoned
                || state.removed
                || !state.restarting
                || state.manually_stopped
                || state.generation != generation
            {
                return;
            }
            match self.prepare_automatic_restart(&mut ledger, &item, &state) {
                Ok((next, next_spec)) => {
                    generation = next;
                    spec = next_spec;
                    self.begin_generation(&mut ledger, &item, &mut state, generation, true);
                }
                Err(error) => {
                    state.restarting = false;
                    state.error = Some(error.1);
                    item.changed.notify_all();
                    return;
                }
            }
        }
    }

    fn wait_restart_delay(&self, item: &Item, generation: u64, delay: Duration) -> bool {
        let state = item.state();
        let (state, _) = item
            .changed
            .wait_timeout_while(state, delay, |state| {
                state.restarting
                    && !state.manually_stopped
                    && state.generation == generation
                    && !state.removed
            })
            .unwrap();
        state.restarting
            && !state.manually_stopped
            && state.generation == generation
            && !state.removed
    }

    fn prepare_automatic_restart(
        &self,
        ledger: &mut Ledger,
        item: &Item,
        state: &Lifecycle,
    ) -> Result<(u64, Option<Value>), Rejected> {
        let spec = Self::launch_spec(ledger, item, state)?;
        for attachment in &state.networks {
            Self::check_network_address_lease(ledger, item, attachment)?;
        }
        let next = state
            .generation
            .checked_add(1)
            .ok_or_else(|| Rejected::internal("container generation exhausted"))?;
        let mut records = ledger.saved_containers.clone();
        let record = records
            .get_mut(&item.container.id)
            .ok_or_else(|| Rejected::internal("restart policy lost its retained record"))?;
        record.generation = next;
        record.restart_count = record.restart_count.saturating_add(1);
        record.started_at = Some(events::daemon_time()?);
        record.exit_code = None;
        self.publish_containers(ledger, records)?;
        Ok((next, spec))
    }

    fn run_generation(&self, item: &Arc<Item>, generation: u64, spec: Option<&Value>) -> bool {
        let signal = item.container.cancel.load(Ordering::Acquire);
        let terminal = if signal != 0 {
            Ok(Terminal {
                code: 128 + i64::from(signal),
                stdout: Vec::new(),
                stderr: Vec::new(),
                delivery_error: None,
                witness: json!({"cleanup":"not_admitted"}),
            })
        } else {
            self.run_admitted(item, generation, spec.unwrap_or(&item.container.spec))
        };
        let mut ledger = self.ledger.lock().unwrap();
        let mut state = item.state();
        state.reclaim_pending = false;
        state.native_handle = None;
        state.pid = 0;
        state.network_addresses.clear();
        state.paused = false;
        if let Some(published) = item.published.lock().unwrap().as_ref() {
            published.set_target(None);
        }
        state.finished_at = events::daemon_time().ok();
        match terminal {
            Ok(terminal) => {
                if ledger.saved_containers.contains_key(&item.container.id) {
                    let mut records = ledger.saved_containers.clone();
                    let record = records
                        .get_mut(&item.container.id)
                        .expect("saved container");
                    record.exit_code = Some(terminal.code);
                    if let Err(error) = self.publish_containers(&mut ledger, records) {
                        state.error = Some(error.1);
                    }
                }
                self.event(&mut ledger, "die", item, Some(&terminal));
                state.live = Default::default();
                state.restarting = !ledger.closing
                    && !state.manually_stopped
                    && state.error.is_none()
                    && item
                        .container
                        .restart_policy
                        .after_exit(terminal.code, state.restart_count);
                state.terminal = Some(Arc::new(terminal));
                if item.container.auto_remove && !state.retain_swarm_result {
                    self.retire(&mut ledger, item, &mut state);
                }
            }
            Err(error) => {
                ledger.poisoned = true;
                state.error = Some(format!("{error:#}"));
            }
        }
        item.changed.notify_all();
        let (restarting, removed) = (state.restarting, state.removed);
        drop(state);
        // Reuse the last-client event so a service exit never bypasses
        // BuildKit's lease check or holds up the Docker stop response.
        if !restarting
            && !ledger.closing
            && !ledger.poisoned
            && item.container.spec["service_cgroup"] == true
            && !ledger.active.iter().any(|peer| {
                if peer.container.buildkit_worker {
                    return false;
                }
                let state = peer.state();
                state.is_live() || state.restarting
            })
        {
            self.memory_events.idle();
        }
        if removed {
            self.collect_retired_image(&mut ledger, item.container.image.target());
            self.collect_removed_platform(&mut ledger, &item.container.image.manifest);
        }
        restarting
    }

    fn run_admitted(&self, item: &Item, generation: u64, spec: &Value) -> anyhow::Result<Terminal> {
        let mounts = timing::Span::new(&item.container.id, generation, "bind_lease_preparation");
        let bind = item
            .container
            .bind
            .as_ref()
            .map(|bind| bind.start(self, spec["uid"].as_u64()))
            .transpose()?;
        drop(mounts);
        let bound_spec = bind.as_ref().map(|lease| {
            let mut spec = spec.clone();
            spec["binds"] = json!(lease.bindings());
            spec
        });
        let initial_files = item.state().initial_files.clone();
        let queue = timing::Span::new(&item.container.id, generation, "guest_channel_wait");
        let mut native = self.native.lock().unwrap();
        drop(queue);
        let launch = timing::Span::new(&item.container.id, generation, "guest_launch_request");
        let admitted = native.begin(bound_spec.as_ref().unwrap_or(spec), &initial_files);
        drop(launch);
        drop(native);
        let initial_files_pending = !initial_files.is_empty();
        drop(initial_files);
        if admitted.as_ref().is_err_and(namespace_rejection) {
            return Ok(Terminal {
                code: 125,
                stdout: Vec::new(),
                stderr: Vec::new(),
                delivery_error: None,
                witness: json!({"cleanup":"not_admitted", "namespace_unavailable":true}),
            });
        }
        let mut result = admitted.and_then(|mut admitted| {
            item.state().native_handle = Some(admitted.state["handle"].clone());
            item.changed.notify_all();
            let result =
                wait_for_native(self, &mut admitted, item, generation, initial_files_pending);
            self.native.lock().unwrap().finish(admitted, result.is_ok());
            result
        });
        if let Some(bind) = bind {
            bind.finish()?;
            if let Ok(terminal) = &mut result {
                terminal.witness["bind_cleanup"] = json!("complete");
            }
        }
        result
    }

    fn retire(&self, ledger: &mut Ledger, item: &Arc<Item>, state: &mut Lifecycle) {
        state.initial_files.clear();
        drop(item.published.lock().unwrap().take());
        state.removed = true;
        ledger
            .active
            .retain(|candidate| !Arc::ptr_eq(candidate, item));
        if ledger.history.len() == 16 {
            ledger.history.pop_back();
        }
        ledger.history.push_front(item.clone());
        self.event(ledger, "destroy", item, None);
        item.changed.notify_all();
    }

    fn stop(&self, item: &Arc<Item>, signal: u8, grace: u64) -> Result<bool, Rejected> {
        let _control = item.control.lock().unwrap();
        if item.state().paused {
            return Err(Rejected(409, "cannot stop a paused container".into()));
        }
        let cancelled = self.mark_stopped(item)?;
        self.stop_generation(item, signal, grace)
            .map(|stopped| stopped || cancelled)
    }

    fn mark_stopped(&self, item: &Item) -> Result<bool, Rejected> {
        let mut ledger = self.ledger.lock().unwrap();
        let mut state = item.state();
        self.stop_restart_policy(&mut ledger, item, &mut state)
    }

    fn stop_restart_policy(
        &self,
        ledger: &mut Ledger,
        item: &Item,
        state: &mut Lifecycle,
    ) -> Result<bool, Rejected> {
        if !state.started
            || state.removed
            || item.container.restart_policy == restart_policy::Policy::No
        {
            return Ok(false);
        }
        let mut records = ledger.saved_containers.clone();
        let record = records
            .get_mut(&item.container.id)
            .ok_or_else(|| Rejected::internal("restart policy lost its retained record"))?;
        record.manually_stopped = true;
        self.publish_containers(ledger, records)?;
        state.manually_stopped = true;
        let was_restarting = std::mem::take(&mut state.restarting);
        item.changed.notify_all();
        Ok(was_restarting)
    }

    fn stop_generation(&self, item: &Item, signal: u8, grace: u64) -> Result<bool, Rejected> {
        {
            let state = item.state();
            if state.removed {
                return Err(Rejected(404, "container was removed".into()));
            }
            if let Some(error) = &state.error {
                return Err(Rejected::internal(error));
            }
            if state.paused {
                return Err(Rejected(
                    409,
                    "unpause the container before stopping it".into(),
                ));
            }
            if !state.started || state.terminal.is_some() {
                return Ok(false);
            }
        }
        let finished = |state: &Lifecycle| state.terminal.is_some() || state.error.is_some();
        let termination = item
            .request_stop(signal, grace)
            .and_then(|timeout| item.wait_for(finished, timeout.as_secs()).ok());
        let state = match termination {
            Some(state) => state,
            None => {
                item.container.cancel.store(KILL, Ordering::Release);
                item.wait_for(finished, 5)?
            }
        };
        if let Some(error) = &state.error {
            return Err(Rejected::internal(error));
        }
        Ok(true)
    }

    fn restart(self: &Arc<Self>, item: &Arc<Item>, signal: u8, grace: u64) -> Result<(), Rejected> {
        let _control = item.control.lock().unwrap();
        if item.container.auto_remove {
            return Err(Rejected::bad("restart requires a retained container"));
        }
        self.mark_stopped(item)?;
        self.stop_generation(item, signal, grace)?;
        self.submit(item, true)?;
        Self::wait_for_network_start(item)
    }

    fn remove(&self, item: &Arc<Item>, force: bool) -> Result<(), Rejected> {
        self.remove_container(item, Removal::Explicit { force })
            .map(|_| ())
    }

    // A prune (no explicit removal request) skips containers that started,
    // restarted or disappeared between discovery and taking the control lock.
    fn remove_container(&self, item: &Arc<Item>, mode: Removal) -> Result<Option<u64>, Rejected> {
        let _control = item.control.lock().unwrap();
        let mut cancelled = false;
        loop {
            let mut ledger = self.ledger.lock().unwrap();
            let mut state = item.state();
            if mode == Removal::Prune {
                if ledger.closing || ledger.poisoned {
                    return Err(Rejected(409, "native OCI state is unresolved".into()));
                }
                if state.removed || !matches!(state.status(), "created" | "exited") {
                    return Ok(None);
                }
            }
            if state.removed {
                if cancelled {
                    return Ok(None);
                }
                return Err(Rejected(404, "container was already removed".into()));
            }
            if state.error.is_some() {
                return Err(Rejected::internal("guest cleanup is unresolved"));
            }
            if !state.started || state.terminal.is_some() {
                let bytes = self.remove_saved_container(
                    &mut ledger,
                    &item.container.id,
                    mode == Removal::Prune,
                )?;
                self.retire(&mut ledger, item, &mut state);
                drop(state);
                self.collect_retired_image(&mut ledger, item.container.image.target());
                self.collect_removed_platform(&mut ledger, &item.container.image.manifest);
                return Ok(Some(bytes));
            }
            if !matches!(mode, Removal::Explicit { force: true }) {
                return Err(Rejected(409, "container is running".into()));
            }
            if state.paused {
                drop(state);
                drop(ledger);
                self.change_pause(item, false)?;
                continue;
            }
            self.stop_restart_policy(&mut ledger, item, &mut state)?;
            item.container.cancel.store(KILL, Ordering::Release);
            cancelled = true;
            drop(state);
            drop(ledger);
            drop(item.wait_for(
                |state| state.terminal.is_some() || state.error.is_some(),
                35,
            )?);
        }
    }

    fn shutdown(&self, guest_available: bool) {
        let mut pending = Vec::new();
        let workers = {
            let mut ledger = self.ledger.lock().unwrap();
            ledger.closing = true;
            self.event_changed.notify_all();
            let start = Instant::now();
            for item in &ledger.active {
                if let Some(grace) = item.begin_shutdown(guest_available) {
                    pending.push((start + grace, item.clone()));
                }
            }
            std::mem::take(&mut ledger.workers)
        };
        // Signal all workloads first. Workers need the ledger to publish
        // their exit, and no service should inherit another's grace period.
        pending.sort_unstable_by_key(|(deadline, _)| *deadline);
        for (deadline, item) in pending {
            let (state, _) = item
                .changed
                .wait_timeout_while(
                    item.state(),
                    deadline.saturating_duration_since(Instant::now()),
                    |s| s.is_live(),
                )
                .unwrap();
            if state.is_live() {
                item.container.cancel.store(KILL, Ordering::Release);
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
        let ledger = self.ledger.lock().unwrap();
        for item in &ledger.active {
            drop(item.published.lock().unwrap().take());
        }
    }
}

#[cfg(test)]
mod create_tests {
    use super::*;

    #[test]
    fn only_recoverable_image_pressure_retries_idle_roots() {
        for (code, retry, status) in [
            (LAYER_STORE_FULL, true, 507),
            (IMAGE_STORAGE_FULL, false, 507),
            ("capacity", true, 500),
            ("layer_preparation_failed", false, 500),
        ] {
            let error = anyhow::Error::new(WireError::PeerError(code.into())).context("layer");
            assert_eq!(image_capacity(&error), retry);
            let reply = Rejected::guest(error);
            assert_eq!(reply.0, status);
            assert_eq!(reply.1.contains("quota"), code == LAYER_STORE_FULL);
        }
        assert!(!image_capacity(&anyhow::anyhow!("capacity")));
    }

    fn installed_owner(root: &Path) -> Owner {
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        let diff = format!("sha256:{}", "d".repeat(64));
        let config = format!("sha256:{}", "c".repeat(64));
        let status = json!({"disk_image_store":true, "installed_images":[
            {"config_digest":config,"package_digest":format!("layer:{diff}")}
        ]});
        let store = registry::Store::open(root.to_owned(), root, None, false, &status).unwrap();
        let image = request::Image::new(
            format!("boot@sha256:{}", "a".repeat(64)),
            &json!({"config_digest":format!("sha256:{}", "b".repeat(64)), "process":{}}),
        )
        .unwrap();
        let native = Native {
            mapped_ids: true,
            pool: vec![],
            peer_directory: root.to_owned(),
            identity: session::Identity {
                vcpu_count: 2,
                memory_mib: 2048,
                pid: std::process::id() as libc::pid_t,
                image_digest: image.config_digest.clone(),
            },
            key: [0; 32],
            boot: "local-test".into(),
            sequence: 0,
            pending: BTreeMap::new(),
            broken: false,
            supervisor_pid: None,
            explicit_lan_bindings: false,
        };
        let mut owner = Owner::new(image, native, Some(store), None, false, None, None).unwrap();
        owner.layer_store = true;
        owner
    }

    #[test]
    fn registry_worker_liveness_tracks_failures_exits_and_restarts() {
        let mut state = Lifecycle::default();
        assert!(!state.is_live());
        state.started = true;
        assert!(state.is_live());
        state.error = Some("launch failed".into());
        assert!(!state.is_live());
        state.error = None;
        state.terminal = Some(Arc::new(Terminal {
            code: 0,
            stdout: vec![],
            stderr: vec![],
            witness: Value::Null,
            delivery_error: None,
        }));
        assert!(!state.is_live());
        state.terminal = None;
        assert!(state.is_live());
        state.removed = true;
        assert!(!state.is_live());
    }

    #[test]
    fn idle_registry_workers_join_on_drop_without_a_container_event() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let owner = Arc::new(installed_owner(&root));
        let relay = build_registry::Relay::start(&owner, false).unwrap();
        drop(relay);
        assert_eq!(Arc::strong_count(&owner), 1);
    }

    fn stage(root: &Path, suffix: &str) -> PathBuf {
        let dir = root.join("images").join(suffix);
        fs::create_dir(&dir).unwrap();
        let receipt = dir.join("receipt.json");
        let data = json!({
            "manifest_digest": format!("sha256:{suffix}"),
            "config_digest": format!("sha256:{}", "c".repeat(64)),
            "platform":"linux/arm64", "diff_ids":[format!("sha256:{}", "d".repeat(64))],
            "process":{"Cmd":["/bin/true"],"Entrypoint":[],"Env":[],"WorkingDir":"/","User":""}
        });
        fs::write(&receipt, serde_json::to_vec(&data).unwrap()).unwrap();
        receipt
    }

    #[test]
    fn disconnected_subscribers_release_unstarted_and_restarting_generations() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let owner = installed_owner(&root);
        stage(&root, &"1".repeat(64));
        let item = owner
            .create_item(
                None,
                json!({
                    "Image":"1111", "OpenStdin":true,
                    "HostConfig":{"NetworkMode":"none","AutoRemove":true}
                }),
                None,
            )
            .unwrap();
        let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        drop(client);
        let disconnected = || http::client_disconnected(&server);
        assert!(item.next_update(item.state(), disconnected).is_none());
        for generation in [0, 1] {
            assert!(!workload_input::relay(
                &owner,
                &item,
                generation,
                io::empty(),
                None,
                disconnected
            )
            .unwrap());
        }
        assert_eq!(item.container.cancel.load(Ordering::Acquire), 0);
    }

    #[test]
    fn shutdown_signals_live_services_together_without_marking_manual_stops() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let owner = installed_owner(&root);
        stage(&root, &"1".repeat(64));
        let create = |timeout, signal: &str| {
            let config = json!({
                "Image":"1111", "StopTimeout":timeout, "StopSignal":signal,
                "HostConfig":{"NetworkMode":"none","AutoRemove":true}
            });
            owner.create_item(None, config, None).unwrap()
        };
        let slow = create(1, "SIGTERM");
        let service = create(30, "SIGUSR1");
        let pending = create(1, "SIGTERM");
        slow.state().started = true;
        service.state().started = true;
        thread::scope(|scope| {
            let shutdown = scope.spawn(|| owner.shutdown(true));
            let mut state = service
                .wait_for(|_| service.container.cancel.load(Ordering::Acquire) != 0, 2)
                .unwrap();
            assert_eq!(service.container.cancel.load(Ordering::Acquire), 10);
            assert_eq!(slow.container.cancel.load(Ordering::Acquire), TERM);
            assert!(!state.manually_stopped);
            state.terminal = Some(Arc::new(Terminal {
                code: 42,
                stdout: vec![],
                stderr: vec![],
                delivery_error: None,
                witness: Value::Null,
            }));
            service.changed.notify_all();
            drop(state);
            shutdown.join().unwrap();
        });
        assert_eq!(service.container.cancel.load(Ordering::Acquire), 10);
        assert_eq!(service.state().terminal.as_ref().unwrap().code, 42);
        assert_eq!(slow.container.cancel.load(Ordering::Acquire), KILL);
        assert_eq!(pending.container.cancel.load(Ordering::Acquire), 0);
        assert!(pending.state().error.is_some());
    }

    #[test]
    fn shutdown_bounds_grace_and_preserves_an_in_flight_stop() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let owner = installed_owner(&root);
        stage(&root, &"1".repeat(64));
        let item = owner
            .create_item(
                None,
                json!({
                    "Image":"1111", "StopTimeout":30,
                    "HostConfig":{"NetworkMode":"none","AutoRemove":true}
                }),
                None,
            )
            .unwrap();
        item.state().started = true;
        assert_eq!(item.request_stop(2, 3), Some(Duration::from_secs(3)));
        assert_eq!(item.begin_shutdown(true), Some(Duration::from_secs(10)));
        assert_eq!(item.container.cancel.load(Ordering::Acquire), 2);
        assert_eq!(item.request_stop(TERM, 0), None);
        assert_eq!(item.begin_shutdown(true), None);
        assert_eq!(item.container.cancel.load(Ordering::Acquire), KILL);
        for (guest_available, paused) in [(true, true), (false, false)] {
            item.container.cancel.store(0, Ordering::Release);
            item.state().paused = paused;
            assert_eq!(item.begin_shutdown(guest_available), None);
            assert_eq!(item.container.cancel.load(Ordering::Acquire), KILL);
        }
    }

    #[test]
    fn installed_image_resolution_is_scoped_to_one_create() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let owner = installed_owner(&root);
        let suffix = "1".repeat(64);
        let receipt = stage(&root, &suffix);
        let config = json!({"Image":"1111", "HostConfig":{"NetworkMode":"none","AutoRemove":true}});
        let item = owner.create_item(None, config.clone(), None).unwrap();
        assert_eq!(item.container.image.manifest, format!("sha256:{suffix}"));
        assert_eq!(
            item.container.spec["image_digest"],
            format!("sha256:{}", "c".repeat(64))
        );

        stage(&root, &format!("1111{}", "2".repeat(60)));
        assert!(matches!(owner.create_item(None, config.clone(), None),
            Err(Rejected(404, message)) if message == "ambiguous image ID"));

        let mut data: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        data["diff_ids"][0] = json!(format!("sha256:{}", "e".repeat(64)));
        fs::write(receipt, serde_json::to_vec(&data).unwrap()).unwrap();
        let mut config = config;
        config["Image"] = json!(suffix);
        assert!(matches!(owner.create_item(None, config, None),
            Err(Rejected(500, message)) if message.contains("different layer history")));
    }

    #[test]
    fn published_snapshot_can_be_rolled_back_without_losing_retained_records() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut owner = installed_owner(&root);
        owner.retain_containers = true;
        stage(&root, &"1".repeat(64));
        let config = json!({"Image":"1111", "HostConfig":{"NetworkMode":"none"}});
        let item = owner.create_item(None, config, None).unwrap();
        let id = &item.container.id;
        let mut ledger = owner.ledger.lock().unwrap();
        let mut records = ledger.saved_containers.clone();
        records.get_mut(id).unwrap().started_at = Some(events::daemon_time().unwrap());
        let previous = owner.publish_containers(&mut ledger, records).unwrap();
        assert!(container_store::load(&root).unwrap()[id]
            .started_at
            .is_some());
        assert!(previous[id].started_at.is_none());
        owner.publish_containers(&mut ledger, previous).unwrap();
        assert!(container_store::load(&root).unwrap()[id]
            .started_at
            .is_none());
        assert!(ledger.saved_containers[id].started_at.is_none());
    }

    #[test]
    fn installed_tag_still_checks_platform_visibility() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let owner = installed_owner(&root);
        let suffix = "1".repeat(64);
        stage(&root, &suffix);
        let manifest = format!("sha256:{suffix}");
        let target = format!("{}@{manifest}", archive::LOCAL);
        {
            let mut ledger = owner.ledger.lock().unwrap();
            ledger.tags.insert("app", "latest", target.clone()).unwrap();
            ledger
                .tags
                .mark_platform_removed(
                    &manifest,
                    image::RemovedPlatform {
                        media_type: public_registry::IMAGE_MANIFEST.into(),
                        size: 1,
                    },
                )
                .unwrap();
        }
        let config = json!({"Image":"app", "HostConfig":{"NetworkMode":"none"}});
        let (ledger, installed) = owner
            .prepare_create_image("test", "app", false, None, None)
            .unwrap();
        assert_eq!(installed.as_ref().unwrap().metadata.reference, target);
        assert!(
            matches!(owner.process(&ledger, &config, false, None, installed),
            Err(Rejected(404, message)) if message == "image is not staged")
        );
    }
}
