use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use conjet_launch_service::handshake::{hex, random};
use conjet_launch_service::socket::Stream;
use conjet_launch_service::spec::{BindMount, BIND_FILE_LIMIT};
use serde_json::{json, Value};

use super::{private_directory, project_bind::Grant, Owner, Rejected};

pub(super) const DIRECTORY: libc::c_int = libc::O_CLOEXEC | libc::O_DIRECTORY | libc::O_NOFOLLOW;

pub(super) struct Root {
    path: PathBuf,
    directory: File,
    shared: Vec<(PathBuf, File, bool)>,
    projects: Option<bool>,
}

impl Root {
    pub(super) fn open(path: PathBuf, root: &Path) -> anyhow::Result<Self> {
        private_directory(&path, root)?;
        let relative = path.strip_prefix(root)?;
        anyhow::ensure!(
            !relative.as_os_str().is_empty(),
            "bind root requires an owned scratch subdirectory"
        );
        let anchor = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(DIRECTORY)
            .open(root)?;
        let directory = descend(&anchor, relative)?;
        let metadata = directory.metadata()?;
        anyhow::ensure!(
            metadata.is_dir()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 == 0,
            "invalid host bind root identity"
        );
        Ok(Self {
            path,
            directory,
            shared: Vec::new(),
            projects: None,
        })
    }

    pub(super) fn share(
        mut self,
        path: PathBuf,
        read_only: bool,
        removable: bool,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            removable || !path.starts_with("/Volumes"),
            "shared folder requires enable_removable_host_mounts"
        );
        anyhow::ensure!(
            path != self.path && !self.shared.iter().any(|(root, _, _)| root == &path),
            "duplicate shared folder"
        );
        anyhow::ensure!(
            path.is_absolute() && path.parent().is_some() && path.canonicalize()? == path,
            "shared folder requires a canonical absolute non-root directory"
        );
        let mut dir = File::open("/")?;
        for part in path.strip_prefix("/")?.components() {
            let Component::Normal(name) = part else {
                anyhow::bail!("invalid shared folder path")
            };
            dir = open_at(&dir, &component(name)?, libc::O_RDONLY | DIRECTORY, 0)?;
        }
        let info = dir.metadata()?;
        anyhow::ensure!(
            info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o022 == 0,
            "shared folder must be owned by the current user without group or world write access"
        );
        self.shared.push((path, dir, read_only));
        Ok(self)
    }

    pub(super) fn allow_projects(&mut self, removable: bool) {
        self.projects = Some(removable);
    }

    fn resolve(
        &self,
        source: &Path,
        read_only: bool,
        client: Option<&UnixStream>,
        saved: &[Grant],
    ) -> Result<(File, Option<Grant>), Rejected> {
        if let Some(removable) = self.projects {
            if !source.starts_with(&self.path)
                && !self.shared.iter().any(|(p, _, _)| source.starts_with(p))
            {
                if self.shared.iter().any(|(p, _, _)| p.starts_with(source))
                    || self.path.starts_with(source)
                {
                    return Err(Rejected::bad("project bind overlaps a protected share"));
                }
                return Grant::open(source, read_only, removable, client, saved)
                    .map(|(file, grant)| (file, Some(grant)))
                    .map_err(|_| Rejected::bad(
                        "bind source must be in the local client's project or an approved shared folder",
                    ));
            }
        }
        self.source(source, read_only).map(|f| (f, None))
    }

    pub(super) fn source(&self, source: &Path, read_only: bool) -> Result<File, Rejected> {
        let authorized = self
            .shared
            .iter()
            .filter(|(path, _, _)| source.starts_with(path))
            .max_by_key(|(path, _, _)| path.components().count());
        // A nested profile-owned root is an explicit read-write authorization.
        let authorized = authorized.filter(|(path, _, _)| {
            !source.starts_with(&self.path)
                || path.components().count() > self.path.components().count()
        });
        let (root, anchor) = if let Some((path, directory, only_read)) = authorized {
            if *only_read && !read_only {
                return Err(Rejected::bad(
                    "shared folder only authorizes read-only mounts",
                ));
            }
            if source == path {
                return directory
                    .try_clone()
                    .map_err(|err| Rejected::internal(err.to_string()));
            }
            (path, directory)
        } else {
            (&self.path, &self.directory)
        };
        let path = source
            .strip_prefix(root)
            .map_err(|_| Rejected::bad("host bind source lies outside the configured root"))?;
        if path.as_os_str().is_empty() || path.as_os_str().len() > 1024 {
            return Err(Rejected::bad(
                "host bind requires a source below the configured root",
            ));
        }
        open_source(anchor, path, read_only).map_err(|_| Rejected::bad(
            "host bind requires an owned directory or a read-only regular file on the configured filesystem",
        ))
    }
}

pub(super) fn open_source(anchor: &File, path: &Path, read_only: bool) -> io::Result<File> {
    if path.as_os_str().len() > 1024 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let parent = descend(anchor, parent)?;
    let leaf = component(path.file_name().ok_or(io::ErrorKind::InvalidInput)?)?;
    let flags = if read_only {
        libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC
    } else {
        DIRECTORY
    };
    let source = open_at(&parent, &leaf, libc::O_RDONLY | flags, 0)?;
    let info = source.metadata()?;
    if info.dev() != parent.metadata()?.dev()
        || info.uid() != unsafe { libc::geteuid() }
        || !(info.is_dir()
            || (read_only && info.is_file() && info.nlink() == 1 && info.len() <= BIND_FILE_LIMIT))
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(source)
}

fn descend(anchor: &File, relative: &Path) -> io::Result<File> {
    let device = anchor.metadata()?.dev();
    let mut directory = anchor.try_clone()?;
    for segment in relative.components() {
        let Component::Normal(segment) = segment else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        directory = open_at(&directory, &component(segment)?, DIRECTORY, 0)?;
        if directory.metadata()?.dev() != device {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn teardown_requires_a_valid_guest_ack_even_after_a_queued_forget() {
        use std::io::Read;

        let root = tempfile::tempdir().unwrap();
        for valid in [true, false] {
            let (host, mut guest) = UnixStream::pair().unwrap();
            guest
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let session = Session::spawn(
                BindMount {
                    target: "/work".into(),
                    lease: "a".repeat(32),
                    read_only: true,
                    file: false,
                },
                File::open(root.path()).unwrap(),
                Stream::unix(host, None).unwrap(),
                None,
            )
            .unwrap();
            let responder = thread::spawn(move || {
                let mut signal = [0; 16];
                guest.read_exact(&mut signal).unwrap();
                assert_eq!(signal[0], 16);
                assert_eq!(signal[1..], [0; 15]);
                // FORGET has no reply. Its trailing bytes and the next
                // request may arrive in the same read.
                let mut frames = [0; 88];
                frames[0] = 48;
                frames[4] = 2;
                frames[48] = 40;
                frames[56] = u8::from(!valid);
                guest.write_all(&frames).unwrap();
            });
            assert_eq!(session.finish().is_ok(), valid);
            responder.join().unwrap();
        }
    }

    #[test]
    fn shares_cover_descendants_with_specific_permissions_and_no_symlink_escape() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let owned = base.join("owned");
        let shared = base.join("shared");
        let nested = shared.join("nested");
        for path in [&owned, &shared, &nested] {
            std::fs::create_dir(path).unwrap();
            std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .unwrap();
        }
        symlink(&owned, nested.join("escape")).unwrap();
        let root = Root::open(owned.clone(), &base)
            .unwrap()
            .share(shared.clone(), false, true)
            .unwrap()
            .share(nested.clone(), true, true)
            .unwrap();
        assert!(root.source(&shared, false).is_ok());
        assert!(root.source(&nested, true).is_ok());
        assert!(root.source(&nested, false).is_err());
        assert!(root.source(&nested.join("escape"), true).is_err());
        assert!(root.source(&nested.join("../"), true).is_err());
        assert!(root
            .source(&shared.with_extension("sibling"), true)
            .is_err());
        assert!(root.share(nested.clone(), true, true).is_err());
        assert!(Root::open(owned.clone(), &base)
            .unwrap()
            .share(PathBuf::from("/"), true, true)
            .is_err());
        assert!(Root::open(owned.clone(), &base)
            .unwrap()
            .share(base.join("missing"), true, true)
            .is_err());
        if base.starts_with("/Volumes") {
            assert!(Root::open(owned, &base)
                .unwrap()
                .share(shared, true, false)
                .is_err());
        }
    }

    #[test]
    fn compose_postgres_keeps_named_data_and_readonly_migrations() {
        let host = json!({"Binds": ["postgres_data:/var/lib/postgresql:rw"],
            "Mounts": [{"Type":"bind", "Source":"/project/infra/migrations",
                        "Target":"/docker-entrypoint-initdb.d","ReadOnly":true}]});
        let (binds, volumes) = super::split_requests(&host).unwrap();
        assert_eq!(binds["HostConfig"]["Mounts"], host["Mounts"]);
        assert_eq!(
            super::super::volume::requested(&volumes).unwrap()[0].name,
            Some("postgres_data")
        );
    }

    #[test]
    fn compose_binds_preserve_targets_and_reject_overlap_or_outside_sources() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        let base = path.join("binds");
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let root = Root::open(base.clone(), &path).unwrap();
        let mut binds = Vec::new();
        for name in ["data", "keys", "skills"] {
            let source = base.join(name);
            std::fs::create_dir(&source).unwrap();
            binds.push(format!("{}:/app/{name}:rw", source.display()));
        }
        let config = json!({"HostConfig":{"Binds":binds}});
        let binding = Binding::requested(&config, Some(&root), None, &[])
            .unwrap()
            .unwrap();
        assert_eq!(
            binding
                .metadata()
                .iter()
                .map(|m| m["Destination"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
            ["/app/data", "/app/keys", "/app/skills"]
        );
        let overlap = json!({"HostConfig":{"Binds":[binds[0], format!("{}:/app/data/nested:rw",base.join("keys").display())]}});
        assert!(Binding::requested(&overlap, Some(&root), None, &[]).is_err());
        let outside = json!({"HostConfig":{"Binds":[format!("{}:/app/data:rw",path.display())]}});
        assert!(Binding::requested(&outside, Some(&root), None, &[]).is_err());
    }

    #[test]
    fn regular_bind_sources_must_be_read_only_and_below_the_owned_root() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().canonicalize().unwrap();
        let base = path.join("binds");
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let root = Root::open(base.clone(), &path).unwrap();
        let source = base.join("owned");
        std::fs::write(&source, b"fixture").unwrap();
        assert!(root
            .source(&source, true)
            .unwrap()
            .metadata()
            .unwrap()
            .is_file());
        assert!(root.source(&source, false).is_err());
        let outside = path.join("outside");
        std::fs::write(&outside, b"outside canary").unwrap();
        assert!(root.source(&outside, true).is_err());
        let link = base.join("symlink");
        symlink(&outside, &link).unwrap();
        assert!(root.source(&link, true).is_err());
        let hard = base.join("hardlink");
        std::fs::hard_link(&outside, &hard).unwrap();
        assert!(root.source(&hard, true).is_err());
        assert!(root.source(&base.join("missing"), true).is_err());
    }

    #[test]
    fn exact_project_share_is_readonly_and_pinned_to_the_open_directory() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().canonicalize().unwrap();
        let owned = path.join("binds");
        let project = path.join("migrations");
        for dir in [&owned, &project] {
            std::fs::create_dir(dir).unwrap();
            std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
                .unwrap();
        }
        let root = Root::open(owned, &path)
            .unwrap()
            .share(project.clone(), true, true)
            .unwrap();
        let inode = root
            .source(&project, true)
            .unwrap()
            .metadata()
            .unwrap()
            .ino();
        assert!(root.source(&project, false).is_err());
        assert!(root.source(&path, true).is_err());
        std::fs::rename(&project, path.join("original")).unwrap();
        symlink(&path, &project).unwrap();
        assert_eq!(
            root.source(&project, true)
                .unwrap()
                .metadata()
                .unwrap()
                .ino(),
            inode
        );
    }

    #[test]
    fn binds_only_descriptor_relative_directories_on_the_configured_tree() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("owned")).unwrap();
        symlink(outside.path(), root.path().join("link")).unwrap();
        let anchor = File::open(root.path()).unwrap();
        assert!(descend(&anchor, Path::new("owned"))
            .unwrap()
            .metadata()
            .unwrap()
            .is_dir());
        assert!(descend(&anchor, Path::new("link")).is_err());
        assert!(descend(&anchor, Path::new("owned/../owned")).is_err());
        assert!(descend(&anchor, outside.path()).is_err());
    }
}

/// Separate the two Engine mount encodings before either backend validates its inputs.
pub(super) fn split_requests(host: &Value) -> Result<(Value, Value), Rejected> {
    let mut binds = json!({"HostConfig": {}});
    let mut volumes = binds.clone();
    for field in ["Binds", "Mounts"] {
        if host[field].is_null() {
            continue;
        }
        let entries = host[field]
            .as_array()
            .ok_or_else(|| Rejected::bad(format!("{field} must be an array")))?;
        let (host_paths, named): (Vec<_>, Vec<_>) = entries.iter().partition(|entry| {
            if field == "Binds" {
                entry.as_str().is_some_and(|value| value.starts_with('/'))
            } else {
                entry["Type"] == "bind"
            }
        });
        binds["HostConfig"][field] = json!(host_paths);
        volumes["HostConfig"][field] = json!(named);
    }
    Ok((binds, volumes))
}

pub(super) struct Binding(Vec<SingleBinding>);

impl Binding {
    pub(super) fn requested(
        data: &Value,
        root: Option<&Root>,
        client: Option<&UnixStream>,
        saved: &[Grant],
    ) -> Result<Option<Self>, Rejected> {
        let host = &data["HostConfig"];
        let mut mounts = host["Mounts"].as_array().cloned().unwrap_or_default();
        if let Some(binds) = host["Binds"].as_array() {
            for bind in binds {
                let fields: Vec<_> = bind
                    .as_str()
                    .ok_or_else(|| Rejected::bad("invalid host bind"))?
                    .split(':')
                    .collect();
                let (source, target, mode) = match fields.as_slice() {
                    [source, target] => (*source, *target, "rw"),
                    [source, target, mode] => (*source, *target, *mode),
                    _ => return Err(Rejected::bad("invalid host bind syntax")),
                };
                if !source.starts_with('/') {
                    return Ok(None);
                }
                if !matches!(mode, "ro" | "rw") {
                    return Err(Rejected::bad("unsupported host bind mode"));
                }
                mounts.push(json!({"Type":"bind", "Source":source, "Target":target, "ReadOnly":mode == "ro"}));
            }
        }
        if !mounts.iter().any(|m| m["Type"] == "bind") {
            return Ok(None);
        }
        if mounts.len() > 8 || mounts.iter().any(|m| m["Type"] != "bind") {
            return Err(Rejected::bad(
                "native host binds support up to eight sources without named volumes",
            ));
        }
        let mut bindings: Vec<SingleBinding> = Vec::new();
        for mount in mounts {
            let request = json!({"HostConfig":{"Mounts":[mount]}});
            let binding =
                SingleBinding::requested(&request, root, client, saved)?.expect("bind mount");
            if bindings.iter().any(|other| {
                binding.target == other.target
                    || binding.target.starts_with(&(other.target.clone() + "/"))
                    || other.target.starts_with(&(binding.target.clone() + "/"))
            }) {
                return Err(Rejected::bad("native bind targets must not overlap"));
            }
            bindings.push(binding);
        }
        Ok(Some(Self(bindings)))
    }
    pub(super) fn can_restore(&self) -> bool {
        self.0.iter().all(|binding| binding.grant.is_some())
    }

    pub(super) fn grants(&self) -> Vec<Grant> {
        self.0.iter().filter_map(|b| b.grant.clone()).collect()
    }

    pub(super) fn overlaps(&self, target: &str) -> bool {
        self.0
            .iter()
            .any(|bind| conjet_launch_service::spec::mount_paths_overlap(&bind.target, target))
    }

    pub(super) fn metadata(&self) -> Vec<Value> {
        self.0.iter().map(SingleBinding::metadata).collect()
    }
    pub(super) fn preview(&self) -> io::Result<Vec<BindMount>> {
        self.0
            .iter()
            .enumerate()
            .map(|(index, bind)| bind.mount(format!("{index:032x}")))
            .collect()
    }

    pub(super) fn start(
        &self,
        owner: &Owner,
        workload_uid: Option<u64>,
    ) -> anyhow::Result<Sessions> {
        self.0
            .iter()
            .map(|binding| binding.start(owner, workload_uid))
            .collect::<anyhow::Result<Vec<_>>>()
            .map(Sessions)
    }
}

pub(super) struct Sessions(Vec<Session>);
impl Sessions {
    pub(super) fn bindings(&self) -> Vec<BindMount> {
        self.0.iter().map(|s| s.binding.clone()).collect()
    }
    pub(super) fn finish(self) -> anyhow::Result<()> {
        let mut first = None;
        for session in self.0 {
            if let Err(error) = session.finish() {
                if first.is_none() {
                    first = Some(error);
                }
            }
        }
        match first {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

struct SingleBinding {
    grant: Option<Grant>,
    target: String,
    path: String,
    source: Option<File>,
    read_only: bool,
}

impl SingleBinding {
    pub(super) fn requested(
        data: &Value,
        root: Option<&Root>,
        client: Option<&UnixStream>,
        saved: &[Grant],
    ) -> Result<Option<Self>, Rejected> {
        let host = &data["HostConfig"];
        let Some(mounts) = host["Mounts"].as_array() else {
            return Ok(None);
        };
        if !mounts.iter().any(|mount| mount["Type"] == "bind") {
            return Ok(None);
        }
        let [mount] = mounts.as_slice() else {
            return Err(Rejected::bad("only one isolated host bind is supported"));
        };
        if !super::request::falsey(&host["Binds"]) {
            return Err(Rejected::bad(
                "native bind request must use normalized mount fields",
            ));
        }
        if let Some(options) = mount.as_object() {
            super::request::options(
                options,
                &["Type", "Source", "Target", "ReadOnly", "BindOptions"],
                "bind ",
            )?;
            if let Some(bind_options) =
                super::request::object(&mount["BindOptions"], "bind options")?
            {
                super::request::options(
                    bind_options,
                    &["CreateMountpoint", "Propagation"],
                    "bind option ",
                )?;
                if (!mount["BindOptions"]["CreateMountpoint"].is_null()
                    && !mount["BindOptions"]["CreateMountpoint"].is_boolean())
                    || !matches!(
                        mount["BindOptions"]["Propagation"].as_str(),
                        None | Some("" | "rprivate")
                    )
                {
                    return Err(Rejected::bad("unsupported native bind options"));
                }
            }
        }

        let path = mount["Source"]
            .as_str()
            .ok_or_else(|| Rejected::bad("native bind requires a host path"))?;
        let read_only = if mount["ReadOnly"].is_null() {
            false
        } else {
            mount["ReadOnly"]
                .as_bool()
                .ok_or_else(|| Rejected::bad("invalid bind ReadOnly flag"))?
        };
        let target = mount["Target"]
            .as_str()
            .filter(|p| conjet_launch_service::spec::valid_bind_target(p))
            .ok_or_else(|| Rejected::bad("invalid native bind target"))?;
        // Keep a stale mount inspectable and removable without preventing
        // unrelated containers from booting. Never substitute a different inode.
        let (source, grant) = if let Some(grant) = saved
            .iter()
            .find(|g| g.source == Path::new(path) && g.read_only == read_only)
        {
            let source = root
                .and_then(|root| root.resolve(Path::new(path), read_only, None, saved).ok())
                .and_then(|(file, _)| grant.matches(&file).then_some(file));
            (source, Some(grant.clone()))
        } else {
            let root = root
                .ok_or_else(|| Rejected(501, "native host bind root is not configured".into()))?;
            let (file, grant) = root.resolve(Path::new(path), read_only, client, &[])?;
            (Some(file), grant)
        };
        Ok(Some(Self {
            grant,
            target: target.to_owned(),
            path: path.to_owned(),
            source,
            read_only,
        }))
    }

    pub(super) fn metadata(&self) -> Value {
        json!({"Type":"bind","Source":self.path,"Destination":self.target,
            "RW":!self.read_only,"Mode":if self.read_only {"ro"} else {"rw"},"Propagation":"rprivate"})
    }

    fn mount(&self, lease: String) -> io::Result<BindMount> {
        Ok(BindMount {
            target: self.target.clone(),
            lease,
            read_only: self.read_only,
            file: match &self.source {
                Some(source) => source.metadata()?.is_file(),
                None => self.grant.as_ref().is_some_and(|g| g.file),
            },
        })
    }

    pub(super) fn start(
        &self,
        owner: &Owner,
        workload_uid: Option<u64>,
    ) -> anyhow::Result<Session> {
        let lease = hex(&random::<16>()?);
        let binding = self.mount(lease.clone())?;
        let source = self
            .source
            .as_ref()
            .context(
                "project bind unavailable or replaced; recreate the container from its project",
            )?
            .try_clone()?;
        let stream = owner
            .scoped_peer()
            .map_err(|error| anyhow!(error.1))?
            .bind(&lease, self.read_only)?;
        Session::spawn(binding, source, stream, workload_uid)
    }
}

pub(super) struct Session {
    pub binding: BindMount,
    writer: Arc<Mutex<Stream>>,
    completion: mpsc::Receiver<()>,
    worker: Option<JoinHandle<io::Result<()>>>,
}

impl Session {
    fn spawn(
        binding: BindMount,
        source: File,
        stream: Stream,
        workload_uid: Option<u64>,
    ) -> anyhow::Result<Self> {
        use super::bind_fuse;

        let writer = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if writer < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let writer = UnixStream::from(unsafe { OwnedFd::from_raw_fd(writer) });
        let writer = Arc::new(Mutex::new(Stream::unix(writer, None)?));
        let remote = Arc::clone(&writer);
        let writable = !binding.read_only;
        let (finished, completion) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("native-host-bind".into())
            .spawn(move || {
                let result =
                    bind_fuse::serve(stream, &remote, source, writable, workload_uid, false);
                let _ = finished.send(());
                result
            })?;
        Ok(Self {
            binding,
            writer,
            completion,
            worker: Some(worker),
        })
    }

    pub(super) fn finish(mut self) -> anyhow::Result<()> {
        let mut signal = [0; 16];
        signal[..4].copy_from_slice(&16u32.to_le_bytes());
        {
            let mut writer = self.writer.lock().unwrap();
            writer.deadline(Some(Instant::now() + Duration::from_secs(5)));
            writer
                .write_all(&signal)
                .context("request native bind teardown")?;
        }
        // Wake on the guest acknowledgement. The join still propagates
        // protocol errors and panics, including a disconnected notifier.
        if let Err(mpsc::RecvTimeoutError::Timeout) =
            self.completion.recv_timeout(Duration::from_secs(6))
        {
            self.disconnect();
        }
        self.worker
            .take()
            .expect("native bind worker")
            .join()
            .map_err(|_| anyhow!("native bind worker failed"))?
            .context("verify native bind teardown")
    }

    fn disconnect(&self) {
        let fd = self.writer.lock().unwrap().as_raw_fd();
        unsafe {
            libc::shutdown(fd, libc::SHUT_RDWR);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.disconnect();
            let _ = worker.join();
        }
    }
}

pub(super) fn component(name: &OsStr) -> io::Result<CString> {
    let bytes = name.as_bytes();
    if bytes.len() > 255 || bytes.contains(&b'/') || matches!(bytes, b"" | b"." | b"..") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(CString::new(bytes)?)
}

pub(super) fn open_at(
    directory: &File,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> io::Result<File> {
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags,
            libc::c_uint::from(mode),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
