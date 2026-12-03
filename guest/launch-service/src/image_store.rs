use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, Seek, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::handshake::{hex, unhex};
use crate::oci::{DISK_STORE_MARKER, Kind, PACKAGE_LIMIT, PackageEncoding, Record, Root, packed};
use crate::spec::{GID_BASE, UID_BASE};

const DIRECTORY: &str = "/run/conjet/oci-images";
const DISK_DIRECTORY: &str = "/run/conjet/volume-disk/.conjet-oci-images";
const MEMORY_IMAGE_LIMIT: usize = 3;
const DISK_IMAGE_LIMIT: usize = 16;
const CHUNK: usize = crate::wire::IMAGE_CHUNK_BYTES;
const DISK_TOTAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(10);

type Failure = (&'static str, &'static str);
pub(crate) type ConnectionId = [u8; 16];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) boot_id: String,
    pub(crate) budget_ms: u64,
    operation: Action,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "action", rename_all = "snake_case")]
enum Action {
    Begin {
        transfer: String,
        config_digest: String,
        package_digest: String,
        size: u64,
        #[serde(default)]
        encoding: PackageEncoding,
    },
    Write {
        transfer: String,
        offset: u64,
        data: String,
    },
    Commit {
        transfer: String,
    },
    Abort {
        transfer: String,
    },
    Remove {
        config_digest: String,
    },
}

struct Pending {
    owner: ConnectionId,
    transfer: String,
    config_digest: String,
    package_digest: [u8; 32],
    size: u64,
    encoding: PackageEncoding,
    file: File,
    written: u64,
    hash: Sha256,
    seen: Instant,
    write_ns: u128,
    hash_ns: u128,
}

struct Image {
    bytes: u64,
    package_digest: String,
}

#[derive(Default)]
pub(crate) struct Store {
    pending: Option<Pending>,
    images: BTreeMap<String, Image>,
}

fn storage_failure(error: io::Error, failure: Failure) -> Failure {
    if error.raw_os_error() == Some(libc::ENOSPC) {
        (crate::wire::IMAGE_STORAGE_FULL, "no space left on device")
    } else {
        failure
    }
}

fn digest(value: &str) -> Result<(&str, [u8; 32]), Failure> {
    let suffix = value
        .strip_prefix("sha256:")
        .ok_or(("malformed", "expected a SHA-256 digest"))?;
    let bytes = unhex(suffix).map_err(|_| ("malformed", "invalid SHA-256 digest"))?;
    Ok((suffix, bytes))
}

pub(crate) fn disk_store_enabled() -> bool {
    Path::new(DISK_STORE_MARKER).is_file()
}

fn directory() -> &'static Path {
    Path::new(if disk_store_enabled() {
        DISK_DIRECTORY
    } else {
        DIRECTORY
    })
}

pub(crate) fn imported_root(config_digest: &str) -> Option<PathBuf> {
    let (suffix, _) = digest(config_digest).ok()?;
    let binding = Path::new(crate::layer_service::DIRECTORY)
        .join("images")
        .join(suffix);
    if binding.try_exists().ok()? {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(binding)
            .ok()?;
        if file.metadata().ok()?.len() > 65536 {
            return None;
        }
        let binding: crate::layer_store::Binding = serde_json::from_reader(file).ok()?;
        let (chain, _) = digest(&binding.chain).ok()?;
        let snapshot = Path::new(crate::layer_service::DIRECTORY)
            .join("snapshots")
            .join(chain);
        return if snapshot.join("layer-local-v2").try_exists().ok()?
            || snapshot.join("layer-local-v3").try_exists().ok()?
            || (snapshot
                .join(crate::layer_erofs::RECEIPT)
                .try_exists()
                .ok()?
                && crate::layer_views::directory(&binding.chain)
                    .ok()?
                    .join("root")
                    .is_dir())
        {
            crate::layer_views::directory(&binding.chain).ok()
        } else {
            Some(snapshot)
        };
    }
    Some(directory().join(suffix))
}

impl Store {
    pub(crate) fn register_layer(&mut self, config: &str, chain: &str) {
        self.images.insert(
            config.to_owned(),
            Image {
                bytes: 0,
                package_digest: format!("layer:{chain}"),
            },
        );
    }
    pub(crate) fn forget_layer(&mut self, config: &str) {
        self.images.remove(config);
    }

    pub(crate) fn contains(&self, config_digest: &str) -> bool {
        self.images.contains_key(config_digest)
    }

    pub(crate) fn snapshot(&self) -> Value {
        json!(self.images.iter().map(|(digest, image)| json!({
            "config_digest":digest, "package_digest":image.package_digest, "size":image.bytes
        })).collect::<Vec<_>>())
    }

    pub(crate) fn disconnect(&mut self, owner: ConnectionId) {
        if self
            .pending
            .as_ref()
            .is_some_and(|state| state.owner == owner)
        {
            self.pending = None;
        }
    }

    fn transfer(&mut self, id: &str, owner: ConnectionId) -> Result<&mut Pending, Failure> {
        self.pending
            .as_mut()
            .filter(|state| state.owner == owner && state.transfer == id)
            .ok_or(("not_found", "unknown OCI transfer"))
    }

    pub(crate) fn check_write(
        &mut self,
        transfer: &str,
        owner: ConnectionId,
        offset: u64,
        length: usize,
    ) -> Result<(), Failure> {
        let state = self.transfer(transfer, owner)?;
        if state.seen.elapsed() >= IDLE
            || length == 0
            || length > crate::wire::IMAGE_UPLOAD_LIMIT
            || offset != state.written
            || offset
                .checked_add(length as u64)
                .is_none_or(|end| end > state.size)
        {
            return Err(("malformed", "invalid OCI transfer offset or chunk size"));
        }
        Ok(())
    }

    pub(crate) fn write_bytes(
        &mut self,
        transfer: &str,
        owner: ConnectionId,
        offset: u64,
        data: &[u8],
    ) -> Result<Value, Failure> {
        self.check_write(transfer, owner, offset, data.len())?;
        let state = self.transfer(transfer, owner)?;
        let started = Instant::now();
        if let Err(error) = state.file.write_all(data) {
            self.pending = None;
            return Err(storage_failure(
                error,
                ("capacity", "cannot write guest OCI transfer spool"),
            ));
        }
        state.write_ns += started.elapsed().as_nanos();
        let started = Instant::now();
        state.hash.update(data);
        state.hash_ns += started.elapsed().as_nanos();
        state.written += data.len() as u64;
        state.seen = Instant::now();
        Ok(json!({"offset":state.written}))
    }

    pub(crate) fn handle(
        &mut self,
        request: Request,
        owner: ConnectionId,
        boot_image: &str,
        live_images: &BTreeSet<String>,
        deadline: Instant,
    ) -> Result<Value, Failure> {
        if self
            .pending
            .as_ref()
            .is_some_and(|state| state.seen.elapsed() >= IDLE)
        {
            self.pending = None;
        }
        if Instant::now() >= deadline {
            return Err(("deadline_exceeded", "OCI transfer deadline elapsed"));
        }
        match request.operation {
            Action::Begin {
                transfer,
                config_digest,
                package_digest,
                size,
                encoding,
            } => {
                unhex::<16>(&transfer).map_err(|_| ("malformed", "invalid OCI transfer ID"))?;
                digest(&config_digest)?;
                let (_, package_digest) = digest(&package_digest)?;
                if config_digest == boot_image || self.contains(&config_digest) {
                    return Err(("id_conflict", "OCI image is already installed"));
                }
                if self.pending.is_some() {
                    return Err(("busy", "one OCI transfer is already owned"));
                }
                let disk = disk_store_enabled();
                if !disk && encoding == PackageEncoding::DiskV2 {
                    return Err(("unsupported", "disk OCI packages require the disk store"));
                }
                let quota = if disk {
                    DISK_TOTAL_BYTES
                } else {
                    PACKAGE_LIMIT
                };
                let image_limit = if disk {
                    DISK_IMAGE_LIMIT
                } else {
                    MEMORY_IMAGE_LIMIT
                };
                let used: u64 = self.images.values().map(|image| image.bytes).sum();
                if size == 0
                    || size > encoding.byte_limit()
                    || size > quota.saturating_sub(used)
                    || self.images.len() >= image_limit
                {
                    return Err(("capacity", "guest OCI image capacity exceeded"));
                }
                let file = spool(&transfer).map_err(|error| {
                    storage_failure(error, ("capacity", "cannot open guest OCI transfer spool"))
                })?;
                self.pending = Some(Pending {
                    owner,
                    transfer,
                    config_digest,
                    package_digest,
                    size,
                    encoding,
                    file,
                    written: 0,
                    hash: Sha256::new(),
                    seen: Instant::now(),
                    write_ns: 0,
                    hash_ns: 0,
                });
                Ok(json!({"offset":0}))
            }
            Action::Write {
                transfer,
                offset,
                data,
            } => {
                let data = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|_| ("malformed", "invalid OCI transfer encoding"))?;
                if data.len() > CHUNK {
                    return Err(("malformed", "invalid OCI transfer chunk size"));
                }
                self.write_bytes(&transfer, owner, offset, &data)
            }
            Action::Commit { transfer } => {
                self.transfer(&transfer, owner)?;
                let mut state = self.pending.take().expect("checked OCI transfer");
                if state.written != state.size || state.hash.finalize()[..] != state.package_digest
                {
                    return Err(("integrity", "OCI transfer package digest differs"));
                }
                state
                    .file
                    .rewind()
                    .map_err(|_| ("integrity", "cannot rewind staged OCI root"))?;
                let validate_image = |root: &Root| {
                    if root.config_digest == state.config_digest {
                        Ok(())
                    } else {
                        Err(("integrity", "staged OCI config digest differs"))
                    }
                };
                let malformed = ("integrity", "invalid staged OCI root");
                let validation = Instant::now();
                let mut timings = json!({"spool_write_ns":state.write_ns,"hash_ns":state.hash_ns,
                    "bytes":state.size, "sync_performed":false, "sync_ns":0});
                let result = match state.encoding {
                    PackageEncoding::Json => {
                        let root = Root::read_file(state.file).map_err(|_| malformed)?;
                        validate_image(&root)?;
                        timings["validation_ns"] = json!(validation.elapsed().as_nanos());
                        install(
                            &root,
                            &state.transfer,
                            deadline,
                            &mut timings,
                            |record, target| {
                                let data = base64::engine::general_purpose::STANDARD
                                    .decode(&record.data)
                                    .map_err(io::Error::other)?;
                                target.write_all(&data)
                            },
                        )
                    }
                    PackageEncoding::DiskV2 => {
                        let mut file = io::BufReader::new(state.file);
                        let index =
                            packed::Index::read(&mut file, state.size).map_err(|_| malformed)?;
                        validate_image(&index.root)?;
                        timings["validation_ns"] = json!(validation.elapsed().as_nanos());
                        install(
                            &index.root,
                            &state.transfer,
                            deadline,
                            &mut timings,
                            |record, target| index.copy_file(&mut file, &record.path, target),
                        )
                    }
                };
                result.map_err(|error| {
                    storage_failure(
                        error,
                        ("image_install_failed", "cannot publish staged OCI image"),
                    )
                })?;
                self.images.insert(
                    state.config_digest.clone(),
                    Image {
                        bytes: state.size,
                        package_digest: format!("sha256:{}", hex(&state.package_digest)),
                    },
                );
                Ok(
                    json!({"config_digest":state.config_digest,"state":"installed","timings":timings}),
                )
            }
            Action::Abort { transfer } => {
                self.transfer(&transfer, owner)?;
                self.pending = None;
                Ok(json!({"state":"aborted"}))
            }
            Action::Remove { config_digest } => {
                let path =
                    imported_root(&config_digest).ok_or(("malformed", "invalid OCI digest"))?;
                if config_digest == boot_image || live_images.contains(&config_digest) {
                    return Err(("busy", "OCI root is currently referenced"));
                }
                if !self.contains(&config_digest) {
                    return Err(("not_found", "OCI image was not installed"));
                }
                fs::remove_dir_all(path)
                    .map_err(|_| ("image_remove_failed", "cannot remove OCI image"))?;
                self.images.remove(&config_digest);
                Ok(json!({"state":"removed"}))
            }
        }
    }
}

pub(crate) fn reset_generation() -> io::Result<()> {
    crate::layer_views::reset().map_err(io::Error::other)?;
    let path = directory();
    match path.symlink_metadata() {
        Ok(metadata)
            if metadata.is_dir() && metadata.uid() == 0 && metadata.mode() & 0o777 == 0o711 =>
        {
            fs::remove_dir_all(path)
        }
        Ok(_) => Err(io::Error::other("invalid guest OCI generation store")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn owner_mode(path: &Path, uid: u32, gid: u32, mode: Option<u32>) -> io::Result<()> {
    let path_arg = CString::new(path.as_os_str().as_bytes())?;
    crate::security::checked(unsafe {
        libc::lchown(path_arg.as_ptr(), UID_BASE + uid, GID_BASE + gid)
    })?;
    if let Some(mode) = mode {
        fs::set_permissions(path, Permissions::from_mode(mode))?;
    }
    Ok(())
}

fn store_directory() -> io::Result<&'static Path> {
    let directory = directory();
    match fs::DirBuilder::new().mode(0o711).create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = directory.symlink_metadata()?;
            if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o777 != 0o711 {
                return Err(io::Error::other("invalid guest OCI store"));
            }
        }
        Err(error) => return Err(error),
    }
    Ok(directory)
}

fn spool(transfer: &str) -> io::Result<File> {
    let path = store_directory()?.join(format!(".transfer-{transfer}"));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    fs::remove_file(path)?;
    Ok(file)
}

fn install(
    root: &Root,
    transfer: &str,
    deadline: Instant,
    timings: &mut Value,
    mut write_file: impl FnMut(&Record, &mut File) -> io::Result<()>,
) -> io::Result<()> {
    let extraction = Instant::now();
    let directory = store_directory()?;
    let staging = directory.join(format!(".{transfer}"));
    fs::DirBuilder::new().mode(0o700).create(&staging)?;
    let result = (|| {
        let image = staging.join("root");
        fs::create_dir(&image)?;
        fs::set_permissions(&image, Permissions::from_mode(0o755))?;
        let mut entries = root.records.iter().collect::<Vec<_>>();
        entries.sort_unstable_by_key(|part| &part.path);
        for record in &entries {
            if Instant::now() >= deadline {
                return Err(io::Error::other("OCI installation deadline elapsed"));
            }
            let target = image.join(&record.path);
            match record.kind {
                Kind::Directory => fs::create_dir(&target)?,
                Kind::File => {
                    write_file(record, &mut fs::File::create_new(&target)?)?;
                    owner_mode(&target, record.uid, record.gid, Some(record.mode))?;
                }
                Kind::Symlink => {
                    symlink(&record.target, &target)?;
                    owner_mode(&target, record.uid, record.gid, None)?;
                }
                Kind::Hardlink => {}
            }
        }
        for record in entries.into_iter().rev() {
            let target = image.join(&record.path);
            match record.kind {
                Kind::Directory => owner_mode(&target, record.uid, record.gid, Some(record.mode))?,
                Kind::Hardlink => fs::hard_link(image.join(&record.target), &target)?,
                _ => {}
            }
        }
        let groups = root.link_groups();
        if !groups.is_empty() {
            let groups = serde_json::to_vec(&groups)?;
            if groups.len() > 5 * 1024 * 1024 {
                return Err(io::Error::other("OCI hard-link manifest exceeds its bound"));
            }
            fs::write(staging.join("hardlinks.json"), groups)?;
        }
        fs::set_permissions(&staging, Permissions::from_mode(0o711))?;
        if Instant::now() >= deadline {
            return Err(io::Error::other("OCI installation deadline elapsed"));
        }
        let path = imported_root(&root.config_digest)
            .ok_or_else(|| io::Error::other("invalid OCI config digest"))?;
        if path.symlink_metadata().is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "guest OCI image already exists",
            ));
        }
        timings["extraction_ns"] = json!(extraction.elapsed().as_nanos());
        let publication = Instant::now();
        fs::rename(&staging, &path)?;
        timings["publication_ns"] = json!(publication.elapsed().as_nanos());
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(staging);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_filesystem_enospc_separately_from_store_limits_and_io_errors() {
        let fallback = ("capacity", "cannot write guest OCI transfer spool");
        let failure = |errno| storage_failure(io::Error::from_raw_os_error(errno), fallback);

        assert_eq!(
            failure(libc::ENOSPC),
            (crate::wire::IMAGE_STORAGE_FULL, "no space left on device")
        );
        assert_eq!(failure(libc::EIO), fallback);
    }
}
