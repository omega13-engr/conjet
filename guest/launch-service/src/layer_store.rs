//! Durable content and parent-dependent snapshots. Callers serialize mutations
//! for a content key and pin parent chains for the complete preparation lifetime.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::handshake::{hex, unhex};
use crate::layer_format::{self, Entry, Tree};
use crate::oci::{Kind, Root, packed};
use crate::startup_profile::{Operation as ProfileOperation, Span as ProfileSpan};

#[cfg(all(test, target_os = "linux"))]
#[path = "layer_recovery_tests.rs"]
mod recovery_tests;

#[path = "layer_ancestry.rs"]
mod ancestry;
pub(crate) use ancestry::Ancestry;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use ancestry::Budget as AncestryBudget;
use ancestry::{Proof, Verified};

// The installer streams both a compressed blob and its expanded payload to
// disk. Retaining both in the daemon's page cache pins guest RAM even after
// the service exits. Advice is optional and only applies after durable sync.
#[cfg(target_os = "linux")]
fn release_install_cache(file: &File) {
    let rc = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    if rc != 0 {
        eprintln!(
            "layer cache advice failed: {}",
            io::Error::from_raw_os_error(rc)
        );
    }
}

pub const CAPABILITY: &str = "native_oci_layer_store_v1";
const RECEIPT_LIMIT: u64 = 64 * 1024 * 1024;
// Inventory spans the entire store, independent of the per-image entry limit.
const INVENTORY_INODE_LIMIT: usize = 2_097_152;
const ANCESTRY_CACHE_BYTES: usize = 8 * 1024 * 1024;
const VERSION: u32 = 1;
const DELTA_VERSION: u32 = 2;
const SEMANTIC_VERSION: u32 = 3;
const LOWER_LIMIT: usize = 16;

// Count original blobs, extracted payloads and in-flight transactions together.
// Base this on total capacity, not current free space: an existing store must
// still reopen when other users of the VM disk have consumed free space.
fn disk_quota(capacity: u64) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    (capacity / 2).clamp(4 * GIB, 32 * GIB)
}

fn disk_capacity(directory: &File) -> io::Result<u64> {
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // The descriptor stays open and fstatvfs initializes the record on success.
    if unsafe { libc::fstatvfs(directory.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let stats = unsafe { stats.assume_init() };
    #[cfg(target_os = "macos")]
    let blocks = u64::from(stats.f_blocks);
    #[cfg(not(target_os = "macos"))]
    let blocks = stats.f_blocks;
    Ok(blocks.saturating_mul(stats.f_frsize))
}

fn suffix(digest: &str) -> anyhow::Result<&str> {
    let value = digest
        .strip_prefix("sha256:")
        .context("expected SHA-256 identity")?;
    unhex::<32>(value)?;
    Ok(value)
}

/// OCI chain identity includes its complete ancestry, not the blob encoding.
pub fn chain_id(parent: Option<&str>, diff_id: &str) -> anyhow::Result<String> {
    suffix(diff_id)?;
    if let Some(parent) = parent {
        suffix(parent)?;
        Ok(format!(
            "sha256:{}",
            hex(&Sha256::digest(format!("{parent} {diff_id}")))
        ))
    } else {
        Ok(diff_id.to_owned())
    }
}

/// Pinned BuildKit helpers have a distinct extraction mode policy. Never reuse
/// a sanitized history as a privileged-helper history (or the reverse).
pub fn snapshot_chain(parent: Option<&str>, diff_id: &str, config: &str) -> anyhow::Result<String> {
    if parent.is_none() && crate::spec::approved_buildkit_config(config) {
        let policy = format!(
            "sha256:{}",
            hex(&Sha256::digest(b"conjet-oci-buildkit-mode-policy-v1"))
        );
        chain_id(Some(&policy), diff_id)
    } else {
        chain_id(parent, diff_id)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Extent {
    layer: usize,
    start: u64,
    end: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    version: u32,
    parent: Option<String>,
    diff_id: String,
    blob: String,
    depth: usize,
    root: Root,
    extents: BTreeMap<String, Extent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delta: Option<BTreeMap<String, Entry>>,
}

impl Receipt {
    /// Conservative allocation charge for a delta retained during one ancestry
    /// walk. Charge twelve full key/value slots per live BTree entry, including
    /// edge pointers, plus every string capacity. This deliberately exceeds
    /// sparsely occupied std BTree nodes; it is not a process RSS measurement.
    fn delta_cache_charge(&self) -> usize {
        fn map_charge<V>(map: &BTreeMap<String, V>) -> usize {
            map.len()
                .saturating_mul(
                    (std::mem::size_of::<(String, V)>() + 2 * std::mem::size_of::<usize>())
                        .saturating_mul(12),
                )
                .saturating_add(map.keys().map(String::capacity).sum::<usize>())
        }
        let Some(delta) = &self.delta else {
            return usize::MAX;
        };
        if !self.root.records.is_empty() {
            return usize::MAX;
        }
        std::mem::size_of::<Self>()
            .saturating_add(self.parent.as_ref().map_or(0, String::capacity))
            .saturating_add(self.diff_id.capacity())
            .saturating_add(self.blob.capacity())
            .saturating_add(self.root.config_digest.capacity())
            .saturating_add(
                self.root
                    .records
                    .capacity()
                    .saturating_mul(std::mem::size_of::<crate::oci::Record>()),
            )
            .saturating_add(map_charge(&self.extents))
            .saturating_add(map_charge(delta))
            .saturating_add(
                delta
                    .values()
                    .map(|entry| entry.target.capacity())
                    .sum::<usize>(),
            )
    }

    fn tree(self, config: &str) -> anyhow::Result<Tree> {
        ensure!(
            self.version == VERSION && self.delta.is_none(),
            "expected full snapshot receipt"
        );
        let tree_profile = ProfileSpan::new("parent_tree_reconstruction", config, false);
        let metadata = ProfileSpan::new("parent_metadata_validation", config, false);
        let root = Root {
            config_digest: config.to_owned(),
            records: self.root.records,
        }
        .validate_disk_metadata()?;
        metadata.items_success(root.records.len() as u64);
        let mut tree = Tree::new();
        let mut links = Vec::new();
        let mut files = 0;
        for record in root.records {
            if record.kind == Kind::Hardlink {
                links.push((record.path, record.target));
                continue;
            }
            let (layer, data) = if record.kind == Kind::File {
                let extent = self
                    .extents
                    .get(&record.path)
                    .context("missing snapshot extent")?;
                ensure!(
                    extent.layer < self.depth
                        && extent.start <= extent.end
                        && extent.end <= crate::layer_stream::DECODED_IMAGE_LIMIT,
                    "invalid snapshot extent"
                );
                files += 1;
                (extent.layer, extent.start..extent.end)
            } else {
                (0, 0..0)
            };
            tree.insert(
                record.path,
                Arc::new(Entry {
                    mode: record.mode,
                    uid: record.uid,
                    gid: record.gid,
                    kind: record.kind,
                    layer,
                    data,
                    target: record.target,
                }),
            );
        }
        ensure!(files == self.extents.len(), "unexpected snapshot extents");
        for (path, target) in links {
            let entry = tree
                .get(&target)
                .context("invalid snapshot hardlink")?
                .clone();
            tree.insert(path, entry);
        }
        tree_profile.items_success(tree.len() as u64);
        Ok(tree)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub chain: String,
    pub manifest: String,
}

impl Binding {
    pub(crate) fn read(reader: impl Read) -> serde_json::Result<Self> {
        serde_json::from_reader(BufReader::new(reader))
    }
}

#[derive(Default, Clone, Copy, Serialize)]
pub struct Timings {
    pub validation_ns: u64,
    pub extraction_ns: u64,
    pub sync_ns: u64,
    pub publication_ns: u64,
}
impl Timings {
    pub fn add(&mut self, other: Self) {
        self.validation_ns += other.validation_ns;
        self.extraction_ns += other.extraction_ns;
        self.sync_ns += other.sync_ns;
        self.publication_ns += other.publication_ns;
    }
}
pub(crate) struct Preparation<'a> {
    pub parent: Option<&'a str>,
    pub diff_id: &'a str,
    pub blob: &'a str,
    pub media_type: &'a str,
    pub config: &'a str,
}

struct Tee<'a, R> {
    source: R,
    file: &'a mut File,
    received: &'a std::cell::Cell<u64>,
}
impl<R: Read> Read for Tee<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(bytes)?;
        self.received.set(self.received.get() + count as u64);
        let operation = ProfileOperation::new("stream_blob_write");
        self.file.write_all(&bytes[..count])?;
        operation.success(count as u64);
        Ok(count)
    }
}

#[derive(Default)]
struct InheritedFiles {
    paths: BTreeMap<(usize, u64, u64), PathBuf>,
    lower_count: usize,
}

pub struct Store {
    root: PathBuf,
    used: Arc<AtomicU64>,
    quota: u64,
    timings: Mutex<BTreeMap<String, Timings>>,
    #[cfg(all(test, target_os = "linux"))]
    test_owner_base: Option<(u32, u32)>,
}

#[derive(Debug, thiserror::Error)]
#[error("layer store disk quota exceeded")]
pub(crate) struct QuotaExceeded;

#[derive(Debug, thiserror::Error)]
#[error("snapshot metadata exceeds bound")]
pub(crate) struct MetadataLimit;

pub(crate) struct Charge {
    used: Arc<AtomicU64>,
    quota: u64,
    bytes: u64,
}
impl Charge {
    pub(crate) fn reserve(&mut self, bytes: u64) -> anyhow::Result<()> {
        let mut used = self.used.load(Ordering::Acquire);
        loop {
            let next = used
                .checked_add(bytes)
                .filter(|next| *next <= self.quota)
                .ok_or(QuotaExceeded)?;
            match self
                .used
                .compare_exchange_weak(used, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(current) => used = current,
            }
        }
        self.bytes += bytes;
        Ok(())
    }
    fn commit(mut self) {
        self.bytes = 0;
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// An unpublished, strictly ordered upload. The digest is inseparable from the
/// bytes accepted here; no caller can mark an arbitrary staging file verified.
pub(crate) struct Upload {
    file: tempfile::NamedTempFile,
    charge: Charge,
    digest: String,
    size: u64,
    written: u64,
    hash: Sha256,
    poisoned: bool,
}
impl Upload {
    pub(crate) fn digest(&self) -> &str {
        &self.digest
    }
    pub(crate) fn check_chunk(&self, offset: u64, length: usize) -> anyhow::Result<()> {
        ensure!(!self.poisoned, "layer transfer is poisoned");
        ensure!(
            length > 0
                && length <= crate::wire::IMAGE_UPLOAD_LIMIT
                && offset == self.written
                && offset
                    .checked_add(length as u64)
                    .is_some_and(|end| end <= self.size),
            "invalid layer chunk bounds"
        );
        Ok(())
    }
    pub(crate) fn append(&mut self, offset: u64, bytes: &[u8]) -> anyhow::Result<u64> {
        self.append_with(offset, bytes, |file, bytes| file.write_all(bytes))
    }
    fn append_with(
        &mut self,
        offset: u64,
        bytes: &[u8],
        write: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    ) -> anyhow::Result<u64> {
        self.check_chunk(offset, bytes.len())?;
        // write_all may write a prefix before returning an error. Never permit
        // replay at the old offset after any failed write or quota reservation.
        self.poisoned = true;
        self.charge.reserve(bytes.len() as u64)?;
        let writing = ProfileOperation::new("upload_spool_write");
        write(self.file.as_file_mut(), bytes)?;
        writing.success(bytes.len() as u64);
        let hashing = ProfileOperation::new("sha256_update");
        self.hash.update(bytes);
        hashing.success(bytes.len() as u64);
        self.written += bytes.len() as u64;
        self.poisoned = false;
        Ok(self.written)
    }
}

fn allocated(root: &Path) -> anyhow::Result<u64> {
    let mut pending = vec![root.to_owned()];
    let mut inodes = std::collections::BTreeSet::new();
    let mut bytes = 0u64;
    while let Some(path) = pending.pop() {
        for item in path.read_dir()? {
            let item = item?;
            let meta = item.path().symlink_metadata()?;
            ensure!(
                inodes.len() <= INVENTORY_INODE_LIMIT,
                "layer store inventory exceeds bound"
            );
            if meta.is_dir() {
                pending.push(item.path());
            } else if meta.is_file() && inodes.insert((meta.dev(), meta.ino())) {
                bytes = bytes
                    .checked_add(meta.len())
                    .context("layer store size overflow")?;
            }
        }
    }
    Ok(bytes)
}

impl Store {
    /// Open only after the owner has excluded concurrent recovery. Committed
    /// content survives; only transactions that were never published are removed.
    pub fn open(root: PathBuf) -> anyhow::Result<Self> {
        fs::create_dir_all(&root)?;
        let metadata = root.symlink_metadata()?;
        ensure!(
            metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() },
            "invalid layer store owner or directory"
        );
        fs::set_permissions(&root, fs::Permissions::from_mode(0o711))?;
        for name in ["blobs", "snapshots", "staging", "images"] {
            let path = root.join(name);
            match fs::create_dir(&path) {
                Ok(()) => fs::set_permissions(&path, fs::Permissions::from_mode(0o711))?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let meta = path.symlink_metadata()?;
                    ensure!(
                        meta.is_dir() && meta.uid() == metadata.uid() && meta.mode() & 0o022 == 0,
                        "invalid layer store subdirectory"
                    );
                }
                Err(e) => return Err(e.into()),
            }
        }
        for entry in root.join("staging").read_dir()? {
            let entry = entry?;
            ensure!(
                entry.file_name().to_string_lossy().starts_with(".tmp"),
                "unexpected layer transaction"
            );
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        let directory = File::open(&root)?;
        directory.sync_all()?;
        File::open(root.parent().context("missing store parent")?)?.sync_all()?;
        let quota = disk_quota(disk_capacity(&directory)?);
        let used = allocated(&root)?;
        ensure!(used <= quota, "layer store disk quota exceeded");
        Ok(Self {
            root,
            used: Arc::new(AtomicU64::new(used)),
            quota,
            timings: Mutex::default(),
            #[cfg(all(test, target_os = "linux"))]
            test_owner_base: None,
        })
    }

    pub fn used_bytes(&self) -> u64 {
        self.used.load(Ordering::Acquire)
    }

    /// Reject a missing blob before asking the host to send it. Concurrent
    /// preparations and unpacked files still go through atomic reservations.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn check_blob_capacity(&self, size: u64) -> anyhow::Result<()> {
        ensure!(
            size <= self.quota.saturating_sub(self.used_bytes()),
            QuotaExceeded
        );
        Ok(())
    }

    pub fn take_timings(&self, chain: &str) -> Timings {
        self.timings
            .lock()
            .unwrap()
            .remove(chain)
            .unwrap_or_default()
    }

    fn charge(&self) -> Charge {
        Charge {
            used: self.used.clone(),
            quota: self.quota,
            bytes: 0,
        }
    }

    pub(crate) fn begin_blob(&self, digest: &str, size: u64) -> anyhow::Result<Upload> {
        suffix(digest)?;
        ensure!(
            size > 0 && size <= packed::BYTE_LIMIT,
            "layer blob exceeds bound"
        );
        Ok(Upload {
            file: tempfile::NamedTempFile::new_in(self.root.join("staging"))?,
            charge: self.charge(),
            digest: digest.to_owned(),
            size,
            written: 0,
            hash: Sha256::new(),
            poisoned: false,
        })
    }

    pub(crate) fn commit_upload(
        &self,
        upload: Upload,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let profile = ProfileSpan::new("blob_commit", upload.digest(), true);
        ensure!(
            Arc::ptr_eq(&self.used, &upload.charge.used),
            "upload belongs to another store"
        );
        ensure!(
            !upload.poisoned && upload.written == upload.size,
            "truncated or poisoned layer transfer"
        );
        ensure!(
            upload.file.as_file().metadata()?.len() == upload.size,
            "layer staging length changed"
        );
        ensure!(
            hex(&upload.hash.finalize()) == suffix(&upload.digest)?,
            "layer blob digest mismatch"
        );
        let destination = self.blob(&upload.digest)?;
        check()?;
        let sync = ProfileSpan::new("blob_sync_publish", &upload.digest, true);
        upload.file.as_file().sync_all()?;
        check()?;
        upload
            .file
            .persist_noclobber(destination)
            .map_err(|e| e.error)?;
        // Publication may survive even when a later directory sync fails.
        // Keep its quota charge; recovery inventories the immutable destination.
        upload.charge.commit();
        File::open(self.root.join("blobs"))?.sync_all()?;
        File::open(self.root.join("staging"))?.sync_all()?;
        sync.success(0);
        profile.success(upload.size);
        Ok(())
    }

    pub fn bindings(&self) -> anyhow::Result<BTreeMap<String, Binding>> {
        let mut images = BTreeMap::new();
        for item in self.root.join("images").read_dir()? {
            let item = item?;
            ensure!(
                item.file_type()?.is_file() && item.metadata()?.len() <= 65536,
                "invalid layer image binding"
            );
            let config = format!(
                "sha256:{}",
                item.file_name().to_str().context("invalid image name")?
            );
            suffix(&config)?;
            let binding = Binding::read(File::open(item.path())?)?;
            suffix(&binding.manifest)?;
            ensure!(
                self.contains(&binding.chain, &config)?,
                "missing image snapshot"
            );
            ensure!(images.len() < 16, "layer image limit exceeded");
            images.insert(config, binding);
        }
        Ok(images)
    }

    pub fn bind(&self, config: &str, manifest: &str, chain: &str) -> anyhow::Result<()> {
        self.bind_transaction(config, manifest, chain, None, &|| Ok(()))
    }

    pub(crate) fn bind_transaction(
        &self,
        config: &str,
        manifest: &str,
        chain: &str,
        ancestry: Option<&mut Ancestry>,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        suffix(manifest)?;
        check()?;
        let present = match ancestry {
            Some(cache) => self.contains_transaction(chain, config, cache, check)?,
            None => self.contains(chain, config)?,
        };
        ensure!(present, "cannot bind an incomplete snapshot");
        let destination = self.root.join("images").join(suffix(config)?);
        let images = self.bindings()?;
        if let Some(existing) = images.get(config) {
            ensure!(
                existing.chain == chain,
                "config already names another snapshot"
            );
            return Ok(());
        }
        ensure!(images.len() < 16, "layer image limit exceeded");
        let mut charge = self.charge();
        let mut pending = tempfile::NamedTempFile::new_in(self.root.join("staging"))?;
        pending.write_all(&serde_json::to_vec(&Binding {
            chain: chain.to_owned(),
            manifest: manifest.to_owned(),
        })?)?;
        charge.reserve(pending.as_file().metadata()?.len())?;
        pending.as_file().sync_all()?;
        pending
            .persist_noclobber(destination)
            .map_err(|e| e.error)?;
        charge.commit();
        File::open(self.root.join("images"))?.sync_all()?;
        Ok(())
    }

    /// Caller excludes preparations and transfers and checks container pins.
    /// Dropping an image binding does not remove content still used by another.
    pub fn remove(&self, config: &str) -> anyhow::Result<()> {
        self.reclaim(Some(config), None, |_| Ok(()))
    }

    pub fn prune(&self) -> anyhow::Result<()> {
        self.reclaim(None, None, |_| Ok(()))
    }

    /// An install retry may keep its last acknowledged snapshot and its
    /// ancestors through this sweep only. Never publish an incomplete image.
    pub(crate) fn reclaim(
        &self,
        remove: Option<&str>,
        retain_chain: Option<&str>,
        withdraw: impl FnOnce(&str) -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let mut snapshots = std::collections::BTreeSet::new();
        let mut blobs = std::collections::BTreeSet::new();
        let mut retain = |mut chain: Option<String>| -> anyhow::Result<()> {
            while let Some(current) = chain {
                if !snapshots.insert(current.clone()) {
                    break;
                }
                let receipt = self.receipt(&current)?;
                suffix(&receipt.blob)?;
                blobs.insert(receipt.blob);
                chain = receipt.parent;
            }
            Ok(())
        };
        retain(retain_chain.map(str::to_owned))?;
        if let Some(config) = remove {
            let binding = self.root.join("images").join(suffix(config)?);
            withdraw(config)?;
            fs::remove_file(binding)?;
            File::open(self.root.join("images"))?.sync_all()?;
        }
        let bindings = self.bindings()?;
        for binding in bindings.values() {
            retain(Some(binding.chain.clone()))?;
        }
        for (config, binding) in bindings {
            blobs.insert(config);
            blobs.insert(binding.manifest);
        }
        for (name, retain) in [("snapshots", snapshots), ("blobs", blobs)] {
            for item in self.root.join(name).read_dir()? {
                let item = item?;
                let digest = format!(
                    "sha256:{}",
                    item.file_name().to_str().context("invalid stored name")?
                );
                suffix(&digest)?;
                if !retain.contains(&digest) {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    if name == "snapshots"
                        && self.root == Path::new(crate::layer_service::DIRECTORY)
                    {
                        crate::layer_views::remove(&digest)?;
                    }
                    if item.file_type()?.is_dir() {
                        fs::remove_dir_all(item.path())?;
                    } else {
                        fs::remove_file(item.path())?;
                    }
                }
            }
            File::open(self.root.join(name))?.sync_all()?;
        }
        self.used.store(allocated(&self.root)?, Ordering::Release);
        Ok(())
    }

    pub fn blob(&self, digest: &str) -> anyhow::Result<PathBuf> {
        Ok(self.root.join("blobs").join(suffix(digest)?))
    }

    pub fn snapshot(&self, chain: &str) -> anyhow::Result<PathBuf> {
        Ok(self.root.join("snapshots").join(suffix(chain)?))
    }

    pub fn has_blob(&self, digest: &str, size: u64) -> anyhow::Result<bool> {
        let path = self.blob(digest)?;
        match path.symlink_metadata() {
            Ok(meta) => {
                ensure!(
                    meta.is_file() && meta.len() == size,
                    "committed layer blob has invalid type or length"
                );
                Ok(true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// Spool and hash with bounded buffers. No committed name exists until bytes
    /// and the containing transaction have reached stable storage.
    pub fn put_blob(
        &self,
        digest: &str,
        size: u64,
        source: &mut impl Read,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        let mut upload = self.begin_blob(digest, size)?;
        let mut buffer = [0; 64 * 1024];
        while upload.written < size {
            check()?;
            let length = (size - upload.written).min(buffer.len() as u64) as usize;
            source.read_exact(&mut buffer[..length])?;
            upload.append(upload.written, &buffer[..length])?;
        }
        self.commit_upload(upload, check)
    }

    fn receipt(&self, chain: &str) -> anyhow::Result<Receipt> {
        let path = self.snapshot(chain)?.join("receipt.json");
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= RECEIPT_LIMIT,
            "snapshot receipt exceeds bound"
        );
        let read = ProfileOperation::new("receipt_read_parse");
        // Slice parsing avoids per-byte reader overhead when revisiting the
        // same parents. Stream large receipts to bound temporary memory.
        let receipt: Receipt = if metadata.len() <= ANCESTRY_CACHE_BYTES as u64 {
            let mut bytes = Vec::with_capacity(metadata.len() as usize);
            file.take(metadata.len() + 1).read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 == metadata.len(),
                "snapshot receipt size changed"
            );
            serde_json::from_slice(&bytes)?
        } else {
            serde_json::from_reader(BufReader::new(file))?
        };
        read.success(0);
        ensure!(
            matches!(receipt.version, VERSION | DELTA_VERSION | SEMANTIC_VERSION)
                && (receipt.version != VERSION) == receipt.delta.is_some()
                && (1..=64).contains(&receipt.depth)
                && snapshot_chain(
                    receipt.parent.as_deref(),
                    &receipt.diff_id,
                    &receipt.root.config_digest
                )? == chain,
            "invalid snapshot chain receipt"
        );
        Ok(receipt)
    }

    #[cfg(test)]
    fn tree(&self, chain: &str, config: &str) -> anyhow::Result<Tree> {
        self.tree_with_budget(chain, config, ANCESTRY_CACHE_BYTES)
    }

    #[cfg(test)]
    fn tree_with_budget(
        &self,
        chain: &str,
        config: &str,
        cache_left: usize,
    ) -> anyhow::Result<Tree> {
        self.reconstruct(chain, self.receipt(chain)?, config, cache_left, None)
    }

    fn reconstruct(
        &self,
        chain: &str,
        mut receipt: Receipt,
        config: &str,
        mut cache_left: usize,
        mut proof: Option<&mut Vec<Proof>>,
    ) -> anyhow::Result<Tree> {
        // Retain parsed deltas only within the byte budget. Large histories keep
        // the original reread-on-apply fallback, never a resident ancestor cache.
        let mut pending = Vec::new();
        let mut current = chain.to_owned();
        let mut expected_depth = None;
        let mut tree;
        loop {
            if let Some(proof) = proof.as_deref_mut() {
                proof.push(Proof::new(&current, &receipt)?);
            }
            ensure!(
                expected_depth.is_none_or(|depth| depth == receipt.depth),
                "snapshot depth mismatch"
            );
            expected_depth = Some(receipt.depth - 1);
            if receipt.version == VERSION {
                tree = receipt.tree(config)?;
                break;
            }
            ensure!(
                receipt.root.records.is_empty(),
                "delta has full-root metadata"
            );
            let parent = receipt
                .parent
                .as_ref()
                .context("delta has no full ancestor")?
                .clone();
            let charge = receipt.delta_cache_charge();
            let cached = if charge <= cache_left {
                cache_left -= charge;
                ProfileOperation::new("ancestry_receipt_cached").success(charge as u64);
                Some(receipt)
            } else {
                ProfileOperation::new("ancestry_receipt_uncached").success(0);
                drop(receipt);
                None
            };
            pending.push((current, cached));
            ensure!(pending.len() < 64, "snapshot ancestry exceeds bound");
            current = parent;
            receipt = self.receipt(&current)?;
        }
        if let Some(proof) = proof.as_deref_mut() {
            proof.reverse();
        }
        for (identity, cached) in pending.into_iter().rev() {
            let receipt = match cached {
                Some(receipt) => receipt,
                None => {
                    let receipt = self.receipt(&identity)?;
                    if let Some(proof) = proof.as_deref() {
                        ensure!(
                            Verified::receipt_matches(
                                proof
                                    .iter()
                                    .find(|p| p.chain == identity)
                                    .context("missing ancestry proof")?,
                                &receipt
                            )?,
                            "ancestry receipt changed during reconstruction"
                        );
                    }
                    receipt
                }
            };
            let delta = receipt.delta.context("missing delta")?;
            ensure!(
                delta.len() <= packed::RECORD_LIMIT
                    && (receipt.version == SEMANTIC_VERSION || delta_supported(&tree, &delta)),
                "unsupported snapshot delta"
            );
            for (path, entry) in &delta {
                ensure!(
                    crate::oci::root_path(path)
                        && entry.layer.checked_add(1) == Some(receipt.depth)
                        && entry.data.start <= entry.data.end
                        && entry.data.end <= crate::layer_stream::DECODED_IMAGE_LIMIT,
                    "invalid snapshot delta extent"
                );
            }
            let previous =
                (receipt.version == SEMANTIC_VERSION).then(|| parent_for_plan(&tree, &delta));
            layer_format::apply(&mut tree, delta.clone(), packed::RECORD_LIMIT)?;
            let selected: Vec<_> = if let Some(previous) = previous {
                crate::layer_delta::plan(&previous, &tree, &delta)
                    .paths
                    .into_iter()
                    .collect()
            } else {
                delta.keys().cloned().collect()
            };
            Root {
                config_digest: config.to_owned(),
                records: layer_format::records(&tree).map(|(r, _)| r).collect(),
            }
            .validate_disk_metadata()?;
            let local = local_paths(&tree, selected.iter().map(String::as_str));
            let mut files = 0;
            for (record, entry) in layer_format::records(&local) {
                if let Some(entry) = entry {
                    let extent = receipt
                        .extents
                        .get(&record.path)
                        .context("missing delta extent")?;
                    ensure!(
                        extent.layer == entry.layer
                            && extent.start == entry.data.start
                            && extent.end == entry.data.end,
                        "delta extent mismatch"
                    );
                    files += 1;
                }
            }
            ensure!(files == receipt.extents.len(), "unexpected delta extents");
        }
        Ok(tree)
    }

    /// Newest first; a version-one checkpoint terminates the lower chain.
    pub fn lower_roots(&self, chain: &str) -> anyhow::Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        self.visit_lowers(chain, |path, _| {
            paths.push(path);
            Ok(())
        })?;
        Ok(paths)
    }

    // Callers pin the immutable ancestry throughout preparation. Visit each
    // receipt once to obtain both the lower count and its physical extents.
    fn visit_lowers(
        &self,
        chain: &str,
        mut visit: impl FnMut(PathBuf, BTreeMap<String, Extent>) -> anyhow::Result<()>,
    ) -> anyhow::Result<usize> {
        let mut current = chain.to_owned();
        for count in 1..=LOWER_LIMIT {
            let receipt = self.receipt(&current)?;
            let path = self.snapshot(&current)?.join("root");
            ensure!(
                path.symlink_metadata()?.is_dir(),
                "snapshot lower is not a directory"
            );
            visit(path, receipt.extents)?;
            if receipt.version == VERSION {
                return Ok(count);
            }
            current = receipt.parent.context("missing lower parent")?;
        }
        anyhow::bail!("snapshot lower chain exceeds bound")
    }

    fn physical_files(&self, chain: &str) -> anyhow::Result<InheritedFiles> {
        let mut paths = BTreeMap::new();
        let lower_count = self.visit_lowers(chain, |root, extents| {
            for (path, extent) in extents {
                ensure!(crate::oci::root_path(&path), "invalid physical extent path");
                paths
                    .entry((extent.layer, extent.start, extent.end))
                    .or_insert_with(|| root.join(path));
            }
            Ok(())
        })?;
        Ok(InheritedFiles { paths, lower_count })
    }

    fn owned_snapshot(&self, chain: &str) -> anyhow::Result<bool> {
        match self.snapshot(chain)?.symlink_metadata() {
            Ok(meta) => ensure!(
                meta.is_dir()
                    && meta.uid() == unsafe { libc::geteuid() }
                    && meta.mode() & 0o022 == 0,
                "invalid snapshot directory"
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        }
        Ok(true)
    }

    // Both format markers and the consuming validation must use the same
    // receipt. A later request always reads and validates it afresh.
    fn checked_receipt(&self, chain: &str) -> anyhow::Result<Option<Receipt>> {
        if !self.owned_snapshot(chain)? {
            return Ok(None);
        }
        let receipt = self.receipt(chain)?;
        let snapshot = self.snapshot(chain)?;
        ensure!(
            snapshot.join("layer-local-v2").try_exists()? == (receipt.version == DELTA_VERSION)
                && snapshot.join("layer-local-v3").try_exists()?
                    == (receipt.version == SEMANTIC_VERSION),
            "snapshot format marker mismatch"
        );
        ensure!(
            snapshot.join("root").symlink_metadata()?.is_dir(),
            "committed snapshot root is missing"
        );
        Ok(Some(receipt))
    }

    fn checked_tree(&self, chain: &str, config: &str) -> anyhow::Result<Option<(Tree, usize)>> {
        let Some(receipt) = self.checked_receipt(chain)? else {
            return Ok(None);
        };
        let depth = receipt.depth;
        let tree = self.reconstruct(chain, receipt, config, ANCESTRY_CACHE_BYTES, None)?;
        Ok(Some((tree, depth)))
    }

    /// Validate each logical history segment once, while retaining every
    /// ancestor's ownership, marker, root and receipt checks. A checkpoint starts
    /// a new segment; older deltas are still validated rather than skipped.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn contains_history(&self, chain: &str, config: &str) -> anyhow::Result<bool> {
        self.history_transaction(chain, config, None, &|| Ok(()))
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn history_transaction(
        &self,
        chain: &str,
        config: &str,
        mut ancestry: Option<&mut Ancestry>,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        if !self.owned_snapshot(chain)? {
            return Ok(false);
        }
        let profile = ProfileSpan::new("history_reuse_validation", chain, false);
        let mut current = Some(chain.to_owned());
        let mut validate_segment = true;
        let mut expected_depth = None;
        let mut count = 0;
        while let Some(identity) = current {
            check()?;
            count += 1;
            ensure!(count <= 64, "snapshot ancestry exceeds bound");
            let receipt = self
                .checked_receipt(&identity)?
                .context("missing history ancestor")?;
            ensure!(
                expected_depth.is_none_or(|depth| depth == receipt.depth),
                "history depth mismatch"
            );
            expected_depth = Some(receipt.depth - 1);
            current = receipt.parent.clone();
            let checkpoint = receipt.version == VERSION;
            if validate_segment {
                let reused = match ancestry.as_deref_mut() {
                    Some(cache) => cache.contains(self, &identity, config, check)?,
                    None => false,
                };
                if !reused {
                    self.reconstruct(&identity, receipt, config, ANCESTRY_CACHE_BYTES, None)?;
                }
            }
            validate_segment = checkpoint;
        }
        ensure!(expected_depth == Some(0), "incomplete snapshot ancestry");
        profile.items_success(count);
        Ok(true)
    }

    fn verified_tree(&self, chain: &str, config: &str) -> anyhow::Result<Option<Verified>> {
        let Some(receipt) = self.checked_receipt(chain)? else {
            return Ok(None);
        };
        let mut proof = Vec::new();
        let tree = self.reconstruct(
            chain,
            receipt,
            config,
            ANCESTRY_CACHE_BYTES,
            Some(&mut proof),
        )?;
        Ok(Some(Verified { tree, proof }))
    }

    pub(crate) fn contains_transaction(
        &self,
        chain: &str,
        config: &str,
        ancestry: &mut Ancestry,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<bool> {
        check()?;
        if !ancestry.enabled() {
            return self.contains(chain, config);
        }
        if ancestry.contains(self, chain, config, check)? {
            return Ok(true);
        }
        if let Some(verified) = self.verified_tree(chain, config)? {
            ancestry.put(config, verified);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn contains(&self, chain: &str, config: &str) -> anyhow::Result<bool> {
        Ok(self.checked_tree(chain, config)?.is_some())
    }

    pub fn prepare(
        &self,
        parent: Option<&str>,
        diff_id: &str,
        blob: &str,
        media_type: &str,
        config: &str,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<String> {
        self.prepare_input(
            Preparation {
                parent,
                diff_id,
                blob,
                media_type,
                config,
            },
            check,
            None,
            None,
        )
    }

    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn prepare_stream(
        &self,
        preparation: Preparation<'_>,
        source: &mut dyn Read,
        size: u64,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<String> {
        self.prepare_input(preparation, check, Some((source, size)), None)
    }

    pub(crate) fn prepare_transaction(
        &self,
        preparation: Preparation<'_>,
        incoming: Option<(&mut dyn Read, u64)>,
        ancestry: &mut Ancestry,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<String> {
        let enabled = ancestry.enabled();
        let result = self.prepare_input(
            preparation,
            check,
            incoming,
            enabled.then_some(&mut *ancestry),
        );
        if result.is_err() {
            ancestry.clear();
        }
        result
    }

    fn prepare_input(
        &self,
        preparation: Preparation<'_>,
        check: &impl Fn() -> anyhow::Result<()>,
        incoming: Option<(&mut dyn Read, u64)>,
        mut ancestry: Option<&mut Ancestry>,
    ) -> anyhow::Result<String> {
        let Preparation {
            parent,
            diff_id,
            blob,
            media_type,
            config,
        } = preparation;
        check()?;
        let started = Instant::now();
        let mut timings = Timings::default();
        let chain = snapshot_chain(parent, diff_id, config)?;
        let profile = ProfileSpan::new("prepare_layer", &chain, true);
        let lookup = ProfileSpan::new("snapshot_lookup", &chain, false);
        let exists = match ancestry.as_deref_mut() {
            Some(cache) => self.contains_transaction(&chain, config, cache, check)?,
            None => self.contains(&chain, config)?,
        };
        if exists {
            ensure!(incoming.is_none(), "stream reservation already published");
            ProfileOperation::new("layer_reused").success(0);
            lookup.success(0);
            profile.success(0);
            return Ok(chain);
        }
        lookup.success(0);
        let parent_profile = ProfileSpan::new("parent_receipt_and_tree", &chain, true);
        let mut proof = Vec::new();
        let (mut tree, depth) =
            if let (Some(parent), Some(cache)) = (parent, ancestry.as_deref_mut()) {
                let verified = match cache.take(self, parent, config, check)? {
                    Some(verified) => verified,
                    None => self
                        .verified_tree(parent, config)?
                        .context("missing parent snapshot")?,
                };
                let depth = verified.depth();
                proof = verified.proof;
                (verified.tree, depth)
            } else if let Some(parent) = parent {
                self.checked_tree(parent, config)?
                    .context("missing parent snapshot")?
            } else {
                (Tree::new(), 0)
            };
        parent_profile.items_success(tree.len() as u64);
        ensure!(depth < 64, "snapshot history exceeds bound");
        let transaction = tempfile::tempdir_in(self.root.join("staging"))?;
        let payloads = transaction.path().join("payloads");
        fs::create_dir(&payloads)?;
        let mut snapshot_charge = self.charge();
        let mut blob_charge = self.charge();
        let mut retained = if incoming.is_some() {
            Some(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(transaction.path().join("stream-blob"))?,
            )
        } else {
            None
        };
        let received = std::cell::Cell::new(0);
        let (source, compressed_size): (Box<dyn Read + '_>, u64) =
            if let Some((source, size)) = incoming {
                ensure!(
                    size > 0 && size <= packed::BYTE_LIMIT,
                    "invalid layer stream size"
                );
                blob_charge.reserve(size)?;
                (
                    Box::new(Tee {
                        source: source.take(size),
                        file: retained.as_mut().unwrap(),
                        received: &received,
                    }),
                    size,
                )
            } else {
                let source = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(self.blob(blob)?)?;
                let metadata = source.metadata()?;
                ensure!(
                    metadata.is_file() && metadata.len() <= packed::BYTE_LIMIT,
                    "invalid layer blob"
                );
                (Box::new(source), metadata.len())
            };
        let streaming = ProfileSpan::new("stream_decode_extract", &chain, true);
        let (entries, size) = crate::layer_stream::extract(
            source,
            crate::layer_stream::Descriptor {
                blob,
                diff_id,
                media_type,
                size: compressed_size,
                depth,
                config,
            },
            &payloads,
            check,
            &mut |bytes| snapshot_charge.reserve(bytes),
        )
        .with_context(|| {
            format!(
                "layer extraction failed: received={} declared={compressed_size}",
                received.get()
            )
        })?;
        streaming.success(size);
        check()?;
        let inherited_profile = ProfileSpan::new("inherited_index", &chain, false);
        // Locate immutable inherited payloads. Ordinary unchanged files stay
        // in their lower; affected aliases/checkpoints copy one inode per group.
        let inherited = if let Some(parent) = parent {
            self.physical_files(parent)?
        } else {
            InheritedFiles::default()
        };
        inherited_profile.items_success(inherited.paths.len() as u64);
        let apply_profile = ProfileSpan::new("history_apply", &chain, false);
        let local_allowed = parent.is_some() && inherited.lower_count < LOWER_LIMIT;
        let semantic = cfg!(target_os = "linux") && local_allowed;
        let delta = if local_allowed && (semantic || delta_supported(&tree, &entries)) {
            Some(entries.clone())
        } else {
            ProfileOperation::new(if parent.is_none() {
                "checkpoint_base"
            } else if !local_allowed {
                "checkpoint_lower_limit"
            } else {
                "checkpoint_platform_semantics"
            })
            .success(0);
            None
        };
        let previous = delta
            .as_ref()
            .filter(|_| semantic)
            .map(|entries| parent_for_plan(&tree, entries));
        layer_format::apply(&mut tree, entries, packed::RECORD_LIMIT)?;
        let plan = previous.as_ref().and_then(|previous| {
            delta
                .as_ref()
                .map(|entries| crate::layer_delta::plan(previous, &tree, entries))
        });
        drop(previous);
        apply_profile.items_success(tree.len() as u64);
        let metadata_profile = ProfileSpan::new("root_metadata_validation", &chain, false);
        let mut root = Root {
            config_digest: config.to_owned(),
            records: layer_format::records(&tree)
                .map(|(record, _)| record)
                .collect(),
        }
        .validate_disk_metadata()?;
        metadata_profile.items_success(root.records.len() as u64);
        timings.validation_ns = started.elapsed().as_nanos() as u64;
        let extraction_profile = ProfileSpan::new("filesystem_construction", &chain, true);
        let extraction = Instant::now();
        let image = transaction.path().join("root");
        fs::create_dir(&image)?;
        // Checkpoints materialize the validated root verbatim. Only a local
        // delta needs a separate record order and hard-link target selection.
        let local_records = plan
            .as_ref()
            .map(|plan| local_paths(&tree, plan.paths.iter().map(String::as_str)))
            .or_else(|| delta.as_ref().map(|entries| local_tree(&tree, entries)))
            .map(|local| {
                layer_format::records(&local)
                    .map(|(record, _)| record)
                    .collect::<Vec<_>>()
            });
        let extraction_records = local_records.as_deref().unwrap_or(&root.records);
        let extraction_count = extraction_records.len();
        #[cfg(target_os = "linux")]
        let mut cold_payloads = Vec::new();
        let mut extents = BTreeMap::new();
        for record in extraction_records {
            check()?;
            let target = image.join(&record.path);
            let operation = ProfileOperation::new(if crate::startup_profile::enabled() {
                match record.kind {
                    Kind::Directory => "mkdir",
                    Kind::Symlink => "symlink",
                    Kind::Hardlink => "explicit_hardlink",
                    Kind::File if tree[&record.path].layer < depth => "inherited_materialization",
                    Kind::File => "new_file_link",
                }
            } else {
                "disabled"
            });
            match record.kind {
                Kind::Directory => fs::create_dir(&target)?,
                Kind::Symlink => {
                    symlink(&record.target, &target)?;
                    owner(self, &target, record)?;
                }
                Kind::Hardlink => fs::hard_link(image.join(&record.target), &target)?,
                Kind::File => {
                    let entry = &tree[&record.path];
                    extents.insert(
                        record.path.clone(),
                        Extent {
                            layer: entry.layer,
                            start: entry.data.start,
                            end: entry.data.end,
                        },
                    );
                    if entry.layer < depth {
                        let source = inherited
                            .paths
                            .get(&(entry.layer, entry.data.start, entry.data.end))
                            .context("missing inherited file")?;
                        ensure!(
                            source.symlink_metadata()?.is_file(),
                            "invalid inherited file"
                        );
                        let bytes = entry.data.end - entry.data.start;
                        snapshot_charge.reserve(bytes)?;
                        let mut input = OpenOptions::new()
                            .read(true)
                            .custom_flags(libc::O_NOFOLLOW)
                            .open(source)?;
                        ensure!(
                            input.metadata()?.len() == bytes,
                            "inherited extent length mismatch"
                        );
                        let mut output = File::create_new(&target)?;
                        let mut buffer = [0; 64 * 1024];
                        let mut remaining = bytes;
                        while remaining > 0 {
                            check()?;
                            let size = remaining.min(buffer.len() as u64) as usize;
                            input.read_exact(&mut buffer[..size])?;
                            output.write_all(&buffer[..size])?;
                            remaining -= size as u64;
                        }
                        owner(self, &target, record)?;
                        #[cfg(not(target_os = "linux"))]
                        output.sync_all()?;
                    } else {
                        // Payload bytes were written once while both content
                        // digests were verified. Link that private inode into the
                        // validated namespace without another payload pass.
                        fs::hard_link(payloads.join(entry.data.start.to_string()), &target)?;
                        // Only new, private inodes. Keep small files hot and
                        // bound the extra descriptors even for very large layers.
                        #[cfg(target_os = "linux")]
                        if entry.data.end - entry.data.start >= 1024 * 1024
                            && cold_payloads.len() < 32
                        {
                            if let Ok(file) = OpenOptions::new()
                                .read(true)
                                .custom_flags(libc::O_NOFOLLOW)
                                .open(&target)
                            {
                                cold_payloads.push(file);
                            }
                        }
                        owner(self, &target, record)?;
                        #[cfg(not(target_os = "linux"))]
                        File::open(&target)?.sync_all()?;
                    }
                }
            }
            operation.success(
                if record.kind == Kind::File && tree[&record.path].layer < depth {
                    tree[&record.path].data.end - tree[&record.path].data.start
                } else {
                    0
                },
            );
        }
        drop(inherited);
        #[cfg(target_os = "linux")]
        if let Some(plan) = &plan {
            crate::layer_delta::markers(plan, &image)?;
        }
        // Set directory permissions after descendants; never chmod/chown an
        // inherited regular inode shared with an already committed snapshot.
        for record in extraction_records
            .iter()
            .rev()
            .filter(|r| r.kind == Kind::Directory)
        {
            check()?;
            owner(self, &image.join(&record.path), record)?;
            #[cfg(not(target_os = "linux"))]
            File::open(image.join(&record.path))?.sync_all()?;
        }
        drop(local_records);
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755))?;
        #[cfg(not(target_os = "linux"))]
        File::open(&image)?.sync_all()?;
        if delta.is_some() {
            File::create_new(transaction.path().join(if semantic {
                "layer-local-v3"
            } else {
                "layer-local-v2"
            }))?
            .sync_all()?;
        }
        write_json(
            &transaction.path().join("hardlinks.json"),
            &root.link_groups(),
        )?;
        if delta.is_some() {
            // The validated full namespace is no longer needed by a delta.
            root.records = Vec::new();
        }
        let receipt = Receipt {
            version: if semantic {
                SEMANTIC_VERSION
            } else if delta.is_some() {
                DELTA_VERSION
            } else {
                VERSION
            },
            parent: parent.map(str::to_owned),
            diff_id: diff_id.to_owned(),
            blob: blob.to_owned(),
            depth: depth + 1,
            root,
            extents,
            delta,
        };
        if ancestry.is_some() {
            proof.push(Proof::new(&chain, &receipt)?);
        }
        write_json(&transaction.path().join("receipt.json"), &receipt)?;
        // Preserve the original temporary receipt's lifetime: metadata need not
        // remain resident through payload cleanup, synchronization or publication.
        drop(receipt);
        snapshot_charge.reserve(
            transaction.path().join("receipt.json").metadata()?.len()
                + transaction.path().join("hardlinks.json").metadata()?.len(),
        )?;
        fs::set_permissions(transaction.path(), fs::Permissions::from_mode(0o711))?;
        // Discard private payload names; published root entries retain their
        // inodes. Nothing from the transaction is visible before publication.
        fs::remove_dir_all(&payloads)?;
        extraction_profile.items_success(extraction_count as u64);
        timings.extraction_ns = extraction.elapsed().as_nanos() as u64;
        if let Some(file) = retained {
            check()?;
            let publish = ProfileSpan::new("stream_blob_sync_publish", blob, true);
            file.sync_all()?;
            #[cfg(target_os = "linux")]
            release_install_cache(&file);
            let staged = transaction.path().join("stream-blob");
            match fs::hard_link(&staged, self.blob(blob)?) {
                Ok(()) => blob_charge.commit(),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // Another ancestry can publish the same blob concurrently.
                    // Verify that immutable destination before reusing it.
                    let mut existing = OpenOptions::new()
                        .read(true)
                        .custom_flags(libc::O_NOFOLLOW)
                        .open(self.blob(blob)?)?;
                    ensure!(
                        existing.metadata()?.is_file()
                            && existing.metadata()?.len() == compressed_size,
                        "existing stream blob length differs"
                    );
                    let mut hash = Sha256::new();
                    let mut buffer = [0; 64 * 1024];
                    loop {
                        check()?;
                        let size = existing.read(&mut buffer)?;
                        if size == 0 {
                            break;
                        }
                        let hashing = ProfileOperation::new("stream_existing_blob_sha256");
                        hash.update(&buffer[..size]);
                        hashing.success(size as u64);
                    }
                    ensure!(
                        hex(&hash.finalize()) == suffix(blob)?,
                        "existing stream blob digest differs"
                    );
                }
                Err(error) => return Err(error.into()),
            }
            fs::remove_file(staged)?;
            File::open(self.root.join("blobs"))?.sync_all()?;
            publish.success(compressed_size);
        }
        let sync_profile = ProfileSpan::new("snapshot_sync", &chain, true);
        let synchronization = Instant::now();
        let directory = File::open(transaction.path())?;
        #[cfg(target_os = "linux")]
        {
            if unsafe { libc::syncfs(directory.as_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        #[cfg(not(target_os = "linux"))]
        directory.sync_all()?;
        #[cfg(target_os = "linux")]
        for file in cold_payloads {
            release_install_cache(&file);
        }
        sync_profile.success(0);
        timings.sync_ns = synchronization.elapsed().as_nanos() as u64;
        check()?;
        let destination = self.snapshot(&chain)?;
        ensure!(
            !destination.try_exists()?,
            "snapshot reservation was not exclusive"
        );
        let publication = Instant::now();
        let publication_profile = ProfileSpan::new("atomic_publication", &chain, true);
        fs::rename(transaction.path(), destination)?;
        snapshot_charge.commit();
        File::open(self.root.join("snapshots"))?.sync_all()?;
        timings.publication_ns = publication.elapsed().as_nanos() as u64;
        self.timings.lock().unwrap().insert(chain.clone(), timings);
        publication_profile.success(0);
        if let Some(cache) = ancestry {
            cache.put(config, Verified { tree, proof });
        }
        profile.success(0);
        Ok(chain)
    }
}

// Preserve the existing materializer for operations whose OverlayFS translation
// has not been qualified. This is a checkpoint, not a relaxed semantic check.
fn delta_supported(parent: &Tree, entries: &BTreeMap<String, Entry>) -> bool {
    entries.iter().all(|(path, entry)| {
        !path.rsplit('/').next().unwrap_or("").starts_with(".wh.")
            && parent
                .get(path)
                .is_none_or(|previous| previous.kind == entry.kind)
            && (entry.kind != Kind::Hardlink
                || entries
                    .get(&entry.target)
                    .is_some_and(|target| target.kind == Kind::File))
    })
}

// For a small additive layer the overlay planner only needs prior kinds at
// touched paths and ancestors. A whiteout or directory replacement can remove
// descendants anywhere below it, so retain the full parent in those cases.
fn parent_for_plan(tree: &Tree, entries: &BTreeMap<String, Entry>) -> Tree {
    if entries.len() >= tree.len()
        || entries.iter().any(|(path, entry)| {
            path.rsplit('/').next().unwrap_or("").starts_with(".wh.")
                || entry.kind == Kind::Hardlink
                || (entry.kind != Kind::Directory
                    && tree
                        .get(path)
                        .is_some_and(|old| old.kind == Kind::Directory))
        })
    {
        return tree.clone();
    }
    local_tree(tree, entries)
}

fn local_paths<'a>(tree: &Tree, paths: impl Iterator<Item = &'a str>) -> Tree {
    let mut local = Tree::new();
    for path in paths {
        if let Some(entry) = tree.get(path) {
            local.insert(path.to_owned(), entry.clone());
        }
        for (index, _) in path.match_indices('/') {
            let ancestor = &path[..index];
            if let Some(entry) = tree.get(ancestor) {
                local.insert(ancestor.to_owned(), entry.clone());
            }
        }
    }
    local
}
fn local_tree(tree: &Tree, entries: &BTreeMap<String, Entry>) -> Tree {
    local_paths(tree, entries.keys().map(String::as_str))
}

fn write_json(path: &Path, value: &impl Serialize) -> anyhow::Result<()> {
    let profile = ProfileOperation::new("receipt_serialize_sync");
    let file = File::create_new(path)?;
    // Coalesce serde's small writes and propagate the final flush error before
    // checking size or making the receipt durable.
    let mut writer = BufWriter::new(&file);
    serde_json::to_writer(&mut writer, value)?;
    writer.flush()?;
    ensure!(file.metadata()?.len() <= RECEIPT_LIMIT, MetadataLimit);
    file.sync_all()?;
    profile.success(0);
    Ok(())
}

fn owner(_store: &Store, path: &Path, record: &crate::oci::Record) -> anyhow::Result<()> {
    let profile = ProfileOperation::new("ownership_permissions");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let bases = (crate::spec::UID_BASE, crate::spec::GID_BASE);
        #[cfg(test)]
        let bases = _store.test_owner_base.unwrap_or(bases);
        let result =
            unsafe { libc::lchown(path.as_ptr(), bases.0 + record.uid, bases.1 + record.gid) };
        if result != 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    if record.kind != Kind::Symlink {
        fs::set_permissions(path, fs::Permissions::from_mode(record.mode))?;
    }
    profile.success(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    const CONFIG: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const TAR: &str = "application/vnd.oci.image.layer.v1.tar";

    #[test]
    fn sha256_known_vectors_match_for_single_and_multiple_blocks() {
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut hash = Sha256::new();
        for _ in 0..1000 {
            hash.update([b'a'; 1000]);
        }
        assert_eq!(
            hex(&hash.finalize()),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    fn archive(entries: &[(&str, u8, &str)]) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for &(path, kind, data) in entries {
            let mut header = tar::Header::new_ustar();
            header.set_entry_type(tar::EntryType::new(kind));
            header.set_uid(0);
            header.set_gid(0);
            header.set_mode(if kind == b'5' { 0o755 } else { 0o644 });
            if matches!(kind, b'1' | b'2') {
                header.set_link_name(data).unwrap();
            }
            let bytes = if kind == b'0' { data.as_bytes() } else { &[] };
            header.set_size(bytes.len() as u64);
            tar.append_data(&mut header, path, bytes).unwrap();
        }
        tar.into_inner().unwrap()
    }

    fn put(store: &Store, bytes: &[u8]) -> String {
        let digest = format!("sha256:{}", hex(&Sha256::digest(bytes)));
        if !store.has_blob(&digest, bytes.len() as u64).unwrap() {
            store
                .put_blob(&digest, bytes.len() as u64, &mut &*bytes, &|| Ok(()))
                .unwrap();
        }
        digest
    }

    fn logical_file(store: &Store, chain: &str, path: &str) -> Vec<u8> {
        let tree = store.tree(chain, CONFIG).unwrap();
        let entry = &tree[path];
        let files = store.physical_files(chain).unwrap();
        fs::read(&files.paths[&(entry.layer, entry.data.start, entry.data.end)]).unwrap()
    }

    #[test]
    fn binding_reads_are_buffered_and_reject_trailing_data() {
        struct Reads<'a> {
            bytes: &'a [u8],
            calls: usize,
        }
        impl Read for Reads<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.calls += 1;
                self.bytes.read(buf)
            }
        }
        let mut bytes = serde_json::to_vec(&Binding {
            chain: CONFIG.into(),
            manifest: CONFIG.into(),
        })
        .unwrap();
        let mut input = Reads {
            bytes: &bytes,
            calls: 0,
        };
        assert_eq!(Binding::read(&mut input).unwrap().chain, CONFIG);
        assert_eq!(input.calls, 2); // one read for the binding and one for EOF
        bytes.extend_from_slice(b"{}");
        assert!(Binding::read(bytes.as_slice()).is_err());
    }

    #[test]
    fn buffered_snapshot_metadata_persists_the_final_partial_buffer() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("hardlinks.json");
        let groups: BTreeMap<_, _> = (0..1024)
            .map(|i| (format!("dir/file-{i}"), vec![format!("dir/link-{i}")]))
            .collect();
        write_json(&path, &groups).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            serde_json::to_vec(&groups).unwrap()
        );
        assert!(write_json(&path, &groups).is_err());
    }

    #[test]
    fn preparation_reuses_receipts_within_each_walk_and_rechecks_on_next_request() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let base = put(&store, &archive(&[("base", b'0', "data")]));
        let parent = store
            .prepare(None, &base, &base, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let patch = put(&store, &archive(&[("next", b'0', "next")]));
        let reads = |scope: crate::startup_profile::Scope| {
            scope
                .finish(true)
                .unwrap()
                .rows
                .iter()
                .filter(|r| r.stage == "receipt_read_parse")
                .map(|r| r.count)
                .sum::<u64>()
        };

        let scope = crate::startup_profile::Scope::start(true, "prepare".into());
        let child = store
            .prepare(Some(&parent), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        // One reconstruction and one physical extent walk.
        assert_eq!(reads(scope), 2);

        let scope = crate::startup_profile::Scope::start(true, "history".into());
        assert!(store.contains_history(&child, CONFIG).unwrap());
        // Both marker checks plus the checkpoint read during delta replay.
        assert_eq!(reads(scope), 3);

        let path = store.snapshot(&parent).unwrap().join("receipt.json");
        fs::write(path, b"{}").unwrap();
        assert!(store.contains_history(&child, CONFIG).is_err());
    }

    #[test]
    fn small_layer_plans_match_full_parent_overlay_semantics() {
        let parse = |items: &[(&str, u8, &str)], depth| {
            let bytes = archive(items);
            let size = bytes.len() as u64;
            layer_format::archive(&mut io::Cursor::new(bytes), size, depth, 32, CONFIG).unwrap()
        };
        let mut base = Tree::new();
        let entries = parse(
            &[
                ("dir/old", b'0', "original"),
                ("dir/alias", b'1', "dir/old"),
                ("sibling", b'0', "unchanged"),
                ("deep/dir/leaf", b'0', "untouched"),
            ],
            0,
        );
        layer_format::apply(&mut base, entries, 32).unwrap();
        for (change, reduced) in [
            (("dir/new", b'0', "added"), true),
            (("dir/old", b'0', "replacement"), true),
            (("new/branch/file", b'0', "fresh"), true),
            (("sibling", b'5', ""), true),
            (("alias", b'1', "dir/old"), false),
            (("dir", b'0', "file"), false),
            (("dir/.wh.old", b'0', ""), false),
            (("dir/.wh..wh..opq", b'0', ""), false),
        ] {
            let delta = parse(&[change], 1);
            let parent = parent_for_plan(&base, &delta);
            assert_eq!(parent.len() < base.len(), reduced);
            let mut merged = base.clone();
            layer_format::apply(&mut merged, delta.clone(), 32).unwrap();
            let expected = crate::layer_delta::plan(&base, &merged, &delta);
            let actual = crate::layer_delta::plan(&parent, &merged, &delta);
            assert_eq!(actual.paths, expected.paths);
            assert_eq!(actual.whiteouts, expected.whiteouts);
            assert_eq!(actual.opaque, expected.opaque);
        }
    }

    #[test]
    fn layer_local_receipts_reconstruct_without_inherited_namespace_and_survive_restart() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let base = put(
            &store,
            &archive(&[("old", b'0', "base"), ("dir/kept", b'0', "keep")]),
        );
        let parent = store
            .prepare(None, &base, &base, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let patch = put(
            &store,
            &archive(&[("dir/new", b'0', "new"), ("dir/alias", b'1', "dir/new")]),
        );
        let child = store
            .prepare(Some(&parent), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let receipt = store.receipt(&child).unwrap();
        assert_eq!(
            receipt.version,
            if cfg!(target_os = "linux") {
                SEMANTIC_VERSION
            } else {
                DELTA_VERSION
            }
        );
        assert!(receipt.root.records.is_empty());
        assert_eq!(receipt.delta.unwrap().len(), 2);
        let root = store.snapshot(&child).unwrap().join("root");
        assert!(!root.join("old").exists());
        assert!(!root.join("dir/kept").exists());
        assert_eq!(
            root.join("dir/new").metadata().unwrap().ino(),
            root.join("dir/alias").metadata().unwrap().ino()
        );
        assert_eq!(logical_file(&store, &child, "old"), b"base");
        assert_eq!(logical_file(&store, &child, "dir/kept"), b"keep");
        assert_eq!(logical_file(&store, &child, "dir/alias"), b"new");
        assert_eq!(
            store.lower_roots(&child).unwrap(),
            vec![root, store.snapshot(&parent).unwrap().join("root")]
        );
        store.bind(CONFIG, &patch, &child).unwrap();
        let path = store.root.clone();
        drop(store);
        let store = Store::open(path).unwrap();
        assert!(store.contains(&child, CONFIG).unwrap());
        store.prune().unwrap();
        assert!(store.contains(&parent, CONFIG).unwrap());
        assert_eq!(logical_file(&store, &child, "dir/new"), b"new");
    }

    #[test]
    fn delta_parent_checkpoint_preserves_whiteouts_and_inherited_hardlinks() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let base = put(
            &store,
            &archive(&[("kept", b'0', "base"), ("dir/old", b'0', "old")]),
        );
        let parent = store
            .prepare(None, &base, &base, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let patch = put(&store, &archive(&[("local", b'0', "delta")]));
        let child = store
            .prepare(Some(&parent), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let final_layer = put(
            &store,
            &archive(&[
                ("alias", b'1', "local"),
                ("dir/.wh..wh..opq", b'0', ""),
                ("dir/new", b'0', "new"),
            ]),
        );
        let final_chain = store
            .prepare(
                Some(&child),
                &final_layer,
                &final_layer,
                TAR,
                CONFIG,
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(
            store.receipt(&final_chain).unwrap().version,
            if cfg!(target_os = "linux") {
                SEMANTIC_VERSION
            } else {
                VERSION
            }
        );
        let root = store.snapshot(&final_chain).unwrap().join("root");
        assert!(!root.join("dir/old").exists());
        assert_eq!(logical_file(&store, &final_chain, "kept"), b"base");
        assert_eq!(fs::read(root.join("alias")).unwrap(), b"delta");
        assert_eq!(
            root.join("alias").metadata().unwrap().ino(),
            root.join("local").metadata().unwrap().ino()
        );
        assert_eq!(logical_file(&store, &child, "dir/old"), b"old");
        assert_eq!(
            store.lower_roots(&final_chain).unwrap().len(),
            if cfg!(target_os = "linux") { 3 } else { 1 }
        );
    }

    #[test]
    fn transaction_reuse_preserves_links_and_validates_every_receipt() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let mut cache = Ancestry::new(Arc::default());
        let base = put(
            &store,
            &archive(&[("base", b'0', "data"), ("alias", b'1', "base")]),
        );
        let first = store
            .prepare_transaction(
                Preparation {
                    parent: None,
                    diff_id: &base,
                    blob: &base,
                    media_type: TAR,
                    config: CONFIG,
                },
                None,
                &mut cache,
                &|| Ok(()),
            )
            .unwrap();
        let scope = crate::startup_profile::Scope::start(true, "transaction-reuse".into());
        let verified = cache
            .take(&store, &first, CONFIG, &|| Ok(()))
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&verified.tree["base"], &verified.tree["alias"]));
        cache.put(CONFIG, verified);
        let patch = put(&store, &archive(&[("next", b'0', "next")]));
        let child = store
            .prepare_transaction(
                Preparation {
                    parent: Some(&first),
                    diff_id: &patch,
                    blob: &patch,
                    media_type: TAR,
                    config: CONFIG,
                },
                None,
                &mut cache,
                &|| Ok(()),
            )
            .unwrap();
        assert!(
            store
                .history_transaction(&child, CONFIG, Some(&mut cache), &|| Ok(()))
                .unwrap()
        );
        let report = scope.finish(true).unwrap();
        assert!(
            report
                .rows
                .iter()
                .filter(|r| r.stage == "verified_ancestry_hit")
                .map(|r| r.count)
                .sum::<u64>()
                >= 3
        );
        assert!(
            !report
                .rows
                .iter()
                .any(|r| r.stage == "parent_tree_reconstruction")
        );
        let cached = cache
            .take(&store, &child, CONFIG, &|| Ok(()))
            .unwrap()
            .unwrap();
        let uncached = store.tree(&child, CONFIG).unwrap();
        assert_eq!(
            serde_json::to_value(
                layer_format::records(&cached.tree)
                    .map(|(r, _)| r)
                    .collect::<Vec<_>>()
            )
            .unwrap(),
            serde_json::to_value(
                layer_format::records(&uncached)
                    .map(|(r, _)| r)
                    .collect::<Vec<_>>()
            )
            .unwrap()
        );
        cache.put(CONFIG, cached);
        let other = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert!(
            cache
                .take(&store, &child, other, &|| Ok(()))
                .unwrap()
                .is_none()
        );
        // A validly encoded, identity-preserving ancestor edit must not be hidden.
        let path = store.snapshot(&first).unwrap().join("receipt.json");
        let mut receipt = store.receipt(&first).unwrap();
        receipt
            .root
            .records
            .iter_mut()
            .find(|r| r.path == "base")
            .unwrap()
            .mode = 0o600;
        fs::write(path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        assert!(cache.take(&store, &child, CONFIG, &|| Ok(())).is_err());
        assert!(
            cache
                .take(&store, &child, CONFIG, &|| Ok(()))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn disabled_transaction_uses_the_original_reconstruction_path() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let blob = put(&store, &archive(&[("base", b'0', "data")]));
        let mut cache = Ancestry::new(Arc::default());
        cache.set_enabled(false);
        let scope = crate::startup_profile::Scope::start(true, "disabled-transaction".into());
        let chain = store
            .prepare_transaction(
                Preparation {
                    parent: None,
                    diff_id: &blob,
                    blob: &blob,
                    media_type: TAR,
                    config: CONFIG,
                },
                None,
                &mut cache,
                &|| Ok(()),
            )
            .unwrap();
        assert!(
            store
                .contains_transaction(&chain, CONFIG, &mut cache, &|| Ok(()))
                .unwrap()
        );
        assert!(
            store
                .history_transaction(&chain, CONFIG, Some(&mut cache), &|| Ok(()))
                .unwrap()
        );
        store
            .bind_transaction(CONFIG, &blob, &chain, Some(&mut cache), &|| Ok(()))
            .unwrap();
        let report = scope.finish(true).unwrap();
        assert!(
            !report
                .rows
                .iter()
                .any(|r| r.stage.starts_with("verified_ancestry_"))
        );
        assert_eq!(
            report
                .rows
                .iter()
                .filter(|r| r.stage == "parent_tree_reconstruction")
                .map(|r| r.count)
                .sum::<u64>(),
            3
        );
        cache.set_enabled(true);
        assert!(
            store
                .contains_transaction(&chain, CONFIG, &mut cache, &|| Ok(()))
                .unwrap()
        );
        cache.set_enabled(false);
        cache.set_enabled(true);
        assert!(
            cache
                .take(&store, &chain, CONFIG, &|| Ok(()))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn transaction_reuse_rejects_missing_roots_and_cancellation() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let blob = put(&store, &archive(&[("base", b'0', "data")]));
        let chain = store
            .prepare(None, &blob, &blob, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let mut cache = Ancestry::new(Arc::default());
        assert!(
            store
                .contains_transaction(&chain, CONFIG, &mut cache, &|| Ok(()))
                .unwrap()
        );
        assert!(
            cache
                .take(&store, &chain, CONFIG, &|| anyhow::bail!("cancelled"))
                .is_err()
        );
        assert!(
            store
                .contains_transaction(&chain, CONFIG, &mut cache, &|| Ok(()))
                .unwrap()
        );
        fs::rename(
            store.snapshot(&chain).unwrap().join("root"),
            temp.path().join("saved-root"),
        )
        .unwrap();
        assert!(cache.take(&store, &chain, CONFIG, &|| Ok(())).is_err());
        fs::rename(
            temp.path().join("saved-root"),
            store.snapshot(&chain).unwrap().join("root"),
        )
        .unwrap();
        assert!(
            store
                .contains_transaction(&chain, CONFIG, &mut cache, &|| Ok(()))
                .unwrap()
        );
        File::create(store.snapshot(&chain).unwrap().join("layer-local-v3")).unwrap();
        assert!(cache.take(&store, &chain, CONFIG, &|| Ok(())).is_err());
    }

    #[test]
    fn ancestry_cache_is_bounded_equivalent_and_request_local() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let mut chain = None;
        let mut base = String::new();
        for name in ["base", "middle", "last"] {
            let blob = put(&store, &archive(&[(name, b'0', name)]));
            chain = Some(
                store
                    .prepare(chain.as_deref(), &blob, &blob, TAR, CONFIG, &|| Ok(()))
                    .unwrap(),
            );
            if base.is_empty() {
                base = chain.clone().unwrap();
            }
        }
        let chain = chain.unwrap();
        let charge = store.receipt(&chain).unwrap().delta_cache_charge();
        let mut outputs = Vec::new();
        let mut reads = Vec::new();
        for budget in [0, charge, ANCESTRY_CACHE_BYTES] {
            let scope = crate::startup_profile::Scope::start(true, "ancestry-cache".into());
            let tree = store.tree_with_budget(&chain, CONFIG, budget).unwrap();
            let report = scope.finish(true).unwrap();
            let cached_bytes: u64 = report
                .rows
                .iter()
                .filter(|r| r.stage == "ancestry_receipt_cached")
                .map(|r| r.bytes)
                .sum();
            assert!(cached_bytes <= budget as u64);
            reads.push(
                report
                    .rows
                    .iter()
                    .filter(|r| r.stage == "receipt_read_parse")
                    .map(|r| r.count)
                    .sum::<u64>(),
            );
            outputs.push(
                serde_json::to_value(
                    layer_format::records(&tree)
                        .map(|(r, _)| r)
                        .collect::<Vec<_>>(),
                )
                .unwrap(),
            );
        }
        assert!(outputs.windows(2).all(|pair| pair[0] == pair[1]));
        assert_eq!(reads, [5, 4, 3]);
        assert_eq!(logical_file(&store, &base, "base"), b"base");
        let path = store.snapshot(&base).unwrap().join("receipt.json");
        let mut bad: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        bad["version"] = serde_json::json!(99);
        fs::write(path, serde_json::to_vec(&bad).unwrap()).unwrap();
        assert!(
            store
                .tree_with_budget(&chain, CONFIG, ANCESTRY_CACHE_BYTES)
                .is_err()
        );
        assert!(store.tree_with_budget(&chain, CONFIG, 0).is_err());
    }

    #[test]
    fn malformed_delta_metadata_never_becomes_a_valid_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let base = put(&store, &archive(&[("base", b'0', "base")]));
        let parent = store
            .prepare(None, &base, &base, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let patch = put(&store, &archive(&[("new", b'0', "new")]));
        let child = store
            .prepare(Some(&parent), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let path = store.snapshot(&child).unwrap().join("receipt.json");
        let original: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for fault in 0..5 {
            let mut value = original.clone();
            match fault {
                0 => value["delta"]["new"]["layer"] = serde_json::json!(usize::MAX),
                1 => value["extents"]["new"]["end"] = serde_json::json!(0),
                2 => value["version"] = serde_json::json!(99),
                3 => value["delta"]["new"]["mode"] = serde_json::json!(0o7777),
                _ => value["parent"] = serde_json::json!(child),
            }
            fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            assert!(store.contains(&child, CONFIG).is_err());
        }
        fs::write(path, serde_json::to_vec(&original).unwrap()).unwrap();
        assert!(store.contains(&child, CONFIG).unwrap());
    }

    #[test]
    fn long_delta_history_uses_bounded_full_checkpoint() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let mut chain = None;
        for index in 0..=LOWER_LIMIT {
            let path = format!("file{index}");
            let blob = put(&store, &archive(&[(&path, b'0', "data")]));
            chain = Some(
                store
                    .prepare(chain.as_deref(), &blob, &blob, TAR, CONFIG, &|| Ok(()))
                    .unwrap(),
            );
            assert!(store.lower_roots(chain.as_ref().unwrap()).unwrap().len() <= LOWER_LIMIT);
        }
        let chain = chain.unwrap();
        assert_eq!(store.receipt(&chain).unwrap().version, VERSION);
        assert_eq!(store.lower_roots(&chain).unwrap().len(), 1);
        for index in 0..=LOWER_LIMIT {
            assert_eq!(
                logical_file(&store, &chain, &format!("file{index}")),
                b"data"
            );
        }
        assert!(store.contains_history(&chain, CONFIG).unwrap());
        let mut ancestor = chain.clone();
        while store.receipt(&ancestor).unwrap().depth > 2 {
            ancestor = store.receipt(&ancestor).unwrap().parent.unwrap();
        }
        let snapshot = store.snapshot(&ancestor).unwrap();
        let marker = snapshot.join(if cfg!(target_os = "linux") {
            "layer-local-v3"
        } else {
            "layer-local-v2"
        });
        fs::rename(&marker, snapshot.join("held-marker")).unwrap();
        assert!(store.contains(&chain, CONFIG).unwrap());
        assert!(store.contains_history(&chain, CONFIG).is_err());
        fs::rename(snapshot.join("held-marker"), marker).unwrap();
        let receipt_path = snapshot.join("receipt.json");
        let original = fs::read(&receipt_path).unwrap();
        let mut corrupt: serde_json::Value = serde_json::from_slice(&original).unwrap();
        corrupt["delta"]["file1"]["mode"] = serde_json::json!(0o7777);
        fs::write(&receipt_path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
        assert!(store.contains_history(&chain, CONFIG).is_err());
        fs::write(receipt_path, original).unwrap();
        assert!(store.contains_history(&chain, CONFIG).unwrap());
    }

    #[test]
    fn synced_layer_remains_readable_after_cache_release() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let payload = "cache-test".repeat(128 * 1024);
        let bytes = archive(&[("large", b'0', &payload), ("alias", b'1', "large")]);
        let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        let chain = store
            .prepare_stream(
                Preparation {
                    parent: None,
                    diff_id: &digest,
                    blob: &digest,
                    media_type: TAR,
                    config: CONFIG,
                },
                &mut bytes.as_slice(),
                bytes.len() as u64,
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(fs::read(store.blob(&digest).unwrap()).unwrap(), bytes);
        assert_eq!(logical_file(&store, &chain, "large"), payload.as_bytes());
        assert_eq!(logical_file(&store, &chain, "alias"), payload.as_bytes());
    }

    #[test]
    fn streamed_snapshot_retains_verified_blob_and_does_not_consume_next_frame() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let bytes = archive(&[("file", b'0', "streamed")]);
        let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        let mut framed = bytes.clone();
        framed.extend_from_slice(b"NEXT-FRAME");
        struct Slow {
            source: io::Cursor<Vec<u8>>,
            largest: usize,
        }
        impl Read for Slow {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.largest = self.largest.max(bytes.len());
                std::thread::sleep(std::time::Duration::from_millis(1));
                let count = bytes.len().min(127);
                self.source.read(&mut bytes[..count])
            }
        }
        let mut input = Slow {
            source: io::Cursor::new(framed),
            largest: 0,
        };
        let chain = store
            .prepare_stream(
                Preparation {
                    parent: None,
                    diff_id: &digest,
                    blob: &digest,
                    media_type: TAR,
                    config: CONFIG,
                },
                &mut input,
                bytes.len() as u64,
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(input.source.position(), bytes.len() as u64);
        assert!(input.largest <= 64 * 1024);
        assert_eq!(fs::read(store.blob(&digest).unwrap()).unwrap(), bytes);
        assert_eq!(
            store.blob(&digest).unwrap().metadata().unwrap().mode() & 0o777,
            0o600
        );
        assert_eq!(logical_file(&store, &chain, "file"), b"streamed");
        assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
        assert_eq!(
            store.used.load(Ordering::Acquire),
            allocated(&store.root).unwrap()
        );
    }

    #[test]
    fn quota_during_extraction_drains_one_body_and_releases_all_reservations() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::open(temp.path().join("store")).unwrap();
        let mut bytes = archive(&[("file", b'0', "payload")]);
        let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        let size = bytes.len() as u64;
        store.quota = size;
        assert!(store.check_blob_capacity(size).is_ok());
        assert!(
            store
                .check_blob_capacity(size + 1)
                .unwrap_err()
                .is::<QuotaExceeded>()
        );
        bytes.extend_from_slice(b"next");
        let mut stream = bytes.as_slice();
        let error = crate::layer_stream::receive(&mut stream, size, |body| {
            store.prepare_stream(
                Preparation {
                    parent: None,
                    diff_id: &digest,
                    blob: &digest,
                    media_type: TAR,
                    config: CONFIG,
                },
                body,
                size,
                &|| Ok(()),
            )
        })
        .unwrap_err();
        assert!(error.to_string().contains("layer extraction failed"));
        assert_eq!(
            crate::layer_stream::storage_error(&error).unwrap().0,
            crate::wire::LAYER_STORE_FULL
        );
        assert_eq!(stream, b"next");
        assert_eq!(store.used_bytes(), 0);
        for name in ["staging", "blobs", "snapshots"] {
            assert_eq!(store.root.join(name).read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn streamed_snapshot_failures_release_staging_and_quota_without_publication() {
        for fault in 0..5 {
            let temp = tempfile::tempdir().unwrap();
            let store = Store::open(temp.path().join("store")).unwrap();
            let bytes = archive(&[("file", b'0', "streamed")]);
            let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
            let wrong = format!("sha256:{}", "a".repeat(64));
            let mut input = io::Cursor::new(if fault == 0 {
                bytes[..bytes.len() - 1].to_vec()
            } else {
                bytes.clone()
            });
            let calls = std::cell::Cell::new(0);
            let check = || {
                calls.set(calls.get() + 1);
                ensure!(fault != 3 || calls.get() < 12, "injected cancellation");
                Ok(())
            };
            if fault == 4 {
                store.used.store(store.quota - 1, Ordering::Release);
            }
            assert!(
                store
                    .prepare_stream(
                        Preparation {
                            parent: None,
                            diff_id: if fault == 1 { &wrong } else { &digest },
                            blob: if fault == 2 { &wrong } else { &digest },
                            media_type: TAR,
                            config: CONFIG
                        },
                        &mut input,
                        bytes.len() as u64,
                        &check
                    )
                    .is_err()
            );
            assert_eq!(store.root.join("snapshots").read_dir().unwrap().count(), 0);
            assert_eq!(store.root.join("blobs").read_dir().unwrap().count(), 0);
            assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
            assert_eq!(
                store.used.load(Ordering::Acquire),
                if fault == 4 { store.quota - 1 } else { 0 }
            );
        }
    }

    #[test]
    fn streamed_duplicate_blob_on_distinct_parents_has_one_durable_charge() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let mut parents = Vec::new();
        for value in ["one", "two"] {
            let blob = put(&store, &archive(&[("base", b'0', value)]));
            parents.push(
                store
                    .prepare(None, &blob, &blob, TAR, CONFIG, &|| Ok(()))
                    .unwrap(),
            );
        }
        let bytes = archive(&[("file", b'0', "shared")]);
        let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        std::thread::scope(|scope| {
            let jobs: Vec<_> = parents
                .iter()
                .map(|parent| {
                    let store = &store;
                    let bytes = &bytes;
                    let digest = &digest;
                    scope.spawn(move || {
                        let mut input = io::Cursor::new(bytes);
                        store
                            .prepare_stream(
                                Preparation {
                                    parent: Some(parent),
                                    diff_id: digest,
                                    blob: digest,
                                    media_type: TAR,
                                    config: CONFIG,
                                },
                                &mut input,
                                bytes.len() as u64,
                                &|| Ok(()),
                            )
                            .unwrap()
                    })
                })
                .collect();
            let chains: Vec<_> = jobs.into_iter().map(|job| job.join().unwrap()).collect();
            assert_ne!(chains[0], chains[1]);
            for chain in chains {
                assert_eq!(logical_file(&store, &chain, "file"), b"shared");
            }
        });
        assert_eq!(fs::read(store.blob(&digest).unwrap()).unwrap(), bytes);
        assert_eq!(
            store.used.load(Ordering::Acquire),
            allocated(&store.root).unwrap()
        );
        assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
    }

    #[test]
    fn streaming_extract_verifies_both_digests_and_writes_payload_once() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let bytes = archive(&[("file", b'0', "verified payload")]);
        let digest = put(&store, &bytes);
        let scope = crate::startup_profile::Scope::start(true, "extent-copy".into());
        let chain = store
            .prepare(None, &digest, &digest, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let report = scope.finish(true).unwrap();
        let hashes: Vec<_> = report
            .rows
            .iter()
            .filter(|r| matches!(r.stage, "compressed_sha256" | "diffid_sha256"))
            .collect();
        assert_eq!(hashes.len(), 2);
        assert_eq!(
            hashes.iter().map(|r| r.bytes).sum::<u64>(),
            2 * bytes.len() as u64
        );
        let parents: std::collections::BTreeSet<_> = hashes
            .iter()
            .map(|hash| {
                report
                    .rows
                    .iter()
                    .find(|r| r.id == hash.parent)
                    .unwrap()
                    .stage
            })
            .collect();
        assert_eq!(
            parents,
            std::collections::BTreeSet::from(["stream_decode_extract"])
        );
        let writes: Vec<_> = report
            .rows
            .iter()
            .filter(|r| r.stage == "stream_payload_write")
            .collect();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].bytes, b"verified payload".len() as u64);
        assert!(!store.snapshot(&chain).unwrap().join("payloads").exists());
        assert!(
            report
                .rows
                .iter()
                .all(|r| !matches!(r.stage, "decode_spool_diffid" | "spool_read"))
        );
        assert_eq!(
            fs::read(store.snapshot(&chain).unwrap().join("root/file")).unwrap(),
            b"verified payload"
        );
        assert_eq!(report.stack_errors, 0);
    }

    #[test]
    fn streaming_parser_matches_seek_validator_and_rejects_bad_archives() {
        let bytes = archive(&[
            ("dir", b'5', ""),
            ("dir/alias", b'1', "dir/file"),
            ("dir/file", b'0', "payload"),
            ("link", b'2', "dir/file"),
        ]);
        let expected = layer_format::archive(
            &mut io::Cursor::new(&bytes),
            bytes.len() as u64,
            0,
            100,
            CONFIG,
        )
        .unwrap();
        let mut payload = Vec::new();
        let (actual, count) = layer_format::archive_stream(
            &mut bytes.as_slice(),
            packed::BYTE_LIMIT,
            0,
            100,
            CONFIG,
            |_, reader| {
                reader.read_to_end(&mut payload)?;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(expected).unwrap(),
            serde_json::to_value(actual).unwrap()
        );
        assert_eq!(count, bytes.len() as u64);
        assert_eq!(payload, b"payload");
        let mut nonzero = bytes.clone();
        *nonzero.last_mut().unwrap() = 1;
        let mut concatenated = bytes.clone();
        concatenated.extend_from_slice(&bytes);
        let mut traversal = bytes.clone();
        let mut header = tar::Header::new_ustar();
        header.as_mut_bytes().copy_from_slice(&traversal[..512]);
        header.as_mut_bytes()[..100].fill(0);
        header.as_mut_bytes()[..9].copy_from_slice(b"../escape");
        header.set_cksum();
        traversal[..512].copy_from_slice(header.as_bytes());
        for invalid in [
            bytes[..bytes.len() - 1].to_vec(),
            bytes[..bytes.len() - 512].to_vec(),
            nonzero,
            concatenated,
            traversal,
            archive(&[("same", b'0', "a"), ("same", b'0', "b")]),
            archive(&[("link", b'2', "../../escape")]),
        ] {
            assert!(
                layer_format::archive_stream(
                    &mut invalid.as_slice(),
                    packed::BYTE_LIMIT,
                    0,
                    100,
                    CONFIG,
                    |_, reader| {
                        io::copy(reader, &mut io::sink())?;
                        Ok(())
                    }
                )
                .is_err()
            );
        }
    }

    #[test]
    fn streaming_length_digest_and_cancellation_fail_before_publication() {
        for fault in 0..5 {
            let temp = tempfile::tempdir().unwrap();
            let payloads = temp.path().join("payloads");
            fs::create_dir(&payloads).unwrap();
            let bytes = archive(&[("file", b'0', "payload")]);
            let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
            let mut reserved = 0;
            let result = crate::layer_stream::extract(
                bytes.as_slice(),
                crate::layer_stream::Descriptor {
                    blob: if fault == 0 { CONFIG } else { &digest },
                    diff_id: if fault == 1 { CONFIG } else { &digest },
                    media_type: TAR,
                    size: bytes.len() as u64 + if fault == 2 { 1 } else { 0 }
                        - if fault == 3 { 1 } else { 0 },
                    depth: 0,
                    config: CONFIG,
                },
                &payloads,
                &|| {
                    ensure!(fault != 4, "cancelled");
                    Ok(())
                },
                &mut |bytes| {
                    reserved += bytes;
                    Ok(())
                },
            );
            assert!(result.is_err());
            assert!(!temp.path().join("root").exists());
            assert!(reserved <= b"payload".len() as u64);
        }
    }

    #[test]
    fn upload_commit_publishes_same_inode_with_one_charge_and_no_second_hash() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let bytes = b"streamed content";
        let digest = format!("sha256:{}", hex(&Sha256::digest(bytes)));
        let mut upload = store.begin_blob(&digest, bytes.len() as u64).unwrap();
        assert!(upload.append(1, bytes).is_err());
        assert_eq!(upload.append(0, &bytes[..3]).unwrap(), 3);
        assert!(upload.append(0, bytes).is_err());
        upload.append(3, &bytes[3..]).unwrap();
        let inode = upload.file.as_file().metadata().unwrap().ino();
        assert_eq!(store.used_bytes(), bytes.len() as u64);
        let profile = crate::startup_profile::Scope::start(true, "commit".into());
        store.commit_upload(upload, &|| Ok(())).unwrap();
        let report = profile.finish(true).unwrap();
        assert!(
            report
                .rows
                .iter()
                .all(|row| !matches!(row.stage, "sha256_update" | "spool_read" | "blob_write"))
        );
        assert_eq!(
            store.blob(&digest).unwrap().metadata().unwrap().ino(),
            inode
        );
        assert_eq!(store.used_bytes(), bytes.len() as u64);
        assert_eq!(fs::read(store.blob(&digest).unwrap()).unwrap(), bytes);
        let path = store.root.clone();
        drop(store);
        let reopened = Store::open(path).unwrap();
        assert!(reopened.has_blob(&digest, bytes.len() as u64).unwrap());
        assert_eq!(reopened.used_bytes(), bytes.len() as u64);
    }

    #[test]
    fn upload_corruption_truncation_and_cancellation_never_publish() {
        for failure in 0u32..4 {
            let temp = tempfile::tempdir().unwrap();
            let store = Store::open(temp.path().join("store")).unwrap();
            let digest = format!("sha256:{}", hex(&Sha256::digest(b"good")));
            let mut upload = store.begin_blob(&digest, 4).unwrap();
            upload
                .append(
                    0,
                    if failure == 0 {
                        b"bad!"
                    } else if failure == 1 {
                        b"go"
                    } else {
                        b"good"
                    },
                )
                .unwrap();
            let checks = std::cell::Cell::new(0);
            assert!(
                store
                    .commit_upload(upload, &|| {
                        checks.set(checks.get() + 1);
                        ensure!(checks.get() < failure.saturating_sub(1), "cancelled");
                        Ok(())
                    })
                    .is_err()
            );
            assert!(!store.blob(&digest).unwrap().exists());
            assert_eq!(store.used_bytes(), 0);
            assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn partial_write_poison_prevents_replay_and_commit() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let digest = format!("sha256:{}", hex(&Sha256::digest(b"good")));
        let mut upload = store.begin_blob(&digest, 4).unwrap();
        assert!(
            upload
                .append_with(0, b"good", |file, bytes| {
                    file.write_all(&bytes[..1])?;
                    Err(io::Error::other("injected partial write"))
                })
                .is_err()
        );
        assert_eq!(upload.file.as_file().metadata().unwrap().len(), 1);
        assert!(upload.append(0, b"good").is_err());
        assert!(store.commit_upload(upload, &|| Ok(())).is_err());
        assert!(!store.blob(&digest).unwrap().exists());
        assert_eq!(store.used_bytes(), 0);
    }

    #[test]
    fn upload_duplicate_destination_and_wrong_store_preserve_content_and_quota() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let other = Store::open(temp.path().join("other")).unwrap();
        let digest = format!("sha256:{}", hex(&Sha256::digest(b"good")));
        let mut first = store.begin_blob(&digest, 4).unwrap();
        let mut second = store.begin_blob(&digest, 4).unwrap();
        first.append(0, b"good").unwrap();
        second.append(0, b"good").unwrap();
        let gate = std::sync::Barrier::new(2);
        let successes = std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                gate.wait();
                store.commit_upload(first, &|| Ok(())).is_ok()
            });
            let two = scope.spawn(|| {
                gate.wait();
                store.commit_upload(second, &|| Ok(())).is_ok()
            });
            usize::from(one.join().unwrap()) + usize::from(two.join().unwrap())
        });
        assert_eq!(successes, 1);
        assert_eq!(fs::read(store.blob(&digest).unwrap()).unwrap(), b"good");
        assert_eq!(store.used_bytes(), 4);
        let mut foreign = store.begin_blob(&digest, 4).unwrap();
        foreign.append(0, b"good").unwrap();
        assert!(other.commit_upload(foreign, &|| Ok(())).is_err());
        assert_eq!(store.used_bytes(), 4);
        assert_eq!(other.used_bytes(), 0);
        let mut abandoned = store.begin_blob(&digest, 4).unwrap();
        abandoned.append(0, b"go").unwrap();
        drop(abandoned);
        assert_eq!(store.used_bytes(), 4);
        assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
    }

    #[test]
    fn durable_prefixes_preserve_links_and_apply_whiteouts_without_mutating_parents() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let base = put(
            &store,
            &archive(&[
                ("keep", b'0', "original"),
                ("alias", b'1', "keep"),
                ("directory", b'5', ""),
                ("directory/old", b'0', "old"),
                ("removed", b'0', "gone"),
                ("symbol", b'2', "keep"),
            ]),
        );
        let parent = store
            .prepare(None, &base, &base, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let parent_before = store
            .snapshot(&parent)
            .unwrap()
            .join("root/keep")
            .metadata()
            .unwrap();
        let patch = put(
            &store,
            &archive(&[
                (".wh.removed", b'0', ""),
                ("directory/.wh..wh..opq", b'0', ""),
                ("directory/new", b'0', "new"),
                ("symbol", b'0', "replacement"),
            ]),
        );
        let child = store
            .prepare(Some(&parent), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let p = store.snapshot(&parent).unwrap().join("root");
        let c = store.snapshot(&child).unwrap().join("root");
        assert!(p.join("removed").exists());
        assert!(!store.tree(&child, CONFIG).unwrap().contains_key("removed"));
        assert!(p.join("directory/old").exists());
        assert!(
            !store
                .tree(&child, CONFIG)
                .unwrap()
                .contains_key("directory/old")
        );
        assert_eq!(fs::read(c.join("directory/new")).unwrap(), b"new");
        assert_eq!(fs::read_link(p.join("symbol")).unwrap(), Path::new("keep"));
        assert_eq!(fs::read(c.join("symbol")).unwrap(), b"replacement");
        let parent_after = p.join("keep").metadata().unwrap();
        assert_eq!(parent_before.ino(), parent_after.ino());
        assert_eq!(parent_before.nlink(), parent_after.nlink());
        assert_eq!(parent_before.ctime(), parent_after.ctime());
        assert_eq!(parent_before.ctime_nsec(), parent_after.ctime_nsec());
        assert_eq!(logical_file(&store, &child, "keep"), b"original");
        let tree = store.tree(&child, CONFIG).unwrap();
        assert!(Arc::ptr_eq(&tree["keep"], &tree["alias"]));
        if !cfg!(target_os = "linux") {
            // A full checkpoint now copies once, preserving the parent inode.
            assert_ne!(parent_after.ino(), c.join("keep").metadata().unwrap().ino());
            assert_eq!(
                c.join("keep").metadata().unwrap().ino(),
                c.join("alias").metadata().unwrap().ino()
            );
        }
        assert_eq!(
            store
                .prepare(Some(&parent), &patch, &patch, TAR, CONFIG, &|| Ok(()))
                .unwrap(),
            child
        );
        assert_eq!(store.root.join("snapshots").read_dir().unwrap().count(), 2);
        let pending = store.root.join("staging/.tmp-interrupted");
        fs::create_dir(&pending).unwrap();
        fs::write(pending.join("partial"), b"incomplete").unwrap();
        let path = store.root.clone();
        drop(store);
        let store = Store::open(path).unwrap();
        assert!(!pending.exists());
        assert!(store.contains(&child, CONFIG).unwrap());
        assert_eq!(logical_file(&store, &child, "keep"), b"original");
        let tree = store.tree(&child, CONFIG).unwrap();
        assert!(Arc::ptr_eq(&tree["keep"], &tree["alias"]));
    }

    #[test]
    fn identical_layers_on_different_parents_have_distinct_snapshot_histories() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let a = put(&store, &archive(&[("base", b'0', "a")]));
        let b = put(&store, &archive(&[("base", b'0', "b")]));
        let patch = put(&store, &archive(&[("new", b'0', "same")]));
        let pa = store
            .prepare(None, &a, &a, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let pb = store
            .prepare(None, &b, &b, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let ca = store
            .prepare(Some(&pa), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let cb = store
            .prepare(Some(&pb), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        assert_ne!(ca, cb);
        assert_eq!(logical_file(&store, &ca, "base"), b"a");
        assert_eq!(logical_file(&store, &cb, "base"), b"b");
    }

    #[test]
    fn corruption_truncation_and_cancellation_never_publish_partial_content() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let bytes = archive(&[("file", b'0', "payload")]);
        let digest = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        assert!(
            store
                .put_blob(&digest, bytes.len() as u64, &mut &bytes[..32], &|| Ok(()))
                .is_err()
        );
        assert!(!store.blob(&digest).unwrap().exists());
        assert!(
            store
                .put_blob(
                    CONFIG,
                    bytes.len() as u64,
                    &mut bytes.as_slice(),
                    &|| Ok(())
                )
                .is_err()
        );
        assert!(!store.blob(CONFIG).unwrap().exists());
        put(&store, &bytes);
        let calls = std::cell::Cell::new(0);
        assert!(
            store
                .prepare(None, &digest, &digest, TAR, CONFIG, &|| {
                    calls.set(calls.get() + 1);
                    ensure!(calls.get() < 5, "cancelled");
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
        assert!(!store.contains(&digest, CONFIG).unwrap());
        fs::write(store.blob(&digest).unwrap(), b"corrupt").unwrap();
        assert!(
            store
                .prepare(None, &digest, &digest, TAR, CONFIG, &|| Ok(()))
                .is_err()
        );
        assert!(!store.contains(&digest, CONFIG).unwrap());
    }

    #[test]
    fn recovery_keeps_only_the_acknowledged_prefix_until_the_next_sweep() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let old = put(&store, &archive(&[("old", b'0', "old")]));
        let base = put(&store, &archive(&[("base", b'0', "base")]));
        let patch = put(&store, &archive(&[("patch", b'0', "patch")]));
        let idle = store
            .prepare(None, &old, &old, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        store.bind(CONFIG, &old, &idle).unwrap();
        let parent = store
            .prepare(None, &base, &base, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let child = store
            .prepare(Some(&parent), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let before = store.used_bytes();
        assert!(
            store
                .reclaim(Some(CONFIG), Some("../bad"), |_| panic!())
                .is_err()
        );
        assert!(
            store
                .reclaim(Some(CONFIG), Some(&child), |_| anyhow::bail!("pinned"))
                .is_err()
        );
        assert_eq!(store.used_bytes(), before);
        assert!(store.bindings().unwrap().contains_key(CONFIG));
        store
            .reclaim(Some(CONFIG), Some(&child), |_| Ok(()))
            .unwrap();
        assert!(store.bindings().unwrap().is_empty());
        assert!(!store.contains(&idle, CONFIG).unwrap());
        assert!(store.contains(&child, CONFIG).unwrap());
        assert!(store.contains(&parent, CONFIG).unwrap());
        assert!(store.used_bytes() < before);
        assert_eq!(store.used_bytes(), allocated(&store.root).unwrap());
        store.prune().unwrap();
        assert_eq!(store.used_bytes(), 0);
    }

    #[test]
    fn image_removal_retains_shared_prefixes_and_rejects_corrupt_receipts() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let base = put(&store, &archive(&[("base", b'0', "base")]));
        let patch = put(&store, &archive(&[("new", b'0', "new")]));
        let parent = store
            .prepare(None, &base, &base, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let child = store
            .prepare(Some(&parent), &patch, &patch, TAR, CONFIG, &|| Ok(()))
            .unwrap();
        let other = format!("sha256:{}", "b".repeat(64));
        store.bind(CONFIG, &base, &parent).unwrap();
        store.bind(&other, &patch, &child).unwrap();
        store.remove(CONFIG).unwrap();
        assert!(store.contains(&parent, CONFIG).unwrap());
        assert!(store.contains(&child, &other).unwrap());
        assert!(
            store
                .has_blob(&base, store.blob(&base).unwrap().metadata().unwrap().len())
                .unwrap()
        );
        let receipt = store.snapshot(&child).unwrap().join("receipt.json");
        let good = fs::read(&receipt).unwrap();
        fs::write(&receipt, b"{invalid}").unwrap();
        assert!(store.contains(&child, &other).is_err());
        fs::write(&receipt, good).unwrap();
        store.remove(&other).unwrap();
        assert_eq!(store.root.join("snapshots").read_dir().unwrap().count(), 0);
        assert_eq!(store.root.join("blobs").read_dir().unwrap().count(), 0);
    }

    #[test]
    fn pinned_helper_mode_policy_cannot_alias_sanitized_histories() {
        let ordinary = snapshot_chain(None, CONFIG, CONFIG).unwrap();
        let helper = snapshot_chain(None, CONFIG, crate::spec::BUILDKIT_CONFIG).unwrap();
        assert_ne!(ordinary, helper);
        assert_eq!(
            helper,
            snapshot_chain(None, CONFIG, crate::spec::BUILDKIT_DEFAULT_CONFIG).unwrap()
        );
    }

    #[test]
    fn store_quota_scales_with_volume_and_large_reservations_roll_back() {
        const GIB: u64 = 1024 * 1024 * 1024;
        assert_eq!(disk_quota(8 * GIB), 4 * GIB);
        assert_eq!(disk_quota(16 * GIB), 8 * GIB);
        assert_eq!(disk_quota(64 * GIB), 32 * GIB);
        assert_eq!(disk_quota(u64::MAX), 32 * GIB);

        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::open(temp.path().join("store")).unwrap();
        store.quota = disk_quota(64 * GIB);
        let mut charge = store.charge();
        charge.reserve(5 * GIB).unwrap();
        assert!(charge.reserve(27 * GIB + 1).is_err());
        assert_eq!(store.used.load(Ordering::Acquire), 5 * GIB);
        drop(charge);
        assert_eq!(store.used.load(Ordering::Acquire), 0);
    }

    #[test]
    fn quota_exhaustion_releases_transactions_without_publishing() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        store.used.store(store.quota, Ordering::Release);
        let error = store
            .put_blob(CONFIG, 1, &mut b"x".as_slice(), &|| Ok(()))
            .unwrap_err();
        assert!(error.to_string().contains("quota"));
        assert!(!store.blob(CONFIG).unwrap().exists());
        assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
        assert_eq!(store.used.load(Ordering::Acquire), store.quota);
    }

    #[test]
    fn streamed_gzip_trailer_truncation_and_member_semantics() {
        fn gzip(bytes: &[u8]) -> Vec<u8> {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(bytes).unwrap();
            encoder.finish().unwrap()
        }
        // Exercise multiple decoder input-buffer refills with deterministic,
        // poorly compressible data, including concatenated member boundaries.
        let mut seed = 0x1234_5678u32;
        let payload: String = (0..192 * 1024)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                char::from(33 + (seed % 94) as u8)
            })
            .collect();
        let bytes = archive(&[("file", b'0', &payload)]);
        let diff = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        let valid = gzip(&bytes);
        assert!(valid.len() > 64 * 1024);
        let mut members = gzip(&bytes[..512]);
        members.extend(gzip(&bytes[512..]));
        let mut crc = valid.clone();
        let offset = crc.len() - 8;
        crc[offset] ^= 1;
        let mut length = valid.clone();
        let offset = length.len() - 4;
        length[offset] ^= 1;
        let mut trailing = valid.clone();
        trailing.push(1);
        let mut header = valid.clone();
        header[0] ^= 1;
        for (input, accepted) in [
            (valid.clone(), true),
            (members, true),
            (crc, false),
            (length, false),
            (trailing, false),
            (header, false),
            (valid[..valid.len() - 1].to_vec(), false),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let store = Store::open(temp.path().join("store")).unwrap();
            // Match compressed identity to the corrupted bytes: rejection must
            // come from decoder semantics, not the outer OCI digest check.
            let blob = format!("sha256:{}", hex(&Sha256::digest(&input)));
            let result = store.prepare_stream(
                Preparation {
                    parent: None,
                    diff_id: &diff,
                    blob: &blob,
                    media_type: "application/vnd.oci.image.layer.v1.tar+gzip",
                    config: CONFIG,
                },
                &mut input.as_slice(),
                input.len() as u64,
                &|| Ok(()),
            );
            assert_eq!(result.is_ok(), accepted);
            assert_eq!(
                store.root.join("snapshots").read_dir().unwrap().count(),
                usize::from(accepted)
            );
            assert_eq!(store.root.join("staging").read_dir().unwrap().count(), 0);
        }
    }

    #[test]
    fn gzip_diffid_and_rejected_unsafe_history_preserve_atomicity() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path().join("store")).unwrap();
        let bytes = archive(&[("file", b'0', "payload")]);
        let diff = format!("sha256:{}", hex(&Sha256::digest(&bytes)));
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&bytes).unwrap();
        let blob = put(&store, &encoder.finish().unwrap());
        assert!(
            store
                .prepare(
                    None,
                    CONFIG,
                    &blob,
                    "application/vnd.oci.image.layer.v1.tar+gzip",
                    CONFIG,
                    &|| Ok(())
                )
                .is_err()
        );
        assert!(!store.contains(CONFIG, CONFIG).unwrap());
        assert_eq!(
            store
                .prepare(
                    None,
                    &diff,
                    &blob,
                    "application/vnd.oci.image.layer.v1.tar+gzip",
                    CONFIG,
                    &|| Ok(())
                )
                .unwrap(),
            diff
        );
        let unsafe_layer = put(
            &store,
            &archive(&[("link", b'2', "file"), ("link/escape", b'0', "bad")]),
        );
        assert!(
            store
                .prepare(
                    Some(&diff),
                    &unsafe_layer,
                    &unsafe_layer,
                    TAR,
                    CONFIG,
                    &|| Ok(())
                )
                .is_err()
        );
        assert_eq!(store.root.join("snapshots").read_dir().unwrap().count(), 1);
    }
}
