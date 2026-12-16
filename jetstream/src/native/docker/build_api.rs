//! Translate a bounded Docker archive build into the private Buildx driver.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{atomic::Ordering, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use serde_json::json;

use super::managed_companion::Companion;
use super::{buildkit, image, private_directory, Owner, Rejected, STOP};

pub(super) const CONTEXT_LIMIT: usize = 32 * 1024 * 1024;
const CONTEXT_ENTRIES: usize = 4096;
const LOG_LIMIT: u64 = 16 * 1024;
const COMMAND_LIMIT: Duration = Duration::from_secs(180);

pub(super) struct Client {
    docker: PathBuf,
    config: PathBuf,
    host: String,
    building: Mutex<()>,
    pub(super) gateway: Option<Gateway>,
}

pub(super) struct Gateway {
    program: PathBuf,
    docker: PathBuf,
    config: PathBuf,
    native_socket: PathBuf,
    pub(super) seed: PathBuf,
    worker: Mutex<Option<Worker>>,
}

const PRIVATE_WORKER_PREFIX: &str = "buildx_buildkit_conjet-cache-";

pub(super) fn private_worker_name(name: &str) -> bool {
    name.strip_prefix(PRIVATE_WORKER_PREFIX)
        .and_then(|suffix| suffix.strip_suffix('0'))
        .is_some_and(|nonce| {
            nonce.len() == 16 && nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

pub(super) fn private_cache_name(name: &str) -> bool {
    name.strip_suffix("_state").is_some_and(private_worker_name)
}

struct Worker {
    identity: Option<String>,
    companion: Option<Companion>,
    connections: usize,
    idle_since: Instant,
}

pub(super) struct GatewayLease<'a>(&'a Gateway);

impl Drop for GatewayLease<'_> {
    fn drop(&mut self) {
        let mut state = self.0.worker.lock().unwrap();
        if let Some(worker) = state.as_mut() {
            worker.connections -= 1;
            worker.idle_since = Instant::now();
        }
    }
}

impl Gateway {
    pub(super) fn connect<'a>(
        &'a self,
        owner: &std::sync::Arc<Owner>,
        peer: &UnixStream,
    ) -> Result<(GatewayLease<'a>, UnixStream), Rejected> {
        let mut state = self.worker.lock().unwrap();
        if STOP.load(Ordering::Acquire) {
            return Err(Rejected(503, "native Docker is stopping".into()));
        }
        if let Some(worker) = state.as_mut() {
            if let Some(companion) = &worker.companion {
                match companion.connect() {
                    Ok(stream) => {
                        worker.connections += 1;
                        return Ok((GatewayLease(self), stream));
                    }
                    Err(_) if worker.connections > 0 => {
                        return Err(Rejected(
                            503,
                            "default BuildKit companion disconnected".into(),
                        ));
                    }
                    Err(_) => {}
                }
            }
            worker.remove(owner)?;
            *state = None;
        }

        match owner.inspect_image(buildkit::IMAGE) {
            Ok(_) => {}
            Err(Rejected(404, _)) => {
                let ledger = owner.ledger.lock().unwrap();
                let store = owner.image_store(&ledger)?;
                store
                    .seed_layout(
                        &self.seed,
                        buildkit::IMAGE,
                        conjet_launch_service::spec::BUILDKIT_CONFIG,
                    )
                    .map_err(|error| {
                        Rejected::internal(format!("stage the default BuildKit image: {error:#}"))
                    })?;
            }
            Err(error) => return Err(error),
        }
        let profile = self
            .native_socket
            .parent()
            .ok_or_else(|| Rejected::internal("missing native Docker profile"))?;
        let directory = tempfile::Builder::new()
            .prefix("bk")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(profile)
            .map_err(|error| Rejected::internal(error.to_string()))?;
        let name = self.worker_name(owner)?;
        *state = Some(Worker {
            identity: None,
            companion: None,
            connections: 0,
            idle_since: Instant::now(),
        });
        let worker = state.as_mut().expect("default worker reserved");
        // This private builder owns a pinned image and volume. Use the same
        // admission and lifecycle as Docker's create/start endpoints directly.
        // Buildx's bootstrap also probes buildctl before the actual RPC dial.
        let start = (|| {
            if disconnected(peer) {
                return Err(Rejected(503, "BuildKit client disconnected".into()));
            }
            let item = owner.create_item(Some(&name), json!({
                "Image": buildkit::IMAGE,
                "Cmd": ["--allow-insecure-entitlement=network.host"],
                "HostConfig": {
                    "Init": true,
                    "Privileged": true,
                    "Mounts": [{"Type":"volume","Source":format!("{name}_state"),"Target":"/var/lib/buildkit"}]
                }
            }), None)?;
            worker.identity = Some(item.container.id.clone());
            owner.start(&item)?;
            if disconnected(peer) {
                return Err(Rejected(503, "BuildKit client disconnected".into()));
            }
            Ok(())
        })();
        if let Err(error) = start {
            worker.remove(owner)?;
            *state = None;
            return Err(error);
        }
        match Companion::start(&self.program, directory, |command, scratch| {
            command
                .env("HOME", &self.config)
                .arg("--native")
                .arg(&self.native_socket)
                .arg("--docker")
                .arg(&self.docker)
                .arg("--docker-config")
                .arg(&self.config)
                .arg("--worker")
                .arg(&name)
                .arg("--archive-root")
                .arg(scratch);
        }) {
            Ok((companion, stream)) => {
                worker.companion = Some(companion);
                worker.connections = 1;
                Ok((GatewayLease(self), stream))
            }
            Err(error) => {
                worker.remove(owner)?;
                *state = None;
                Err(Rejected(
                    503,
                    format!("start the default BuildKit companion: {error:#}"),
                ))
            }
        }
    }

    fn worker_name(&self, owner: &Owner) -> Result<String, Rejected> {
        let path = self.config.join("default-worker-id");
        let result = (|| -> anyhow::Result<String> {
            let nonce = if path.try_exists()? {
                let bytes = super::super::oci_stage::read_bounded(&self.config, &path, 16)?;
                std::str::from_utf8(&bytes)?.to_owned()
            } else {
                let nonce = super::hex(&super::random::<8>()?);
                let volume = format!("{PRIVATE_WORKER_PREFIX}{nonce}0_state");
                ensure!(
                    matches!(
                        super::volume::inspect(owner, &volume),
                        Err(Rejected(404, _))
                    ),
                    "new BuildKit cache name is occupied"
                );
                let mut file = tempfile::NamedTempFile::new_in(&self.config)?;
                file.write_all(nonce.as_bytes())?;
                file.as_file().sync_all()?;
                file.persist_noclobber(path)?;
                File::open(&self.config)?.sync_all()?;
                nonce
            };
            ensure!(
                nonce.len() == 16 && nonce.bytes().all(|c| c.is_ascii_hexdigit()),
                "invalid private BuildKit cache identifier"
            );
            Ok(format!("{PRIVATE_WORKER_PREFIX}{nonce}0"))
        })();
        result.map_err(|error| Rejected::internal(format!("default BuildKit cache: {error}")))
    }

    pub(super) fn expire(&self, owner: &Owner) -> Result<(), Rejected> {
        self.release_idle(owner, Duration::from_secs(3))
    }

    pub(super) fn release_idle(
        &self,
        owner: &Owner,
        minimum_idle: Duration,
    ) -> Result<(), Rejected> {
        let Ok(mut state) = self.worker.try_lock() else {
            return Ok(());
        };
        let Some(worker) = state.as_mut() else {
            return Ok(());
        };
        if worker.can_release(minimum_idle) {
            worker.idle_since = Instant::now();
            worker.remove(owner)?;
            *state = None;
        }
        Ok(())
    }

    pub(super) fn stop(&self, owner: &Owner) -> Result<(), Rejected> {
        let mut state = self.worker.lock().unwrap();
        if let Some(worker) = state.as_mut() {
            worker.remove(owner)?;
        }
        Ok(())
    }
}

impl Worker {
    fn can_release(&self, minimum_idle: Duration) -> bool {
        self.connections == 0 && self.idle_since.elapsed() >= minimum_idle
    }

    fn remove(&mut self, owner: &Owner) -> Result<(), Rejected> {
        drop(self.companion.take());
        if let Some(identity) = &self.identity {
            match owner.lookup(identity) {
                Ok(item) if item.container.id == *identity => {
                    owner.stop(&item, super::TERM, 5)?;
                    owner.remove(&item, false)?;
                }
                Err(Rejected(404, _)) => {}
                _ => {
                    return Err(Rejected::internal(
                        "default BuildKit worker ownership changed",
                    ))
                }
            }
        }
        // Worker processes are idle resources. The profile's cache volume lives
        // across worker and daemon generations until the user removes it.
        Ok(())
    }
}

pub(super) struct Options {
    tag: String,
    no_cache: bool,
}

impl Options {
    pub(super) fn parse(query: &BTreeMap<String, String>) -> Result<Self, Rejected> {
        if query
            .get("platform")
            .is_some_and(|platform| platform != "linux/arm64")
        {
            return Err(Rejected::bad(
                "only Linux ARM64 Docker builds are supported",
            ));
        }
        if !query.iter().all(|(key, value)| match key.as_str() {
            "dockerfile" => value == "Dockerfile",
            "networkmode" => value == "none",
            "version" => value == "1",
            "rm" | "forcerm" => matches!(value.as_str(), "1" | "true"),
            "nocache" => matches!(value.as_str(), "0" | "1" | "true" | "false"),
            "platform" | "t" => true,
            _ => false,
        }) {
            return Err(Rejected::bad("unsupported native Docker build option"));
        }
        let tag = query
            .get("t")
            .ok_or_else(|| Rejected::bad("native build requires a local tag"))?;
        let tag = image::Tags::key(tag);
        let (repository, version) = tag
            .rsplit_once(':')
            .filter(|(_, version)| !version.is_empty())
            .ok_or_else(|| Rejected::bad("invalid native Docker build tag"))?;
        image::Tags::default().insert(repository, version, String::new())?;
        Ok(Self {
            tag: tag.into_owned(),
            no_cache: query
                .get("nocache")
                .is_some_and(|value| matches!(value.as_str(), "1" | "true")),
        })
    }
}

impl Client {
    pub(super) fn new(
        docker: PathBuf,
        config: PathBuf,
        socket: &Path,
        root: &Path,
        companion: Option<(PathBuf, PathBuf)>,
    ) -> anyhow::Result<Self> {
        private_directory(&config, root)?;
        ensure!(
            docker.is_absolute() && docker.is_file(),
            "expected a local Docker executable"
        );
        let docker = docker.canonicalize()?;
        let socket = socket.to_str().context("invalid private Docker endpoint")?;
        if let Some((_, seed)) = &companion {
            private_directory(seed, root)?;
        }
        Ok(Self {
            docker: docker.clone(),
            config: config.clone(),
            host: format!("unix://{socket}"),
            building: Mutex::new(()),
            gateway: companion.map(|(program, seed)| Gateway {
                program,
                docker: docker.clone(),
                config: config.clone(),
                native_socket: PathBuf::from(socket),
                seed,
                worker: Mutex::new(None),
            }),
        })
    }

    fn invoke(&self, args: &[&str], client: Option<&UnixStream>) -> anyhow::Result<String> {
        let mut command = Command::new(&self.docker);
        command.env_clear();
        let mut process = command
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.config)
            .env("TMPDIR", &self.config)
            .env("DOCKER_HOST", &self.host)
            .env("DOCKER_API_VERSION", "1.44")
            .args([
                "--config",
                self.config.to_str().context("invalid Docker config path")?,
                "buildx",
            ])
            .args(args)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("start the private Buildx client")?;
        let drain = |mut pipe: Box<dyn Read + Send>| {
            thread::spawn(move || -> io::Result<Vec<u8>> {
                let mut log = Vec::new();
                (&mut pipe).take(LOG_LIMIT).read_to_end(&mut log)?;
                io::copy(&mut pipe, &mut io::sink())?;
                Ok(log)
            })
        };
        let stdout = drain(Box::new(
            process.stdout.take().expect("piped Buildx stdout"),
        ));
        let stderr = drain(Box::new(
            process.stderr.take().expect("piped Buildx stderr"),
        ));
        let deadline = Instant::now() + COMMAND_LIMIT;
        let status = loop {
            if let Some(status) = process.try_wait()? {
                break Ok(status);
            }
            if Instant::now() >= deadline
                || (client.is_some_and(disconnected))
                || (client.is_some() && STOP.load(Ordering::Acquire))
            {
                // Docker starts the Buildx plug-in in the same process group.
                let group = -(process.id() as i32);
                unsafe { libc::kill(group, libc::SIGINT) };
                let grace = Instant::now() + Duration::from_secs(3);
                while process.try_wait()?.is_none() && Instant::now() < grace {
                    thread::sleep(Duration::from_millis(25));
                }
                unsafe { libc::kill(group, libc::SIGKILL) };
                process.wait()?;
                break Err(anyhow::anyhow!("private Docker build cancelled or expired"));
            }
            thread::sleep(Duration::from_millis(25));
        };
        let stdout = stdout
            .join()
            .map_err(|_| anyhow::anyhow!("Buildx output reader failed"))??;
        let stderr = stderr
            .join()
            .map_err(|_| anyhow::anyhow!("Buildx error reader failed"))??;
        let stderr = String::from_utf8_lossy(&stderr);
        ensure!(status?.success(), "Buildx failed: {}", stderr.trim());
        Ok(String::from_utf8_lossy(&stdout).into_owned())
    }

    pub(super) fn build(
        &self,
        owner: &Owner,
        context: File,
        options: Options,
        client: &UnixStream,
    ) -> Result<Vec<u8>, Rejected> {
        let _lock = self
            .building
            .try_lock()
            .map_err(|_| Rejected(409, "another native API build is active".into()))?;
        {
            let ledger = owner.ledger.lock().unwrap();
            // Worker creation enforces capacity and the single BuildKit slot.
            // Unrelated containers retain their immutable roots across load_archive.
            if ledger.closing || ledger.poisoned {
                return Err(Rejected(409, "native OCI state is unresolved".into()));
            }
        }
        let root = owner
            .archive_root
            .as_ref()
            .ok_or_else(|| Rejected::internal("missing private build archive directory"))?;
        let scratch =
            tempfile::tempdir_in(root).map_err(|error| Rejected::internal(error.to_string()))?;
        let input = scratch.path().join("context");
        std::fs::create_dir(&input).map_err(|error| Rejected::internal(error.to_string()))?;
        unpack(context, &input).map_err(|error| Rejected::bad(format!("{error:#}")))?;
        let input = input.to_str().expect("private scratch path is UTF-8");
        let nonce = super::random::<8>().map_err(|error| Rejected::internal(error.to_string()))?;
        let builder = format!("conjet-api-{}", super::hex(&nonce));
        let worker = format!("buildx_buildkit_{builder}0");
        let image = format!("image={}", buildkit::IMAGE);
        let archive = scratch.path().join("result.tar");
        let output = format!("type=docker,dest={}", archive.display());
        let create = self.invoke(
            &[
                "create",
                "--name",
                &builder,
                "--driver",
                "docker-container",
                "--driver-opt",
                &image,
            ],
            Some(client),
        );
        let created = create.is_ok();
        let solve = create.and_then(|_| {
            // Buildx bootstraps the selected worker on demand during the solve.
            let mut args = vec![
                "build",
                "--builder",
                &builder,
                "--platform",
                "linux/arm64",
                "--network",
                "none",
                "--progress",
                "plain",
                "--tag",
                &options.tag,
                "--output",
                &output,
            ];
            if options.no_cache {
                args.push("--no-cache");
            }
            args.push(input);
            self.invoke(&args, Some(client))
        });
        let cleanup = self.invoke(&["rm", &builder], None);
        let worker_present = owner
            .lookup(&worker)
            .is_ok_and(|item| !item.state().removed);
        let cache_present = !matches!(
            super::volume::inspect(owner, &(worker + "_state")),
            Err(Rejected(404, _))
        );
        if worker_present || cache_present {
            let solve_error = solve
                .as_ref()
                .err()
                .map(|error| format!("; solve: {error:#}"));
            let cleanup_error = cleanup
                .as_ref()
                .err()
                .map(|error| format!("; cleanup: {error:#}"));
            return Err(Rejected::internal(format!(
                "native API build left resources active (worker: {worker_present}, cache: {cache_present}){}{}",
                solve_error.as_deref().unwrap_or_default(),
                cleanup_error.as_deref().unwrap_or_default()
            )));
        }
        if created {
            cleanup.map_err(|error| Rejected::internal(format!("{error:#}")))?;
        }
        if solve.is_ok() {
            let file =
                File::open(&archive).map_err(|error| Rejected::internal(error.to_string()))?;
            if file.metadata().map_or(true, |metadata| {
                metadata.len() > super::archive::LIMIT as u64
            }) {
                return Err(Rejected(
                    413,
                    "native build export exceeds its bound".into(),
                ));
            }
            return owner.load_archive(&file, &[]);
        }
        let message = solve.unwrap_err().to_string();
        let mut failed = json!({"error":message,"errorDetail":{"message":message}})
            .to_string()
            .into_bytes();
        failed.push(b'\n');
        Ok(failed)
    }
}

fn unpack(context: File, directory: &Path) -> anyhow::Result<()> {
    let mut context = BufReader::new(context);
    let stream: Box<dyn Read> = if context.fill_buf()?.starts_with(b"\x1f\x8b") {
        Box::new(flate2::read::GzDecoder::new(context))
    } else {
        Box::new(context)
    };
    // Bound compressed inputs by their decoded size as well as their upload size.
    let mut archive = tar::Archive::new(stream.take(CONTEXT_LIMIT as u64 + 1));
    let mut paths = std::collections::BTreeSet::new();
    for (index, entry) in archive.entries()?.enumerate() {
        ensure!(
            index < CONTEXT_ENTRIES,
            "Docker build context has too many entries"
        );
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let path = entry.path()?;
        let mut clean = PathBuf::new();
        for component in path.components() {
            match component {
                Component::Normal(part) => clean.push(part),
                Component::CurDir => {}
                _ => anyhow::bail!("Docker build context contains a path outside its root"),
            }
        }
        if clean.as_os_str().is_empty() && kind.is_dir() {
            continue;
        }
        ensure!(
            kind.is_file() || kind.is_dir(),
            "Docker build context entry must be a file or directory"
        );
        if kind.is_dir() {
            // The launcher must be able to remove the context even when a
            // later archive entry or the build itself fails.
            ensure!(
                entry.header().mode()? & 0o700 == 0o700,
                "Docker build context directories require owner access"
            );
        }
        ensure!(
            paths.insert(clean),
            "Docker build context contains a duplicate path"
        );
        ensure!(
            entry.unpack_in(directory)?,
            "Docker build context entry escaped its root"
        );
    }
    ensure!(
        directory.join("Dockerfile").is_file(),
        "Docker build context is missing Dockerfile"
    );
    Ok(())
}

fn disconnected(client: &UnixStream) -> bool {
    let mut poll = libc::pollfd {
        fd: client.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    if unsafe { libc::poll(&mut poll, 1, 0) } <= 0 {
        return false;
    }
    if poll.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        let _ = client.shutdown(Shutdown::Both);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_worker_can_reclaim_only_an_idle_default_slot() {
        let mut worker = Worker {
            identity: None,
            companion: None,
            connections: 1,
            idle_since: Instant::now(),
        };
        assert!(!worker.can_release(Duration::ZERO));
        worker.connections = 0;
        assert!(!worker.can_release(Duration::from_secs(3)));
        assert!(worker.can_release(Duration::ZERO));
    }

    #[test]
    fn default_buildkit_reserves_only_generated_worker_and_cache_names() {
        let worker = "buildx_buildkit_conjet-cache-0123456789abcdef0";
        let cache = format!("{worker}_state");
        assert!(private_worker_name(worker));
        assert!(private_cache_name(&cache));
        assert!(!private_worker_name(&cache));
        assert!(!private_cache_name(worker));
        for user in [
            "buildx_buildkit_conjet-cache-123456abcdef0",
            "buildx_buildkit_conjet-cache-my-builder0",
            "buildx_buildkit_conjet-cache-0123456789abcdef1",
        ] {
            assert!(!private_worker_name(user));
            assert!(!private_cache_name(&format!("{user}_state")));
        }
    }

    #[test]
    fn only_accepts_local_archive_builds_with_isolated_network() {
        let mut query = BTreeMap::from([
            ("t".into(), "local/fixture".into()),
            ("networkmode".into(), "none".into()),
        ]);
        assert_eq!(Options::parse(&query).unwrap().tag, "local/fixture:latest");
        query.insert("networkmode".into(), "host".into());
        assert!(Options::parse(&query).is_err());
        query.remove("networkmode");
        query.insert("remote".into(), "https://example.org/context.tar".into());
        assert!(Options::parse(&query).is_err());
    }

    #[test]
    fn build_upload_admits_regular_files_and_rejects_a_link() {
        use std::io::Seek;

        let make_archive = |add_link: bool| {
            let file = tempfile::tempfile().unwrap();
            let mut archive = tar::Builder::new(file);
            let contents = b"FROM scratch\n";
            let mut header = tar::Header::new_ustar();
            header.set_size(contents.len() as u64);
            header.set_mode(0o644);
            archive
                .append_data(&mut header, "Dockerfile", &contents[..])
                .unwrap();
            if add_link {
                let mut header = tar::Header::new_ustar();
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_mode(0o777);
                header.set_size(0);
                archive
                    .append_link(&mut header, "link", "Dockerfile")
                    .unwrap();
            }
            let mut file = archive.into_inner().unwrap();
            file.rewind().unwrap();
            file
        };
        let directory = tempfile::tempdir().unwrap();
        unpack(make_archive(false), directory.path()).unwrap();
        assert_eq!(
            std::fs::read(directory.path().join("Dockerfile")).unwrap(),
            b"FROM scratch\n"
        );
        let rejected = tempfile::tempdir().unwrap();
        assert!(unpack(make_archive(true), rejected.path()).is_err());
        assert!(!rejected.path().join("link").exists());
    }

    #[test]
    fn build_upload_rejects_a_directory_that_would_prevent_cleanup() {
        use std::io::Seek;

        let mut archive = tar::Builder::new(tempfile::tempfile().unwrap());
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(0o500);
        header.set_size(0);
        archive
            .append_data(&mut header, "locked", io::empty())
            .unwrap();
        let mut file = archive.into_inner().unwrap();
        file.rewind().unwrap();
        let cleanup = tempfile::tempdir().unwrap();
        assert!(unpack(file, cleanup.path()).is_err());
        assert!(!cleanup.path().join("locked").exists());
    }
}
