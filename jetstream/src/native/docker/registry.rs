use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use conjet_launch_service::handshake::unhex;
use conjet_launch_service::oci::PackageEncoding;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::public_registry::{DOCKER_LIST, DOCKER_MANIFEST, IMAGE_INDEX, IMAGE_MANIFEST};
use super::LinuxPlatform;
use super::{
    archive, client, image, private_directory, public_registry, registry_auth, request, Rejected,
    STOP,
};
use crate::native::oci_stage::{self, DigestWriter};

const MAX_STORED: u64 = 256 * 1024 * 1024;
pub(super) const MAX_INDEXES: usize = 64;
const MAX_HEADERS: usize = 8192;
const IO_TIMEOUT: Duration = Duration::from_secs(4);
const METADATA: usize = oci_stage::METADATA_LIMIT;
const LAYERS: usize = oci_stage::LAYER_BUDGET;
const AMD64_INDEX_HEADER: &[u8] = b"conjet-native-index-amd64-1\n";
const INDEX_CHAIN_HEADER: &[u8] = b"conjet-native-index-chain-1\n";
const INDEX_PROOF_LIMIT: usize =
    AMD64_INDEX_HEADER.len() + INDEX_CHAIN_HEADER.len() + archive::MAX_INDEX_CHAIN * (4 + METADATA);
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct NotFound(&'static str);

const STORE_VERSION: &[u8] = b"conjet-native-image-store-1\n";

pub(super) struct Store {
    root: PathBuf,
    session_root: PathBuf,
    registry: Option<SocketAddr>,
    owned_registry: Option<SocketAddr>,
    tls: Option<super::registry_tls::Trust>,
    public: public_registry::Pins,
    anonymous: public_registry::metadata::Client,
    resolved_public: BTreeMap<String, String>,
    build_mirror: Option<Arc<super::build_mirror::Cache>>,
    encoding: PackageEncoding,
    pub(super) qemu_x86_64: bool,
    installed: BTreeMap<String, String>,
    _lock: File,
}

pub(super) struct LayerPlan {
    root: PathBuf,
    receipt: Value,
    config: String,
    manifest: String,
    chain: String,
}

#[derive(Debug, thiserror::Error)]
#[error("streamed image preparation")]
struct PreparedPrefix(Option<String>);

impl LayerPlan {
    pub(super) fn install(&self, peer: &mut client::Connection) -> anyhow::Result<()> {
        use conjet_launch_service::handshake::{hex, random};
        ensure!(
            peer.binary_image_upload,
            "layer store requires binary upload"
        );
        let mut blobs = BTreeMap::new();
        for digest in Store::references(&self.receipt)? {
            let path = self.root.join("blobs/sha256").join(suffix(&digest)?);
            let size =
                oci_stage::open_bounded(&self.root, &path, PackageEncoding::DiskV2.byte_limit())?
                    .metadata()?
                    .len();
            blobs.insert(digest, (path, size));
        }
        let query = image::image_request(
            peer,
            json!({"action":"layer_query", "blobs":blobs.iter()
            .map(|(digest, (_, size))| json!({"digest":digest,"size":size})).collect::<Vec<_>>()}),
            1000,
        )?;
        let missing = query["missing"]
            .as_array()
            .context("missing layer query result")?;
        let deadline =
            Instant::now() + Duration::from_millis(conjet_launch_service::wire::IMAGE_BUDGET_MS);
        for digest in missing {
            remaining(deadline)?;
            let digest = digest.as_str().context("invalid missing blob identity")?;
            if peer.streamed_layers && digest != self.manifest && digest != self.config {
                continue;
            }
            let (path, size) = blobs
                .get(digest)
                .context("guest requested unknown content")?;
            let transfer = hex(&random::<16>()?);
            let begin = image::image_request(
                peer,
                json!({"action":"layer_begin", "transfer":transfer,
                "digest":digest, "size":size}),
                30_000,
            )?;
            if begin["offset"].as_u64() == Some(*size) {
                continue;
            }
            ensure!(begin["offset"] == 0, "unexpected layer upload offset");
            let result = (|| -> anyhow::Result<()> {
                let _transfer = super::timing::Span::new(digest, 0, "layer_transfer").bytes(*size);
                let mut file = oci_stage::open_bounded(&self.root, path, *size)?;
                let mut buffer = vec![0; conjet_launch_service::wire::IMAGE_UPLOAD_LIMIT];
                let mut offset = 0;
                while offset < *size {
                    remaining(deadline)?;
                    let length = (*size - offset).min(buffer.len() as u64) as usize;
                    let read = super::timing::Span::new(digest, 0, "layer_source_read")
                        .bytes(length as u64);
                    file.read_exact(&mut buffer[..length]).with_context(||
                        format!("layer source read digest={digest} offset={offset} length={length} total={size}"))?;
                    drop(read);
                    let reply = peer.upload_image_chunk(&transfer, offset, &buffer[..length])?;
                    image::drain_profile(peer, &reply, digest, &json!("layer_upload"))?;
                    offset += length as u64;
                    ensure!(
                        reply["offset"].as_u64() == Some(offset),
                        "invalid layer upload acknowledgement"
                    );
                }
                let reply = image::image_request(
                    peer,
                    json!({"action":"layer_commit","transfer":transfer}),
                    30_000,
                )?;
                ensure!(
                    reply["state"] == "committed" && reply["digest"] == digest,
                    "invalid blob commit acknowledgement"
                );
                Ok(())
            })();
            if result.is_err() {
                let _ = image::image_request(
                    peer,
                    json!({"action":"layer_abort","transfer":transfer}),
                    1000,
                );
            }
            result?;
        }
        let mut parent = None;
        if peer.streamed_layers {
            let layers = self.receipt["layers"]
                .as_array()
                .context("missing receipt layers")?;
            let diffs = self.receipt["diff_ids"]
                .as_array()
                .context("missing receipt DiffIDs")?;
            ensure!(layers.len() == diffs.len(), "receipt layer count differs");
            for (index, (layer, diff)) in layers.iter().zip(diffs).enumerate() {
                remaining(deadline)?;
                let digest = layer.as_str().context("invalid receipt layer")?;
                let chain = conjet_launch_service::layer_store::snapshot_chain(
                    parent.as_deref(),
                    diff.as_str().context("invalid receipt DiffID")?,
                    &self.config,
                )?;
                let (path, size) = blobs.get(digest).context("missing local layer")?;
                let mut file = oci_stage::open_bounded(&self.root, path, *size)?;
                let combined =
                    super::timing::Span::new(&self.manifest, 0, "streamed_transfer_preparation");
                let reply = peer
                    .prepare_layer_stream(&self.manifest, index, &chain, &mut file, *size, deadline)
                    .with_context(|| PreparedPrefix(parent.clone()))?;
                drop(combined.bytes(reply["received_bytes"].as_u64().unwrap_or(0)));
                super::timing::guest(&self.manifest, &reply["timings"]);
                image::drain_profile(peer, &reply, &self.manifest, &json!("layer_stream_prepare"))?;
                parent = Some(chain);
            }
            ensure!(
                parent.as_deref() == Some(self.chain.as_str()),
                "streamed final chain differs"
            );
        }
        let _prepare = super::timing::Span::new(
            &self.manifest,
            0,
            if peer.streamed_layers {
                "guest_layer_finalize"
            } else {
                "guest_layer_preparation"
            },
        );
        let reply = image::image_request(
            peer,
            json!({"action":"layer_install","manifest":self.manifest}),
            30_000,
        )
        .with_context(|| PreparedPrefix(parent))?;
        let chain = self.chain.clone();
        ensure!(
            reply["state"] == "installed"
                && reply["config_digest"] == self.config
                && reply["chain"] == chain,
            "invalid snapshot installation acknowledgement"
        );
        super::timing::guest(&self.manifest, &reply["timings"]);
        Ok(())
    }
}

struct Reference<'a> {
    repository: Cow<'a, str>,
    manifest: &'a str,
    origin: Origin<'a>,
}

#[derive(Clone, Copy)]
enum Origin<'a> {
    Loopback(SocketAddr),
    Tls(&'a str),
    Public,
}

pub(super) struct Tagged<'a> {
    pub(super) name: Cow<'a, str>,
    pub(super) tag: &'a str,
    repository: Cow<'a, str>,
    origin: Origin<'a>,
}

impl Reference<'_> {
    fn canonical(&self, manifest: &str) -> String {
        match self.origin {
            Origin::Public => format!("docker.io/{}@{manifest}", self.repository),
            Origin::Loopback(address) => format!("{address}/{}@{manifest}", self.repository),
            Origin::Tls(authority) => format!("{authority}/{}@{manifest}", self.repository),
        }
    }
}

struct Download<'a> {
    free: u64,
    created: Vec<PathBuf>,
    deadline: Instant,
    token: Option<public_registry::Token>,
    manifest: Option<Vec<u8>>,
    local: Option<LocalAuth<'a>>,
    hub: Option<&'a registry_auth::Credentials>,
}

impl Download<'_> {
    fn public_token(&mut self, repository: &str) -> anyhow::Result<&public_registry::Token> {
        if self.token.is_none() {
            self.token = Some(public_registry::Token::account_token(
                Some(repository),
                self.hub.context("missing Docker Hub account credentials")?,
                self.deadline,
            )?);
        }
        Ok(self.token.as_ref().expect("scoped public token"))
    }
}

// Packaged OCI layers already occupy complete files on the profile volume.
// Clone the open descriptor into private staging on APFS, then verify the
// independent snapshot before publication. Never clone a Docker tar extent.
fn stage_blob(
    parent: &Path,
    blob: &archive::Blob<'_>,
    usage: oci_stage::ImageUse,
    expected: &str,
) -> anyhow::Result<tempfile::NamedTempFile> {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};

    let seed = match (usage, blob) {
        (oci_stage::ImageUse::Native, archive::Blob::Extent { file, bytes })
            if bytes.start == 0 && bytes.end == file.metadata()?.len() =>
        {
            Some(file)
        }
        _ => None,
    };
    if let Some(file) = seed {
        let clone = tempfile::Builder::new().make_in(parent, |path| {
            let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: file and path live through this call. fclonefileat
            // creates an exclusive new destination and never replaces a file.
            if unsafe { libc::fclonefileat(file.as_raw_fd(), libc::AT_FDCWD, path.as_ptr(), 0) }
                == 0
            {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
        match clone {
            Ok(staged) => {
                let path = staged.into_temp_path();
                let mut snapshot = oci_stage::open_bounded(parent, &path, blob.len())?;
                snapshot.set_permissions(fs::Permissions::from_mode(0o600))?;
                ensure!(
                    oci_stage::digest_file(&mut snapshot, blob.len())? == expected,
                    "packaged OCI layer digest differs"
                );
                return Ok(tempfile::NamedTempFile::from_parts(snapshot, path));
            }
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(libc::EXDEV | libc::ENOTSUP | libc::EOPNOTSUPP | libc::ENOSYS)
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut pending = tempfile::NamedTempFile::new_in(parent)?;
    let mut verified = DigestWriter::new(&mut pending);
    blob.copy_to(&mut verified)?;
    ensure!(
        verified.finish() == expected,
        "Docker archive blob changed before publication"
    );
    Ok(pending)
}

fn fetch_blobs(
    jobs: &[(&oci_stage::Descriptor, PathBuf)],
    fetch: impl Fn(&oci_stage::Descriptor, &mut DigestWriter<&mut File>) -> anyhow::Result<u64> + Sync,
) -> anyhow::Result<Vec<tempfile::NamedTempFile>> {
    let mut results = Vec::with_capacity(jobs.len());
    let fetch = &fetch;
    for batch in jobs.chunks(4) {
        std::thread::scope(|scope| -> anyhow::Result<()> {
            let mut workers = Vec::new();
            for (blob, path) in batch {
                workers.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                    let mut pending =
                        tempfile::NamedTempFile::new_in(path.parent().expect("blob parent"))?;
                    let mut verified = DigestWriter::new(pending.as_file_mut());
                    let size = fetch(blob, &mut verified)?;
                    let actual = verified.finish();
                    ensure!(
                        size == blob.size as u64 && pending.as_file().metadata()?.len() == size,
                        "registry blob size mismatch"
                    );
                    ensure!(
                        actual == suffix(&blob.digest)?,
                        "registry blob digest mismatch"
                    );
                    pending.as_file().sync_all()?;
                    Ok::<_, anyhow::Error>(pending)
                })?);
            }
            for worker in workers {
                results.push(
                    worker
                        .join()
                        .map_err(|_| anyhow::anyhow!("registry worker panicked"))??,
                );
            }
            Ok(())
        })?;
    }
    Ok(results)
}

struct LocalAuth<'a> {
    credentials: &'a registry_auth::Credentials,
    authorization: Option<String>,
    identity_token: Option<String>,
}

fn incomplete_entry(name: &str) -> bool {
    name.starts_with(".tmp") || name.starts_with(".deleted-")
}

pub(super) struct Image {
    pub(super) metadata: request::Image,
    receipt: Value,
    pub(super) manifest: String,
    pub(super) source_index: Option<String>,
    fresh_manifest: bool,
    fresh_index: Option<NewIndex>,
}

impl Image {
    pub(super) fn matches(&self, platform: LinuxPlatform) -> bool {
        self.receipt["platform"] == platform.name()
    }

    pub(super) fn target(&self) -> &str {
        self.metadata
            .reference
            .rsplit_once('@')
            .expect("immutable image reference")
            .1
    }
}

struct NewIndex {
    proof: PathBuf,
    downloaded_manifest: Option<String>,
}

fn suffix(digest: &str) -> anyhow::Result<&str> {
    let value = digest
        .strip_prefix("sha256:")
        .context("expected an immutable SHA-256 digest")?;
    unhex::<32>(value)?;
    Ok(value)
}

pub(super) fn index_child(root: &Path, digest: &str) -> anyhow::Result<Option<String>> {
    Ok(read_index_proof(root, digest)?.map(|(manifest, _)| manifest))
}

fn read_index_proof(
    root: &Path,
    digest: &str,
) -> anyhow::Result<Option<(String, Vec<archive::IndexBlob>)>> {
    let proof = root.join("indexes").join(suffix(digest)?);
    if !proof.try_exists()? {
        return Ok(None);
    }
    let bytes = oci_stage::read_bounded(root, &proof, INDEX_PROOF_LIMIT)?;
    // A pre-emulation proof always selected ARM64. Keep that binding
    // immutable for existing tags, digest records and saved containers.
    let (platform, bytes) = match bytes.strip_prefix(AMD64_INDEX_HEADER) {
        Some(raw) => (LinuxPlatform::Amd64, raw),
        None => (LinuxPlatform::Arm64, bytes.as_slice()),
    };
    let mut children = BTreeMap::new();
    let root = if let Some(mut chain) = bytes.strip_prefix(INDEX_CHAIN_HEADER) {
        let root = read_proof_member(&mut chain)?.to_vec();
        while !chain.is_empty() {
            let blob = read_proof_member(&mut chain)?;
            ensure!(
                children.len() < archive::MAX_INDEX_CHAIN - 1
                    && children
                        .insert(archive::digest(blob), blob.to_vec())
                        .is_none(),
                "invalid nested OCI index proof chain"
            );
        }
        root
    } else {
        bytes.to_vec()
    };
    let (manifest, chain) = archive::resolve_index(
        archive::IndexBlob {
            digest: digest.to_owned(),
            bytes: root,
        },
        &[platform],
        |digest| Ok(children.remove(digest)),
        |_| Ok(true),
    )?;
    ensure!(
        children.is_empty(),
        "OCI index proof has unrelated nested indexes"
    );
    Ok(Some((manifest.digest, chain)))
}

fn read_proof_member<'a>(chain: &mut &'a [u8]) -> anyhow::Result<&'a [u8]> {
    let (length, rest) = chain
        .split_at_checked(4)
        .context("missing OCI index proof length")?;
    let length = u32::from_be_bytes(length.try_into()?) as usize;
    ensure!(
        (1..=METADATA).contains(&length),
        "invalid OCI index proof length"
    );
    let (blob, next) = rest
        .split_at_checked(length)
        .context("truncated OCI index proof")?;
    *chain = next;
    Ok(blob)
}

fn package_encoding(receipt: &Value) -> anyhow::Result<PackageEncoding> {
    match receipt.get("package_encoding") {
        None => Ok(PackageEncoding::Json),
        Some(value) => Ok(serde_json::from_value(value.clone())?),
    }
}

fn package_name(encoding: PackageEncoding) -> &'static str {
    match encoding {
        PackageEncoding::Json => "package.json",
        PackageEncoding::DiskV2 => "package.cjoci",
    }
}

impl Store {
    pub(super) fn open(
        root: PathBuf,
        session_root: &Path,
        registry: Option<SocketAddr>,
        allow_public: bool,
        status: &Value,
    ) -> anyhow::Result<Self> {
        private_directory(&root, session_root)?;
        ensure!(
            registry.is_none_or(|address| address.ip().is_loopback() && address.port() > 0),
            "registry must be an explicit loopback socket"
        );
        let marker = root.join(".conjet-native-store");
        let initialise = !marker.exists();
        if initialise {
            ensure!(
                root.read_dir()?.next().is_none(),
                "image store must begin in a dedicated empty directory"
            );
        }
        let mut lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(initialise)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(marker)?;
        let meta = lock.metadata()?;
        ensure!(
            meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
            "invalid image store ownership"
        );
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error()).context("image store is already owned");
        }
        if initialise {
            fs::create_dir(root.join("images"))?;
            fs::create_dir_all(root.join("blobs/sha256"))?;
            lock.write_all(STORE_VERSION)?;
            lock.sync_all()?;
        } else {
            let mut version = Vec::new();
            (&lock).take(128).read_to_end(&mut version)?;
            ensure!(version == STORE_VERSION, "unrecognised image store version");
        }
        let indexes = root.join("indexes");
        match fs::create_dir(&indexes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        for directory in ["images", "blobs", "blobs/sha256", "indexes"] {
            let path = root.join(directory);
            ensure!(
                path.canonicalize()? == path && path.is_dir(),
                "invalid image store directory"
            );
        }
        let installed = status["installed_images"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|image| {
                Some((image["config_digest"].as_str()?.to_owned(), {
                    let stored = image["package_digest"].as_str()?;
                    if let Some(chain) = stored.strip_prefix("layer:") {
                        suffix(chain).ok()?;
                        stored.to_owned()
                    } else {
                        stored.strip_prefix("sha256:")?.to_owned()
                    }
                }))
            })
            .collect();
        let store = Self {
            root,
            session_root: session_root.to_owned(),
            registry,
            owned_registry: None,
            tls: None,
            public: if allow_public {
                public_registry::Pins::frozen()?
            } else {
                public_registry::Pins::default()
            },
            qemu_x86_64: status["disk_image_store"] == true && status["qemu_x86_64"] == true,
            encoding: if status["disk_image_store"] == true {
                PackageEncoding::DiskV2
            } else {
                PackageEncoding::Json
            },
            installed,
            anonymous: Default::default(),
            resolved_public: BTreeMap::new(),
            build_mirror: None,
            _lock: lock,
        };
        store.recover()?;
        Ok(store)
    }

    fn reference<'s>(&self, reference: &'s str) -> anyhow::Result<Reference<'s>> {
        let (name, manifest) = reference
            .rsplit_once('@')
            .context("native pull requires a pinned registry digest")?;
        suffix(manifest)?;
        let hub = public_registry::hub_repository(name);
        if let Some(repository) = self.public.repository(name, manifest).or_else(|| {
            self.resolved_public
                .get(manifest)
                .filter(|repo| repo.as_str() == hub)
                .map(String::as_str)
        }) {
            return Ok(Reference {
                repository: Cow::Owned(repository.to_owned()),
                manifest,
                origin: Origin::Public,
            });
        }
        if self.public.enabled() {
            if let Ok((repository, manifest)) = public_registry::pinned(reference) {
                return Ok(Reference {
                    repository,
                    manifest,
                    origin: Origin::Public,
                });
            }
        }
        let (origin, repository) = self.scoped(name)?;
        Ok(Reference {
            repository: repository.into(),
            manifest,
            origin,
        })
    }

    fn scoped<'a>(&self, name: &'a str) -> anyhow::Result<(Origin<'a>, &'a str)> {
        let (authority, repository) = name
            .split_once('/')
            .context("native pull requires the allowlisted registry")?;
        let origin = self.scoped_origin(authority)?;
        ensure!(
            repository.len() <= 200
                && repository.split('/').all(|part| {
                    !part.is_empty()
                        && part.as_bytes()[0].is_ascii_alphanumeric()
                        && part.bytes().all(|byte| {
                            byte.is_ascii_lowercase()
                                || byte.is_ascii_digit()
                                || b"._-".contains(&byte)
                        })
                }),
            "native pull requires a valid repository at the allowlisted registry"
        );
        Ok((origin, repository))
    }

    fn scoped_origin<'a>(&self, authority: &'a str) -> anyhow::Result<Origin<'a>> {
        if self
            .tls
            .as_ref()
            .is_some_and(|trust| trust.allows(authority))
        {
            Ok(Origin::Tls(authority))
        } else {
            Ok(Origin::Loopback(
                [self.registry, self.owned_registry]
                    .into_iter()
                    .flatten()
                    .find(|address| authority == address.to_string())
                    .context("image is outside the frozen public pins and allowlisted registry")?,
            ))
        }
    }

    pub(super) fn tagged<'a>(&self, reference: &'a str) -> anyhow::Result<Tagged<'a>> {
        let component = reference.rsplit('/').next().context("missing repository")?;
        let (name, tag) = if component.contains(':') {
            reference.rsplit_once(':').expect("tag in final component")
        } else {
            (reference, "latest")
        };
        ensure!(public_registry::valid_tag(tag), "invalid registry tag");
        if let Ok((origin, repository)) = self.scoped(name) {
            return Ok(Tagged {
                name: name.into(),
                tag,
                repository: repository.into(),
                origin,
            });
        }
        ensure!(
            self.public.enabled(),
            "public registry tag pulls are disabled"
        );
        let repository = public_registry::named(name)?;
        Ok(Tagged {
            name: format!("docker.io/{repository}").into(),
            tag,
            repository,
            origin: Origin::Public,
        })
    }

    pub(super) fn use_owned_registry(&mut self, address: Option<SocketAddr>) {
        self.owned_registry = address;
    }

    pub(super) fn use_trusted_tls(&mut self, trust: super::registry_tls::Trust) {
        self.tls = Some(trust);
    }

    fn path(&self, manifest: &str) -> anyhow::Result<PathBuf> {
        Ok(self.root.join("images").join(suffix(manifest)?))
    }

    fn receipt(&self, manifest: &str) -> anyhow::Result<Value> {
        let bytes = oci_stage::read_bounded(
            &self.root,
            &self.path(manifest)?.join("receipt.json"),
            METADATA,
        )?;
        let receipt: Value = serde_json::from_slice(&bytes)?;
        ensure!(
            receipt["manifest_digest"] == manifest,
            "cached OCI receipt identity differs"
        );
        Ok(receipt)
    }

    fn publish_image(
        &self,
        manifest: &str,
        output: &Path,
        usage: oci_stage::ImageUse,
    ) -> anyhow::Result<()> {
        if self.encoding == PackageEncoding::DiskV2 {
            oci_stage::publish_layer_receipt(&self.root, manifest, usage, output)
        } else {
            oci_stage::publish_with_encoding(&self.root, manifest, output, self.encoding)
                .map(|_| ())
        }
    }

    // Existing whole-image stores stay readable. Layer receipts acquire a
    // separate immutable fallback only when an older protocol needs it.
    fn package_receipt(
        &self,
        manifest: &str,
        receipt: &Value,
    ) -> anyhow::Result<Option<(PathBuf, Value)>> {
        let mut path = self.path(manifest)?;
        if let Some(version) = receipt.get("layer_store_version") {
            ensure!(version == 1, "unsupported host layer store version");
            path = path.join("fallback");
            if !path.try_exists()? {
                return Ok(None);
            }
            let bytes = oci_stage::read_bounded(&self.root, &path.join("receipt.json"), METADATA)?;
            let fallback: Value = serde_json::from_slice(&bytes)?;
            ensure!(
                fallback["manifest_digest"] == manifest
                    && fallback["config_digest"] == receipt["config_digest"],
                "fallback package identity differs"
            );
            return Ok(Some((path, fallback)));
        }
        Ok(Some((path, receipt.clone())))
    }

    fn ensure_package(&self, image: &Image) -> anyhow::Result<(PathBuf, Value)> {
        if let Some(package) = self.package_receipt(&image.manifest, &image.receipt)? {
            return Ok(package);
        }
        ensure!(
            self.free_bytes()? >= PackageEncoding::DiskV2.byte_limit(),
            "OCI backing filesystem has insufficient available bytes for fallback preparation"
        );
        oci_stage::publish_with_encoding(
            &self.root,
            &image.manifest,
            &self.path(&image.manifest)?.join("fallback"),
            PackageEncoding::DiskV2,
        )?;
        self.package_receipt(&image.manifest, &image.receipt)?
            .context("published fallback receipt is missing")
    }

    fn references(receipt: &Value) -> anyhow::Result<BTreeSet<String>> {
        let layers = receipt["layers"]
            .as_array()
            .context("missing layer identities")?;
        let mut referenced = BTreeSet::new();
        for field in layers
            .iter()
            .chain([&receipt["manifest_digest"], &receipt["config_digest"]])
        {
            let id = field.as_str().context("invalid cached OCI descriptor")?;
            suffix(id)?;
            referenced.insert(id.to_owned());
        }
        Ok(referenced)
    }

    fn inventory(&self) -> anyhow::Result<BTreeSet<String>> {
        let mut referenced = BTreeSet::new();
        for item in self.root.join("images").read_dir()? {
            let item = item?;
            let name = item.file_name();
            let name = name.to_str().context("invalid image directory name")?;
            if incomplete_entry(name) && item.file_type()?.is_dir() {
                // Internal tempfile output left by an interrupted publisher.
                continue;
            }
            ensure!(
                item.file_type()?.is_dir(),
                "unexpected image directory type"
            );
            let manifest = format!("sha256:{name}");
            referenced.extend(Self::references(&self.receipt(&manifest)?)?);
        }
        Ok(referenced)
    }

    fn recover(&self) -> anyhow::Result<()> {
        let tags = super::image::Tags::load(&self.root)?;
        for entry in self.root.join("indexes").read_dir()? {
            let entry = entry?;
            ensure!(entry.file_type()?.is_file(), "invalid index proof type");
            let name = entry.file_name();
            let name = name.to_str().context("invalid index proof name")?;
            if name.starts_with(".tmp") {
                fs::remove_file(entry.path())?;
                continue;
            }
            let digest = format!("sha256:{name}");
            suffix(&digest)?;
            let child =
                index_child(&self.root, &digest)?.context("missing recovered index proof")?;
            if !self.path(&child)?.try_exists()? && tags.removed_platform(&child).is_none() {
                fs::remove_file(entry.path())?;
            }
        }
        let refs = self.inventory()?;
        for item in self.root.join("images").read_dir()? {
            let item = item?;
            if item.file_type()?.is_dir() && incomplete_entry(&item.file_name().to_string_lossy()) {
                fs::remove_dir_all(item.path())?;
            } else if item.file_type()?.is_dir() {
                // A legacy fallback is staged inside its immutable image directory.
                // Remove only unpublished tempfile directories after interrupted preparation.
                for pending in item.path().read_dir()? {
                    let pending = pending?;
                    if pending.file_type()?.is_dir()
                        && pending.file_name().to_string_lossy().starts_with(".tmp")
                    {
                        fs::remove_dir_all(pending.path())?;
                    }
                }
            }
        }
        for item in self.root.join("blobs/sha256").read_dir()? {
            let item = item?;
            ensure!(item.file_type()?.is_file(), "unexpected blob backing type");
            let name = item.file_name();
            let name = name.to_str().context("invalid blob name")?;
            if !name.starts_with(".tmp") {
                let digest = format!("sha256:{name}");
                suffix(&digest)?;
                if refs.contains(&digest) {
                    continue;
                }
            }
            fs::remove_file(item.path())?;
        }
        Ok(())
    }

    fn stored_bytes(&self) -> anyhow::Result<u64> {
        let mut bytes = 0u64;
        for entry in self.root.join("indexes").read_dir()? {
            let metadata = entry?.metadata()?;
            ensure!(
                metadata.is_file() && metadata.len() <= INDEX_PROOF_LIMIT as u64,
                "invalid index proof cache entry"
            );
            bytes = bytes.saturating_add(metadata.len());
        }
        for item in self.root.join("blobs/sha256").read_dir()? {
            bytes = bytes.saturating_add(item?.metadata()?.len());
        }
        for item in self.root.join("images").read_dir()? {
            let item = item?;
            let name = item.file_name();
            let digest = format!(
                "sha256:{}",
                name.to_str().context("invalid image directory name")?
            );
            if let Some((path, receipt)) = self.package_receipt(&digest, &self.receipt(&digest)?)? {
                let encoding = package_encoding(&receipt)?;
                let package = oci_stage::open_bounded(
                    &self.root,
                    &path.join(package_name(encoding)),
                    encoding.byte_limit(),
                )?;
                bytes = bytes.saturating_add(package.metadata()?.len());
            }
        }
        Ok(bytes)
    }

    fn free_bytes(&self) -> anyhow::Result<u64> {
        // The image store lives on the host filesystem, independently of the
        // guest volume disk. Do not cap a persistent store by image count or
        // an unrelated fixed 16 GiB total. f_bavail respects host reservations.
        let mut raw = std::mem::MaybeUninit::<libc::statfs>::uninit();
        if unsafe { libc::fstatfs(self._lock.as_raw_fd(), raw.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error()).context("read OCI backing filesystem capacity");
        }
        let raw = unsafe { raw.assume_init() };
        let available = raw.f_bavail.saturating_mul(u64::from(raw.f_bsize));
        Ok(match self.encoding {
            PackageEncoding::Json => available.min(MAX_STORED.saturating_sub(self.stored_bytes()?)),
            PackageEncoding::DiskV2 => available,
        })
    }

    pub(super) fn get(&self, reference: &str) -> anyhow::Result<Option<Image>> {
        if let Some(manifest) = reference
            .strip_prefix(archive::LOCAL)
            .and_then(|reference| reference.strip_prefix('@'))
        {
            let selected = self.resolve_manifest(manifest)?;
            return self.get_manifest(reference, &selected);
        }
        let name = self.reference(reference)?;
        let manifest = self.resolve_manifest(name.manifest)?;
        if manifest.as_ref() != name.manifest {
            let mut image = self.get_manifest(&name.canonical(&manifest), &manifest)?;
            if let Some(image) = &mut image {
                image.metadata.reference = name.canonical(name.manifest);
            }
            return Ok(image);
        }
        self.get_manifest(reference, name.manifest)
    }

    /// Select another materialized child only through the same verified
    /// registry index. Never substitute an unrelated local image by name.
    pub(super) fn platform_child(
        &self,
        image: &Image,
        source_index: Option<&str>,
        platform: LinuxPlatform,
    ) -> anyhow::Result<Option<String>> {
        let target = source_index.unwrap_or_else(|| image.target());
        if target == image.manifest {
            return Ok(None);
        }
        let Some((primary, indexes)) = read_index_proof(&self.root, target)? else {
            return Ok(None);
        };
        let root = &indexes[0];
        if primary != image.manifest {
            // Do not trust a pointer in tags.json to establish membership.
            let current = if image.matches(LinuxPlatform::Arm64) {
                LinuxPlatform::Arm64
            } else {
                LinuxPlatform::Amd64
            };
            let leaf = public_registry::verified_manifest(&root.bytes, target, current)?;
            ensure!(
                leaf.digest == image.manifest,
                "tag is outside its OCI index"
            );
        }
        let Some(child) = root.descriptors()?.1.into_iter().find(|entry| {
            platform.matches(&entry["platform"])
                && matches!(
                    entry["mediaType"].as_str(),
                    Some(IMAGE_MANIFEST | DOCKER_MANIFEST)
                )
        }) else {
            return Ok(None);
        };
        let digest = child["digest"]
            .as_str()
            .context("missing platform digest")?;
        if !self.path(digest)?.try_exists()? {
            return Ok(None);
        }
        let bytes = oci_stage::blob(&self.root, digest, METADATA)?;
        ensure!(
            child["size"].as_u64() == Some(bytes.len() as u64),
            "platform child size differs"
        );
        let (repository, _) = image
            .metadata
            .reference
            .rsplit_once('@')
            .context("invalid image name")?;
        let selected = if digest == primary { target } else { digest };
        Ok(Some(format!("{repository}@{selected}")))
    }

    fn resolve_manifest<'a>(&self, digest: &'a str) -> anyhow::Result<Cow<'a, str>> {
        Ok(index_child(&self.root, digest)?.map_or(Cow::Borrowed(digest), Cow::Owned))
    }

    pub(super) fn uses_manifest(&self, reference: &str, manifest: &str) -> anyhow::Result<bool> {
        Ok(self.manifest_for_reference(reference)? == manifest)
    }

    pub(super) fn manifest_for_reference<'a>(
        &self,
        reference: &'a str,
    ) -> anyhow::Result<Cow<'a, str>> {
        let (_, digest) = reference
            .rsplit_once('@')
            .context("missing referenced manifest")?;
        self.resolve_manifest(digest)
    }

    pub(super) fn get_manifest(
        &self,
        reference: &str,
        manifest: &str,
    ) -> anyhow::Result<Option<Image>> {
        let path = self.path(manifest)?;
        if !path.try_exists()? {
            return Ok(None);
        }
        let receipt = self.receipt(manifest)?;
        let (repository, target) = reference
            .rsplit_once('@')
            .context("image reference must be pinned")?;
        let mut metadata = if target == manifest {
            request::Image::new(reference.to_owned(), &receipt)?
        } else {
            ensure!(
                self.resolve_manifest(target)? == manifest,
                "image index differs from staged manifest"
            );
            request::Image::new(format!("{repository}@{manifest}"), &receipt)?
        };
        if target != manifest {
            metadata.reference = reference.to_owned();
        }
        Ok(Some(Image {
            metadata,
            receipt,
            manifest: manifest.to_owned(),
            source_index: None,
            fresh_manifest: false,
            fresh_index: None,
        }))
    }

    pub(super) fn verified_indexes(
        &self,
        target: &str,
        manifest: &str,
    ) -> anyhow::Result<Vec<archive::IndexBlob>> {
        let (selected, indexes) =
            read_index_proof(&self.root, target)?.context("missing OCI index proof")?;
        ensure!(
            selected == manifest,
            "image index proof differs from staged manifest"
        );
        Ok(indexes)
    }

    pub(super) fn index_descriptors(
        &self,
        target: &str,
        manifest: &str,
    ) -> anyhow::Result<(Value, Vec<Value>)> {
        let indexes = self.verified_indexes(target, manifest)?;
        let root = &indexes[0];
        let (media, mut pending) = root.descriptors()?;
        let descriptor = json!({"mediaType":media, "digest":target, "size":root.bytes.len()});
        let mut nested: BTreeMap<_, _> = indexes[1..]
            .iter()
            .map(|blob| (blob.digest.as_str(), blob))
            .collect();
        let mut manifests = Vec::new();
        pending.reverse();
        while let Some(child) = pending.pop() {
            match child["mediaType"].as_str() {
                Some(IMAGE_MANIFEST | DOCKER_MANIFEST) => {
                    ensure!(
                        child["digest"].as_str().is_some_and(request::digest)
                            && child["size"].as_u64().is_some_and(|size| size > 0),
                        "invalid manifest descriptor in image index"
                    );
                    manifests.push(child);
                }
                Some(IMAGE_INDEX | DOCKER_LIST) => {
                    if let Some(blob) = child["digest"].as_str().and_then(|id| nested.remove(id)) {
                        pending.extend(blob.descriptors()?.1.into_iter().rev());
                    }
                }
                _ => {}
            }
        }
        Ok((descriptor, manifests))
    }

    pub(super) fn list(
        &self,
        registry_images: &BTreeMap<String, String>,
    ) -> anyhow::Result<Vec<Image>> {
        let mut images = Vec::new();
        for entry in self.root.join("images").read_dir()? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().context("invalid OCI store entry")?;
            if incomplete_entry(name) {
                continue;
            }
            let manifest = format!("sha256:{name}");
            suffix(&manifest)?;
            let reference = registry_images
                .keys()
                .find(|reference| {
                    reference
                        .rsplit_once('@')
                        .is_some_and(|(_, digest)| digest == manifest)
                })
                .cloned()
                .or_else(|| self.public.reference_for(&manifest))
                .or_else(|| {
                    self.resolved_public
                        .get(&manifest)
                        .map(|repo| format!("docker.io/{repo}@{manifest}"))
                })
                .unwrap_or_else(|| format!("{}@{manifest}", archive::LOCAL));
            let receipt = self.receipt(&manifest)?;
            images.push(Image {
                metadata: request::Image::new(reference, &receipt)?,
                receipt,
                manifest,
                source_index: None,
                fresh_manifest: false,
                fresh_index: None,
            });
        }
        Ok(images)
    }

    pub(super) fn add_image_metadata(
        &self,
        image: &Image,
        info: &mut Value,
        mut content_sizes: Option<&mut BTreeMap<String, u64>>,
    ) -> anyhow::Result<()> {
        let bytes = oci_stage::blob(&self.root, &image.manifest, METADATA)?;
        let manifest: Value = serde_json::from_slice(&bytes)?;
        let config = self.image_config(image)?;
        if let Some(created) = config.get("created").filter(|created| created.is_string()) {
            info["Created"] = created.clone();
        }
        if let Some(labels) = config["config"]
            .get("Labels")
            .filter(|labels| labels.is_object())
        {
            info["Config"]["Labels"] = labels.clone();
        }
        let mut content = 0;
        for digest in Self::references(&image.receipt)? {
            let path = self.root.join("blobs/sha256").join(suffix(&digest)?);
            let size =
                oci_stage::open_bounded(&self.root, &path, PackageEncoding::DiskV2.byte_limit())?
                    .metadata()?
                    .len();
            content += size;
            if let Some(sizes) = content_sizes.as_deref_mut() {
                sizes.insert(digest, size);
            }
        }
        let unpacked =
            if let Some((path, receipt)) = self.package_receipt(&image.manifest, &image.receipt)? {
                let encoding = package_encoding(&receipt)?;
                oci_stage::open_bounded(
                    &self.root,
                    &path.join(package_name(encoding)),
                    encoding.byte_limit(),
                )?
                .metadata()?
                .len()
            } else {
                image.receipt["rootfs_bytes"]
                    .as_u64()
                    .context("missing verified rootfs size")?
            };
        // Multiple index targets share the same rootfs even before a fallback
        // package is materialized. Account for it under the leaf manifest.
        if let Some(sizes) = content_sizes {
            sizes.insert(format!("package:{}", image.manifest), unpacked);
        }
        let total = content + unpacked;
        info["Architecture"] = config["architecture"].clone();
        let platform = json!({"os":"linux","architecture":config["architecture"]});
        info["Size"] = Value::from(total);
        info["Manifests"] = serde_json::json!([{
            "ID":image.manifest, "Available":true, "Kind":"image",
            "Descriptor":{"mediaType":manifest["mediaType"],"digest":image.manifest,"size":bytes.len(),"platform":platform},
            "Size":{"Content":content,"Total":total},
            "ImageData":{"Platform":platform,"Size":{"Unpacked":unpacked}}
        }]);
        Ok(())
    }

    pub(super) fn image_config(&self, image: &Image) -> anyhow::Result<Value> {
        let bytes = oci_stage::blob(&self.root, &image.metadata.config_digest, METADATA)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub(super) fn image_record_time(
        &self,
        image: &Image,
    ) -> anyhow::Result<archive::ImageTimestamp> {
        let receipt = self.path(&image.manifest)?.join("receipt.json");
        let file = oci_stage::open_bounded(&self.root, &receipt, METADATA as u64)?;
        Ok(super::image_time::from_system_time(
            file.metadata()?.modified()?,
        ))
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn build_mirror(&mut self) -> anyhow::Result<Arc<super::build_mirror::Cache>> {
        ensure!(self.public.enabled(), "public build mirror is disabled");
        if let Some(cache) = &self.build_mirror {
            return Ok(cache.clone());
        }
        let cache = Arc::new(super::build_mirror::Cache::new(
            self.root.join("build-mirror"),
        )?);
        self.build_mirror = Some(cache.clone());
        Ok(cache)
    }

    pub(super) fn archive_layer_limit(&self) -> u64 {
        match self.encoding {
            PackageEncoding::Json => LAYERS as u64,
            PackageEncoding::DiskV2 => archive::LIMIT as u64,
        }
    }

    pub(super) fn import(&self, images: Vec<archive::Import<'_>>) -> anyhow::Result<Vec<String>> {
        let mut manifests = Vec::new();
        let mut created = Vec::new();
        let result = (|| {
            for image in images {
                if let Some(blobs) =
                    self.publish_blobs(&image.manifest, image.blobs, oci_stage::ImageUse::Archive)?
                {
                    created.extend(blobs);
                    manifests.push(image.manifest.clone());
                }
                if !image.indexes.is_empty() {
                    if let Some(proof) =
                        self.publish_archive_index(&image.manifest, &image.indexes)?
                    {
                        created.push(proof);
                        File::open(self.root.join("indexes"))?.sync_all()?;
                    }
                }
            }
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = result {
            for manifest in &manifests {
                fs::remove_dir_all(self.path(manifest)?)
                    .context("cannot roll back a Docker archive image")?;
            }
            for path in created {
                fs::remove_file(path).context("cannot roll back a Docker archive blob or index")?;
            }
            return Err(error);
        }
        Ok(manifests)
    }

    fn publish_archive_index(
        &self,
        manifest: &str,
        chain: &[archive::IndexBlob],
    ) -> anyhow::Result<Option<PathBuf>> {
        let indexes = self.root.join("indexes");
        let root = &chain[0];
        let target = &root.digest;
        let proof = indexes.join(suffix(target)?);
        if proof.try_exists()? {
            self.verified_indexes(target, manifest)?;
            return Ok(None);
        }
        // Flat proofs retain their raw format. Publish the whole nested chain
        // atomically so recovery never observes a partially written path.
        let bytes = if chain.len() == 1 {
            Cow::Borrowed(root.bytes.as_slice())
        } else {
            let mut bytes = INDEX_CHAIN_HEADER.to_vec();
            for blob in chain {
                bytes.extend_from_slice(&(blob.bytes.len() as u32).to_be_bytes());
                bytes.extend_from_slice(&blob.bytes);
            }
            Cow::Owned(bytes)
        };
        let header = if self.receipt(manifest)?["platform"] == LinuxPlatform::Amd64.name() {
            AMD64_INDEX_HEADER
        } else {
            &[]
        };
        ensure!(
            bytes.len() + header.len() <= INDEX_PROOF_LIMIT
                && indexes.read_dir()?.count() < MAX_INDEXES
                && self.free_bytes()? >= (bytes.len() + header.len()) as u64,
            "native archive index cache capacity exceeded"
        );
        let mut pending = tempfile::NamedTempFile::new_in(indexes)?;
        pending.write_all(header)?;
        pending.write_all(&bytes)?;
        pending.as_file().sync_all()?;
        pending.persist_noclobber(&proof)?;
        Ok(Some(proof))
    }

    pub(super) fn remove_index(&self, target: &str) -> anyhow::Result<()> {
        let name = suffix(target)?;
        let directory = self.root.join("indexes");
        let proof = directory.join(name);
        fs::remove_file(&proof).context("cannot remove image index proof")?;
        File::open(directory)?.sync_all()?;

        let blob = self.root.join("blobs/sha256").join(name);
        if blob.try_exists()? && !self.inventory()?.contains(target) {
            fs::remove_file(&blob).context("cannot remove cached image index")?;
            File::open(blob.parent().expect("OCI blob directory"))?.sync_all()?;
        }
        Ok(())
    }

    pub(super) fn seed_layout(
        &self,
        layout: &Path,
        reference: &str,
        config: &str,
    ) -> anyhow::Result<()> {
        private_directory(layout, &self.session_root)?;
        let (_, manifest) = reference
            .rsplit_once('@')
            .context("missing boot manifest digest")?;
        let image = oci_stage::read_manifest(layout, manifest)?;
        ensure!(
            image.config.digest == config,
            "boot OCI layout has a different config identity"
        );
        let mut blobs = BTreeMap::from([
            (
                manifest.to_owned(),
                archive::Blob::Inline(oci_stage::blob(layout, manifest, METADATA)?),
            ),
            (
                config.to_owned(),
                archive::Blob::Inline(oci_stage::blob(layout, config, METADATA)?),
            ),
        ]);
        let mut budget = match self.encoding {
            PackageEncoding::Json => LAYERS as u64,
            PackageEncoding::DiskV2 => oci_stage::DISK_COMPRESSED_BUDGET,
        };
        let mut layers = Vec::with_capacity(image.layers.len());
        for layer in image.layers {
            let size = layer.size as u64;
            budget = budget
                .checked_sub(size)
                .context("boot layout exceeds OCI layer budget")?;
            let path = layout.join("blobs/sha256").join(suffix(&layer.digest)?);
            let file = oci_stage::open_bounded(layout, &path, size)?;
            ensure!(
                file.metadata()?.len() == size,
                "boot layout layer size differs"
            );
            layers.push((layer.digest, file, size));
        }
        for (digest, file, size) in &layers {
            blobs.insert(
                digest.clone(),
                archive::Blob::Extent {
                    file,
                    bytes: 0..*size,
                },
            );
        }
        self.publish_blobs(manifest, blobs, oci_stage::ImageUse::Native)
            .map(|_| ())
    }

    pub(super) fn seed_frozen_layout(&self, layout: &Path) -> anyhow::Result<()> {
        private_directory(layout, &self.session_root)?;
        let index: Value = serde_json::from_slice(&oci_stage::read_bounded(
            layout,
            &layout.join("index.json"),
            METADATA,
        )?)?;
        let Some([manifest]) = index["manifests"].as_array().map(Vec::as_slice) else {
            anyhow::bail!("offline source must contain exactly one frozen manifest");
        };
        let digest = manifest["digest"]
            .as_str()
            .context("missing offline manifest digest")?;
        suffix(digest)?;
        let matrix: Value = serde_json::from_str(public_registry::FIXTURES)?;
        let frozen = matrix["images"]
            .as_object()
            .context("missing frozen image inventory")?;
        let (reference, config) = frozen
            .values()
            .find_map(|image| {
                let reference = image["ref"].as_str()?;
                let (_, pinned) = reference.rsplit_once('@')?;
                (pinned == digest).then_some((reference, image["config_digest"].as_str()))
            })
            .context("offline OCI layout is not a frozen image")?;
        let manifest = oci_stage::read_manifest(layout, digest)?;
        self.seed_layout(layout, reference, config.unwrap_or(&manifest.config.digest))
    }

    fn publish_blobs(
        &self,
        manifest: &str,
        blobs: BTreeMap<String, archive::Blob<'_>>,
        usage: oci_stage::ImageUse,
    ) -> anyhow::Result<Option<Vec<PathBuf>>> {
        let target = self.path(manifest)?;
        if target.try_exists()? {
            self.receipt(manifest)?;
            return Ok(None);
        }
        let mut free = self.free_bytes()?;
        let mut created = Vec::new();
        let result = (|| {
            for (digest, blob) in blobs {
                let expected = suffix(&digest)?;
                let path = self.root.join("blobs/sha256").join(expected);
                if path.try_exists()? {
                    let mut file = oci_stage::open_bounded(&self.root, &path, blob.len())?;
                    ensure!(
                        oci_stage::digest_file(&mut file, blob.len())? == expected,
                        "cached Docker archive blob digest differs"
                    );
                    let _reuse =
                        super::timing::Span::new(&digest, 0, "blob_reused").bytes(blob.len());
                    continue;
                }
                let _unique = super::timing::Span::new(&digest, 0, "blob_unique").bytes(blob.len());
                free = free.checked_sub(blob.len()).with_context(|| {
                    format!(
                        "OCI backing filesystem has insufficient available bytes: need {}, remaining {free}",
                        blob.len()
                    )
                })?;
                let pending =
                    stage_blob(path.parent().expect("blob parent"), &blob, usage, expected)?;
                pending.as_file().sync_all()?;
                pending.persist_noclobber(&path)?;
                created.push(path);
            }
            ensure!(
                free >= self.encoding.byte_limit(),
                "OCI backing filesystem has insufficient available bytes for image publication"
            );
            self.publish_image(manifest, &target, usage)?;
            Ok(())
        })();
        if result.is_err() {
            for path in &created {
                fs::remove_file(path).context("cannot roll back an archive blob")?;
            }
        }
        result.map(|()| Some(created))
    }

    pub(super) fn prepare(
        &mut self,
        reference: &str,
        platform: LinuxPlatform,
        credentials: Option<&registry_auth::Credentials>,
        buildkit_seed: Option<&Path>,
    ) -> anyhow::Result<(Image, bool)> {
        let name = self.reference(reference)?;
        let scoped = !matches!(name.origin, Origin::Public);
        let reference = name.canonical(name.manifest);
        if !scoped && credentials.is_none() {
            if let Some(image) = self
                .get(&reference)?
                .filter(|image| image.matches(platform))
            {
                return Ok((image, false));
            }
            // Buildx pulls its docker-container worker even on managed hosts
            // that bundle the same immutable OCI layout as the default driver.
            if let Some(layout) = buildkit_seed
                .filter(|_| reference == super::buildkit::IMAGE && platform == LinuxPlatform::Arm64)
            {
                self.seed_layout(
                    layout,
                    &reference,
                    conjet_launch_service::spec::BUILDKIT_CONFIG,
                )
                .context("stage the pinned BuildKit worker")?;
                let image = self
                    .get(&reference)?
                    .context("missing staged BuildKit image")?;
                return Ok((image, false));
            }
        }
        let mut download = self.download(name.origin, credentials)?;
        if scoped {
            // Prove this repository's binding even when another alias already
            // materialized the manifest and layers in the shared store.
            let mut proof = Vec::new();
            self.receive_scoped(
                name.origin,
                Some(&name.repository),
                &format!("/v2/{}/manifests/{}", name.repository, name.manifest),
                false,
                METADATA,
                &mut download,
                &mut proof,
            )?;
            public_registry::verified_manifest(&proof, name.manifest, platform)?;
            download.manifest = Some(proof);
            if let Some(image) = self
                .get(&reference)?
                .filter(|image| image.matches(platform))
            {
                return Ok((image, true));
            }
        }
        let missing = !self
            .root
            .join("blobs/sha256")
            .join(suffix(name.manifest)?)
            .try_exists()?;
        self.prepare_digest(&reference, name, platform, download)
            .map(|image| (image, scoped || missing))
    }

    fn prepare_digest(
        &mut self,
        reference: &str,
        name: Reference<'_>,
        platform: LinuxPlatform,
        mut download: Download<'_>,
    ) -> anyhow::Result<Image> {
        self.receive(&name, "manifests", name.manifest, METADATA, &mut download)?;
        let resolved = (|| {
            let bytes = oci_stage::read_bounded(
                &self.root,
                &self.root.join("blobs/sha256").join(suffix(name.manifest)?),
                METADATA,
            )?;
            let resolved = public_registry::verified_manifest(&bytes, name.manifest, platform)?;
            let proof = self.root.join("indexes").join(suffix(name.manifest)?);
            if resolved.digest != name.manifest {
                ensure!(
                    proof.try_exists()?
                        || self.root.join("indexes").read_dir()?.count() < MAX_INDEXES,
                    "native registry index cache capacity exceeded"
                );
            }
            Ok::<_, anyhow::Error>((bytes, resolved, proof))
        })();
        let (bytes, resolved, proof) = match resolved {
            Ok(resolved) => resolved,
            Err(error) => {
                for path in download.created {
                    fs::remove_file(path).context("cannot roll back registry manifest")?;
                }
                return Err(error);
            }
        };
        if resolved.digest == name.manifest {
            return self.prepare_reference(
                reference,
                &name,
                platform,
                Some(resolved.size),
                download,
            );
        }
        let child = Reference {
            repository: name.repository.clone(),
            manifest: &resolved.digest,
            origin: name.origin,
        };
        let index_blob = self.root.join("blobs/sha256").join(suffix(name.manifest)?);
        let downloaded_manifest = download
            .created
            .contains(&index_blob)
            .then(|| name.manifest.to_owned());
        let mut image = self.prepare_reference(
            &name.canonical(&resolved.digest),
            &child,
            platform,
            Some(resolved.size),
            download,
        )?;
        if !proof.try_exists()? {
            let mut pending = tempfile::NamedTempFile::new_in(self.root.join("indexes"))?;
            if platform == LinuxPlatform::Amd64 {
                pending.write_all(AMD64_INDEX_HEADER)?;
            }
            pending.write_all(&bytes)?;
            pending.as_file().sync_all()?;
            pending.persist_noclobber(&proof)?;
            File::open(self.root.join("indexes"))?.sync_all()?;
            image.fresh_index = Some(NewIndex {
                proof,
                downloaded_manifest,
            });
        }
        // A second platform gets its own immutable child reference. Do
        // not silently retarget a container saved against the first child.
        if image.fresh_index.is_some() || self.resolve_manifest(name.manifest)? == resolved.digest {
            image.metadata.reference = name.canonical(name.manifest);
        } else {
            image.source_index = Some(name.manifest.to_owned());
        }
        if matches!(name.origin, Origin::Public) {
            let repository = name.repository.into_owned();
            self.resolved_public.insert(resolved.digest, repository);
        }
        Ok(image)
    }

    pub(super) fn prepare_tagged(
        &mut self,
        tagged: &Tagged<'_>,
        platform: LinuxPlatform,
        credentials: Option<&registry_auth::Credentials>,
    ) -> anyhow::Result<Image> {
        let mut download = self.download(tagged.origin, credentials)?;
        if !matches!(tagged.origin, Origin::Public) {
            let mut raw = Vec::new();
            self.receive_scoped(
                tagged.origin,
                Some(&tagged.repository),
                &format!("/v2/{}/manifests/{}", tagged.repository, tagged.tag),
                false,
                METADATA,
                &mut download,
                &mut raw,
            )?;
            let resolved = public_registry::resolve_manifest(&raw, platform)?;
            let digest = resolved.source_digest();
            let reference = format!("{}@{digest}", tagged.name);
            if let Some(image) = self
                .get(&reference)?
                .filter(|image| image.matches(platform))
            {
                return Ok(image);
            }
            let name = Reference {
                repository: tagged.repository.clone(),
                manifest: digest,
                origin: tagged.origin,
            };
            download.manifest = Some(raw);
            return self.prepare_digest(&reference, name, platform, download);
        }
        let repository = &tagged.repository;
        let (resolved, raw) = if download.hub.is_some() {
            let deadline = download.deadline;
            download
                .public_token(repository)?
                .resolve(repository, tagged.tag, platform, deadline)?
        } else {
            let body = self.anonymous.read(
                repository,
                "manifests",
                tagged.tag,
                oci_stage::METADATA_LIMIT,
                download.deadline,
            )?;
            (public_registry::resolve_manifest(&body, platform)?, body)
        };
        if repository.as_ref() == "moby/buildkit" && tagged.tag == "buildx-stable-1" {
            ensure!(
                super::buildkit::approved_manifest(&resolved.digest),
                "Docker Hub's default BuildKit worker has an unqualified manifest {}",
                resolved.digest
            );
        }
        download.manifest = Some(raw);
        let manifest = resolved.source_digest();
        let reference = format!("{}@{manifest}", tagged.name);
        let name = Reference {
            repository: repository.clone(),
            manifest,
            origin: Origin::Public,
        };
        let image = if resolved.index_digest.is_some() {
            self.prepare_digest(&reference, name, platform, download)?
        } else {
            self.prepare_reference(&reference, &name, platform, Some(resolved.size), download)?
        };
        self.resolved_public
            .insert(resolved.digest, repository.to_string());
        Ok(image)
    }

    pub(super) fn publish_owned_tag(
        &self,
        tagged: &Tagged<'_>,
        image: &Image,
    ) -> anyhow::Result<usize> {
        let Origin::Loopback(address) = tagged.origin else {
            anyhow::bail!("native pushes require an owned loopback registry");
        };
        let manifest = oci_stage::read_manifest(&self.root, &image.manifest)?;
        let encoded = oci_stage::blob(&self.root, &image.manifest, METADATA)?;
        let object: Value = serde_json::from_slice(&encoded)?;
        let content_type = match object["mediaType"].as_str() {
            Some("application/vnd.docker.distribution.manifest.v2+json") => {
                "application/vnd.docker.distribution.manifest.v2+json"
            }
            None | Some("application/vnd.oci.image.manifest.v1+json") => {
                "application/vnd.oci.image.manifest.v1+json"
            }
            _ => anyhow::bail!("unsupported native registry upload manifest"),
        };
        let deadline = Instant::now() + Duration::from_secs(110);
        let client = super::registry_push::Upload::new(address, &tagged.repository, deadline);
        for descriptor in std::iter::once(manifest.config).chain(manifest.layers) {
            let key = suffix(&descriptor.digest)?;
            let path = self.root.join("blobs/sha256").join(key);
            let size = descriptor.size as u64;
            let file = oci_stage::open_bounded(&self.root, &path, size)?;
            ensure!(
                file.metadata()?.len() == size,
                "registry upload blob size differs"
            );
            client.blob(&descriptor.digest, size, file)?;
        }
        client.manifest(tagged.tag, &image.manifest, content_type, &encoded)?;
        Ok(encoded.len())
    }

    pub(super) fn authenticate(
        &self,
        credentials: &registry_auth::Credentials,
    ) -> Result<String, Rejected> {
        self.authenticate_using(credentials, |credentials| {
            public_registry::Token::authenticate(
                credentials,
                Instant::now() + Duration::from_secs(15),
            )
        })
    }

    fn authenticate_using(
        &self,
        credentials: &registry_auth::Credentials,
        hub_exchange: impl FnOnce(&registry_auth::Credentials) -> anyhow::Result<()>,
    ) -> Result<String, Rejected> {
        let address = credentials
            .server_address()
            .unwrap_or("https://index.docker.io/v1/");
        if registry_auth::is_hub_address(address) {
            if !self.public.enabled() {
                return Err(Rejected::bad("public registry authentication is disabled"));
            }
            credentials
                .validate_hub_origin()
                .map_err(|_| Rejected::bad("invalid Docker Hub credentials"))?;
            hub_exchange(credentials).map_err(|error| {
                if error.is::<registry_auth::Unauthorized>() {
                    Rejected(401, "registry authentication failed".into())
                } else {
                    Rejected::internal("Docker Hub login could not be completed")
                }
            })?;
            return Ok(String::new());
        }
        let authority = address
            .strip_prefix("https://")
            .or_else(|| address.strip_prefix("http://"))
            .unwrap_or(address);
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        let origin = self.scoped_origin(authority).map_err(|_| {
            Rejected::bad("registry authentication requires an approved private origin")
        })?;
        let mut access = self
            .download(origin, Some(credentials))
            .map_err(|_| Rejected::bad("invalid credentials for the selected private origin"))?;
        access.deadline = Instant::now() + Duration::from_secs(15);
        self.receive_scoped(
            origin,
            None,
            "/v2/",
            false,
            16 * 1024,
            &mut access,
            &mut io::sink(),
        )
        .map_err(|error| {
            if error.is::<registry_auth::Unauthorized>() {
                Rejected(401, "registry authentication failed".into())
            } else {
                Rejected::internal("private registry login could not be completed")
            }
        })?;
        Ok(access
            .local
            .and_then(|auth| auth.identity_token)
            .unwrap_or_default())
    }

    pub(super) fn inspect_distribution(
        &self,
        reference: &str,
        credentials: Option<&registry_auth::Credentials>,
    ) -> Result<Value, Rejected> {
        let (name, digest) = match reference.rsplit_once('@') {
            Some((name, digest)) => {
                suffix(digest).map_err(|error| Rejected::bad(error.to_string()))?;
                (name, Some(digest))
            }
            None => (reference, None),
        };
        let target = self
            .tagged(name)
            .map_err(|error| Rejected::bad(error.to_string()))?;
        let result = (|| {
            let mut access = self.download(target.origin, credentials)?;
            access.deadline = Instant::now() + Duration::from_secs(15);
            let mut fetch = |kind, reference, bound| {
                let mut bytes = Vec::new();
                if matches!(target.origin, Origin::Public) {
                    let deadline = access.deadline;
                    if access.hub.is_none() {
                        return self.anonymous.read(
                            &target.repository,
                            kind,
                            reference,
                            bound,
                            deadline,
                        );
                    }
                    access.public_token(&target.repository)?.download(
                        &target.repository,
                        kind,
                        reference,
                        bound,
                        deadline,
                        &mut bytes,
                    )?;
                } else {
                    self.receive_scoped(
                        target.origin,
                        Some(&target.repository),
                        &format!("/v2/{}/{kind}/{reference}", target.repository),
                        kind == "blobs",
                        bound,
                        &mut access,
                        &mut bytes,
                    )?;
                }
                Ok::<_, anyhow::Error>(bytes)
            };
            let bytes = fetch("manifests", digest.unwrap_or(target.tag), METADATA)?;
            let manifest_digest = format!("sha256:{:x}", Sha256::digest(&bytes));
            ensure!(
                digest.is_none_or(|expected| expected == manifest_digest),
                "registry manifest digest mismatch"
            );
            let manifest: Value = serde_json::from_slice(&bytes)?;
            ensure!(
                manifest["schemaVersion"] == 2,
                "unsupported registry schema version"
            );
            let media = manifest["mediaType"].as_str().unwrap_or(DOCKER_MANIFEST);
            let platforms = match media {
                DOCKER_LIST => Some(
                    manifest["manifests"]
                        .as_array()
                        .context("registry manifest list lacks descriptors")?
                        .iter()
                        .map(|entry| distribution_platform(&entry["platform"]))
                        .collect::<Vec<_>>(),
                ),
                DOCKER_MANIFEST => {
                    let config = &manifest["config"];
                    let digest = config["digest"]
                        .as_str()
                        .context("registry manifest lacks config digest")?;
                    let digest_hex = suffix(digest)?;
                    let size = config["size"]
                        .as_u64()
                        .filter(|size| (1..=METADATA as u64).contains(size))
                        .context("registry manifest config size exceeds its bound")?
                        as usize;
                    let bytes = fetch("blobs", digest, size)?;
                    ensure!(
                        bytes.len() == size
                            && format!("{:x}", Sha256::digest(&bytes)) == digest_hex,
                        "registry config digest or size differs"
                    );
                    let config: Value = serde_json::from_slice(&bytes)?;
                    let platform = distribution_platform(&config);
                    (platform["os"] != "" || platform["architecture"] != "")
                        .then_some(vec![platform])
                }
                IMAGE_INDEX | IMAGE_MANIFEST => None,
                _ => anyhow::bail!("unsupported registry manifest media type"),
            };
            Ok(json!({
                "Descriptor": {"mediaType": media, "digest": manifest_digest, "size": bytes.len()},
                "Platforms": platforms,
            }))
        })();
        result.map_err(|error: anyhow::Error| {
            if error.is::<registry_auth::Unauthorized>() {
                Rejected(401, "registry authentication failed".into())
            } else if error.is::<NotFound>() {
                Rejected(404, "registry resource not found".into())
            } else {
                Rejected::internal(format!("{error:#}"))
            }
        })
    }

    fn download<'a>(
        &self,
        origin: Origin<'_>,
        credentials: Option<&'a registry_auth::Credentials>,
    ) -> anyhow::Result<Download<'a>> {
        let hub = if matches!(origin, Origin::Public) {
            credentials
        } else {
            None
        };
        if let Some(credentials) = hub {
            ensure!(
                self.public.enabled(),
                "public registry authentication is disabled"
            );
            credentials.validate_hub_origin()?;
        }
        let local = if let Some(credentials) = credentials.filter(|_| hub.is_none()) {
            match origin {
                Origin::Loopback(address) => credentials.validate_origin(address)?,
                Origin::Tls(authority) => credentials.validate_tls_origin(authority)?,
                Origin::Public => {
                    anyhow::bail!("registry credentials require an allowlisted origin")
                }
            }
            Some(LocalAuth {
                credentials,
                authorization: credentials.bearer_header(),
                identity_token: None,
            })
        } else {
            None
        };
        let seconds = if self.encoding == PackageEncoding::DiskV2 {
            110
        } else {
            25
        };
        Ok(Download {
            free: self.free_bytes()?,
            created: Vec::new(),
            deadline: Instant::now() + Duration::from_secs(seconds),
            token: None,
            manifest: None,
            local,
            hub,
        })
    }

    fn prepare_reference(
        &self,
        reference: &str,
        name: &Reference<'_>,
        platform: LinuxPlatform,
        manifest_size: Option<usize>,
        mut download: Download<'_>,
    ) -> anyhow::Result<Image> {
        if let Some(image) = self.get_manifest(reference, name.manifest)? {
            ensure!(
                image.matches(platform),
                "image does not match the specified platform {}",
                platform.name()
            );
            if let Some(size) = manifest_size {
                let bytes = oci_stage::blob(&self.root, name.manifest, METADATA)?;
                ensure!(bytes.len() == size, "registry manifest size differs");
            }
            return Ok(image);
        }
        let disk = self.encoding == PackageEncoding::DiskV2;
        let mut total_layer = if disk {
            oci_stage::DISK_COMPRESSED_BUDGET as usize
        } else {
            LAYERS
        };
        let results = (|| {
            self.receive(
                name,
                "manifests",
                name.manifest,
                manifest_size.unwrap_or(METADATA),
                &mut download,
            )?;
            if let Some(size) = manifest_size {
                let path = self.root.join("blobs/sha256").join(suffix(name.manifest)?);
                ensure!(
                    fs::metadata(path)?.len() == size as u64,
                    "registry manifest size differs"
                );
            }
            let manifest = oci_stage::read_manifest(&self.root, name.manifest)?;
            for layer in &manifest.layers {
                ensure!(
                    layer.size <= total_layer,
                    "OCI layer descriptors exceed network budget"
                );
                total_layer -= layer.size;
            }
            ensure!(
                manifest.config.size <= METADATA,
                "OCI config exceeds network budget"
            );
            let blobs = std::iter::once(&manifest.config).chain(&manifest.layers);
            if matches!(name.origin, Origin::Public) {
                self.receive_public_blobs(&name.repository, blobs, &mut download)?;
            } else {
                for blob in blobs {
                    self.receive(name, "blobs", &blob.digest, blob.size, &mut download)?;
                }
            }
            ensure!(
                download.free >= self.encoding.byte_limit(),
                "OCI backing filesystem has insufficient available bytes for image publication"
            );
            self.publish_image(
                name.manifest,
                &self.path(name.manifest)?,
                oci_stage::ImageUse::Registry(platform),
            )?;
            let mut image = self
                .get_manifest(reference, name.manifest)?
                .context("published OCI receipt is missing")?;
            image.fresh_manifest = true;
            Ok(image)
        })();
        if results.is_err() && !self.path(name.manifest)?.try_exists()? {
            for path in download.created {
                fs::remove_file(path).context("could not roll back a newly downloaded OCI blob")?;
            }
        }
        results
    }

    pub(super) fn validate_reference(&self, reference: &str) -> anyhow::Result<()> {
        self.reference(reference).map(|_| ())
    }

    pub(super) fn canonical_reference(&self, reference: &str) -> anyhow::Result<String> {
        let name = self.reference(reference)?;
        Ok(name.canonical(name.manifest))
    }

    fn missing_blob(&self, digest: &str, bound: usize) -> anyhow::Result<Option<PathBuf>> {
        let expected = suffix(digest)?;
        let file = self.root.join("blobs/sha256").join(expected);
        if file.try_exists()? {
            let mut stored = oci_stage::open_bounded(&self.root, &file, bound as u64)?;
            let size = stored.metadata()?.len();
            ensure!(
                oci_stage::digest_file(&mut stored, size)? == expected,
                "cached OCI blob digest mismatch"
            );
            return Ok(None);
        }
        Ok(Some(file))
    }

    fn receive_public_blobs<'a>(
        &self,
        repository: &str,
        blobs: impl Iterator<Item = &'a oci_stage::Descriptor>,
        download: &mut Download<'_>,
    ) -> anyhow::Result<()> {
        // Reserve the entire batch before starting workers. Repeated layers
        // share a single transfer and only the owner publishes verified files.
        let mut seen = BTreeMap::new();
        let mut jobs = Vec::new();
        let mut available = download.free;
        for blob in blobs {
            if let Some(size) = seen.insert(&blob.digest, blob.size) {
                ensure!(size == blob.size, "conflicting OCI blob sizes");
                continue;
            }
            if let Some(file) = self.missing_blob(&blob.digest, blob.size)? {
                available = available
                    .checked_sub(blob.size as u64)
                    .context("insufficient space for OCI blobs")?;
                jobs.push((blob, file));
            }
        }
        if jobs.is_empty() {
            return Ok(());
        }
        let deadline = download.deadline;
        let token = download
            .hub
            .is_some()
            .then(|| download.public_token(repository))
            .transpose()?;
        let pending = fetch_blobs(&jobs, |blob, pending| match token {
            Some(token) => token.download(
                repository,
                "blobs",
                &blob.digest,
                blob.size,
                deadline,
                pending,
            ),
            None => self.anonymous.download(
                repository,
                "blobs",
                &blob.digest,
                blob.size,
                deadline,
                pending,
            ),
        })?;
        for ((blob, file), pending) in jobs.into_iter().zip(pending) {
            pending.persist_noclobber(&file)?;
            download.free -= blob.size as u64;
            download.created.push(file);
        }
        Ok(())
    }

    fn receive(
        &self,
        name: &Reference,
        kind: &str,
        digest: &str,
        bound: usize,
        download: &mut Download<'_>,
    ) -> anyhow::Result<()> {
        // Consume the tag or scoped digest response even on cache hits so an
        // index body can never be mistaken for its selected child manifest.
        let response = if kind == "manifests" {
            download.manifest.take()
        } else {
            None
        };
        let expected = suffix(digest)?;
        let Some(file) = self.missing_blob(digest, bound)? else {
            return Ok(());
        };
        let bound = bound.min(download.free as usize);
        let mut pending = tempfile::NamedTempFile::new_in(file.parent().expect("blob parent"))?;
        let size = if let Some(bytes) = response {
            ensure!(
                bytes.len() <= bound,
                "registry manifest exceeds its byte bound"
            );
            pending.write_all(&bytes)?;
            bytes.len() as u64
        } else {
            match name.origin {
                Origin::Public if download.hub.is_none() => self.anonymous.download(
                    &name.repository,
                    kind,
                    digest,
                    bound,
                    download.deadline,
                    &mut pending,
                )?,
                Origin::Public => {
                    let deadline = download.deadline;
                    download.public_token(&name.repository)?.download(
                        &name.repository,
                        kind,
                        digest,
                        bound,
                        deadline,
                        &mut pending,
                    )?
                }
                origin => self.receive_scoped(
                    origin,
                    Some(&name.repository),
                    &format!("/v2/{}/{kind}/{digest}", name.repository),
                    kind == "blobs",
                    bound,
                    download,
                    &mut pending,
                )?,
            }
        };
        ensure!(
            oci_stage::digest_file(pending.as_file_mut(), size)? == expected,
            "registry blob digest mismatch"
        );
        pending.as_file().sync_all()?;
        pending.persist_noclobber(&file)?;
        download.free -= size;
        download.created.push(file);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn receive_scoped(
        &self,
        origin: Origin<'_>,
        repository: Option<&str>,
        path: &str,
        redirects: bool,
        bound: usize,
        download: &mut Download<'_>,
        target: &mut impl Write,
    ) -> anyhow::Result<u64> {
        match origin {
            Origin::Loopback(address) => {
                receive_local(address, repository, path, bound, download, target)
            }
            Origin::Tls(authority) => {
                let trust = self
                    .tls
                    .as_ref()
                    .context("missing approved HTTPS registry")?;
                let mut response = trust.get(
                    authority,
                    path,
                    download
                        .local
                        .as_ref()
                        .and_then(|value| value.authorization.as_deref()),
                    redirects,
                    bound,
                    download.deadline,
                    &self.root,
                    target,
                )?;
                if response.status == 401 {
                    let auth = download
                        .local
                        .as_mut()
                        .filter(|value| value.authorization.is_none())
                        .ok_or(registry_auth::Unauthorized)?;
                    let challenge = response
                        .challenge
                        .as_deref()
                        .ok_or(registry_auth::Unauthorized)?;
                    let token_authority = trust.token_authority(authority);
                    let (header, identity_token) = match registry_auth::Challenge::parse_https(
                        challenge,
                        token_authority,
                        repository,
                    )
                    .map_err(|_| registry_auth::Unauthorized)?
                    {
                        registry_auth::Challenge::Basic => (auth.credentials.basic_header()?, None),
                        registry_auth::Challenge::Bearer { request_target } => {
                            let login = repository.is_none();
                            let tokens = self.https_token(
                                trust,
                                token_authority,
                                &request_target,
                                auth.credentials,
                                login,
                                download.deadline,
                            )?;
                            let identity_token = if login {
                                tokens.identity_token.or_else(|| {
                                    auth.credentials.identity_token().map(str::to_owned)
                                })
                            } else {
                                None
                            };
                            (tokens.authorization, identity_token)
                        }
                    };
                    response = trust.get(
                        authority,
                        path,
                        Some(&header),
                        redirects,
                        bound,
                        download.deadline,
                        &self.root,
                        target,
                    )?;
                    if response.status == 200 {
                        auth.authorization = Some(header);
                        auth.identity_token = identity_token;
                    }
                }
                if matches!(response.status, 401 | 403) {
                    return Err(registry_auth::Unauthorized.into());
                }
                if response.status == 404 {
                    return Err(NotFound("HTTPS registry request failed").into());
                }
                ensure!(response.status == 200, "HTTPS registry request failed");
                Ok(response.bytes)
            }
            Origin::Public => anyhow::bail!("public registry requires pinned transport"),
        }
    }

    fn https_token(
        &self,
        trust: &super::registry_tls::Trust,
        authority: &str,
        request_target: &str,
        credentials: &registry_auth::Credentials,
        login: bool,
        deadline: Instant,
    ) -> anyhow::Result<registry_auth::TokenResponse> {
        let (status, raw) = if let Some(token) = credentials.identity_token() {
            let (path, query) = request_target
                .split_once('?')
                .context("HTTPS token request is missing service parameters")?;
            let form = registry_auth::refresh_form(query, token);
            trust.post_token(authority, path, &form, deadline, &self.root)?
        } else {
            let path = if login {
                Cow::Owned(format!(
                    "{request_target}&offline_token=true&client_id=docker"
                ))
            } else {
                Cow::Borrowed(request_target)
            };
            let basic = credentials.basic_header()?;
            let mut raw = Vec::new();
            let response = trust.get(
                authority,
                &path,
                Some(&basic),
                false,
                16 * 1024,
                deadline,
                &self.root,
                &mut raw,
            )?;
            (response.status, raw)
        };
        if matches!(status, 401 | 403) {
            return Err(registry_auth::Unauthorized.into());
        }
        ensure!(status == 200, "HTTPS registry token request failed");
        registry_auth::token_response(&raw)
    }

    fn chain(image: &Image) -> anyhow::Result<String> {
        let diffs = image.receipt["diff_ids"]
            .as_array()
            .context("missing image DiffIDs")?;
        let mut parent: Option<String> = None;
        for diff in diffs {
            parent = Some(conjet_launch_service::layer_store::snapshot_chain(
                parent.as_deref(),
                diff.as_str().context("invalid DiffID")?,
                &image.metadata.config_digest,
            )?);
        }
        parent.context("empty image layer history")
    }

    pub(super) fn layer_plan(&self, image: &Image) -> anyhow::Result<LayerPlan> {
        Ok(LayerPlan {
            root: self.root.clone(),
            receipt: image.receipt.clone(),
            config: image.metadata.config_digest.clone(),
            manifest: image.manifest.clone(),
            chain: Self::chain(image)?,
        })
    }

    pub(super) fn record_layer(&mut self, plan: &LayerPlan) {
        self.installed
            .insert(plan.config.clone(), format!("layer:{}", plan.chain));
    }

    fn ensure_layers(
        &mut self,
        peer: &mut client::Connection,
        image: &Image,
    ) -> anyhow::Result<()> {
        let plan = self.layer_plan(image)?;
        plan.install(peer)?;
        self.record_layer(&plan);
        Ok(())
    }

    pub(super) fn ensure_guest(
        &mut self,
        peer: &mut client::Connection,
        image: &Image,
    ) -> anyhow::Result<()> {
        if self.installed(image)? {
            return Ok(());
        }
        if peer.layer_store && self.encoding == PackageEncoding::DiskV2 {
            return self.ensure_layers(peer, image);
        }
        let digest = &image.metadata.config_digest;
        let (package_path, package_receipt) = self.ensure_package(image)?;
        let hash = package_receipt["package_sha256"]
            .as_str()
            .context("missing staged OCI package digest")?;
        let encoding = package_encoding(&package_receipt)?;
        ensure!(
            encoding != PackageEncoding::DiskV2 || self.encoding == PackageEncoding::DiskV2,
            "the cached image requires the native disk store"
        );
        let mut package = oci_stage::open_bounded(
            &self.root,
            &package_path.join(package_name(encoding)),
            encoding.byte_limit(),
        )?;
        let size = package.metadata()?.len();
        ensure!(
            oci_stage::digest_file(&mut package, size)? == hash,
            "staged OCI package digest mismatch"
        );
        image::install_reader(peer, digest, hash, encoding, size, BufReader::new(package))?;
        self.installed.insert(digest.to_owned(), hash.to_owned());
        Ok(())
    }

    pub(super) fn installed(&self, image: &Image) -> anyhow::Result<bool> {
        ensure!(
            image.matches(LinuxPlatform::Arm64)
                || (self.qemu_x86_64 && image.matches(LinuxPlatform::Amd64)),
            "unsupported image platform for this guest, linux/amd64 requires the packaged QEMU interpreter"
        );
        let Some(hash) = self.installed.get(&image.metadata.config_digest) else {
            return Ok(false);
        };
        if let Some(chain) = hash.strip_prefix("layer:") {
            ensure!(
                Self::chain(image)? == chain,
                "guest config has a different layer history"
            );
            return Ok(true);
        }
        // A second manifest can name an already-installed config. Materialize
        // its compatibility package only now, to verify content equality before
        // reusing the guest root instead of attempting a conflicting Begin.
        let (_, receipt) = self.ensure_package(image)?;
        ensure!(
            receipt["package_sha256"] == *hash,
            "guest config has different staged content"
        );
        Ok(true)
    }

    pub(super) fn evict_idle_guest_roots(
        &mut self,
        peer: &mut client::Connection,
        active: &BTreeSet<&str>,
        failure: &anyhow::Error,
    ) -> anyhow::Result<()> {
        // An earlier interrupted install can leave unbound snapshots even
        // when all installed roots are pinned. Keep only verified progress.
        let quota = matches!(failure.downcast_ref::<super::WireError>(),
            Some(super::WireError::PeerError(code)) if code == super::LAYER_STORE_FULL);
        let retain = failure
            .downcast_ref::<PreparedPrefix>()
            .and_then(|prefix| prefix.0.as_deref())
            .filter(|_| quota);
        let idle: Vec<_> = self
            .installed
            .keys()
            .filter(|digest| !active.contains(digest.as_str()))
            .cloned()
            .collect();
        if quota
            && !idle
                .iter()
                .any(|id| self.installed[id].starts_with("layer:"))
        {
            image::image_request(
                peer,
                json!({"action":"layer_prune", "retain_chain":retain}),
                30_000,
            )?;
        }
        for digest in idle {
            self.remove_guest_root(peer, &digest, retain)?;
        }
        Ok(())
    }

    pub(super) fn prune_guest_content(&self, peer: &mut client::Connection) -> anyhow::Result<()> {
        if peer.layer_store {
            image::image_request(peer, json!({"action":"layer_prune"}), 30_000)?;
        }
        Ok(())
    }

    fn remove_guest_root(
        &mut self,
        peer: &mut client::Connection,
        digest: &str,
        retain: Option<&str>,
    ) -> anyhow::Result<()> {
        let action = if self
            .installed
            .get(digest)
            .is_some_and(|value| value.starts_with("layer:"))
        {
            "layer_remove"
        } else {
            "remove"
        };
        let mut operation = json!({"action":action, "config_digest":digest});
        if action == "layer_remove" && retain.is_some() {
            operation["retain_chain"] = json!(retain);
        }
        image::image_request(
            peer,
            operation,
            if action == "layer_remove" {
                30_000
            } else {
                1000
            },
        )?;
        self.installed.remove(digest);
        Ok(())
    }

    pub(super) fn remove(
        &mut self,
        peer: &mut client::Connection,
        image: Image,
    ) -> anyhow::Result<u64> {
        if !self.installed.contains_key(&image.metadata.config_digest) {
            self.prune_guest_content(peer)?;
        }
        if self.installed.contains_key(&image.metadata.config_digest) {
            // Another manifest can share the same config and the installed root.
            let mut keep = false;
            for item in self.root.join("images").read_dir()? {
                let item = item?;
                let name = item
                    .file_name()
                    .into_string()
                    .map_err(|_| io::Error::other("invalid image store entry"))?;
                let digest = format!("sha256:{name}");
                if digest != image.manifest
                    && self.receipt(&digest)?["config_digest"] == image.metadata.config_digest
                {
                    keep = true;
                }
            }
            if !keep {
                self.remove_guest_root(peer, &image.metadata.config_digest, None)?;
            }
        }
        self.remove_cached_image(&image)
    }

    pub(super) fn rollback_full_pull(&mut self, image: &Image) -> anyhow::Result<()> {
        if let Some(index) = &image.fresh_index {
            fs::remove_file(&index.proof).context("cannot roll back registry index")?;
        }
        if image.fresh_manifest {
            ensure!(
                !self.installed.contains_key(&image.metadata.config_digest),
                "cannot roll back an installed registry image"
            );
            self.remove_cached_image(image)?;
        }
        if let Some(digest) = image
            .fresh_index
            .as_ref()
            .and_then(|index| index.downloaded_manifest.as_deref())
        {
            if !self.inventory()?.contains(digest) {
                let path = self.root.join("blobs/sha256").join(suffix(digest)?);
                fs::remove_file(path).context("cannot roll back registry index blob")?;
            }
        }
        Ok(())
    }

    fn remove_cached_image(&mut self, image: &Image) -> anyhow::Result<u64> {
        let removed = Self::references(&image.receipt)?;
        let retired = self
            .root
            .join("images")
            .join(format!(".deleted-{}", suffix(&image.manifest)?));
        fs::rename(self.path(&image.manifest)?, &retired)?;
        let used = self.inventory()?;
        let mut reclaimed = 0u64;
        for digest in removed.difference(&used) {
            let file = self.root.join("blobs/sha256").join(suffix(digest)?);
            let bytes = file.metadata()?.len();
            fs::remove_file(file)?;
            reclaimed += bytes;
        }
        fs::remove_dir_all(retired)?;
        self.resolved_public.remove(&image.manifest);
        Ok(reclaimed)
    }
}

fn distribution_platform(value: &Value) -> Value {
    let mut platform = json!({
        "architecture": value["architecture"].as_str().unwrap_or_default(),
        "os": value["os"].as_str().unwrap_or_default(),
    });
    for key in ["variant", "os.version"] {
        if let Some(field) = value[key].as_str().filter(|field| !field.is_empty()) {
            platform[key] = json!(field);
        }
    }
    if let Some(features) = value["os.features"]
        .as_array()
        .filter(|features| !features.is_empty())
    {
        platform["os.features"] = json!(features);
    }
    platform
}

pub(super) fn remaining(deadline: Instant) -> anyhow::Result<Duration> {
    ensure!(
        !STOP.load(Ordering::Acquire),
        "native Docker owner is stopping"
    );
    let remaining = deadline.saturating_duration_since(Instant::now());
    ensure!(!remaining.is_zero(), "registry request deadline elapsed");
    Ok(remaining.min(IO_TIMEOUT))
}

fn receive_local(
    address: SocketAddr,
    repository: Option<&str>,
    path: &str,
    bound: usize,
    download: &mut Download<'_>,
    target: &mut impl Write,
) -> anyhow::Result<u64> {
    let deadline = download.deadline;
    let mut response = local_request(
        address,
        path,
        download
            .local
            .as_ref()
            .and_then(|auth| auth.authorization.as_deref()),
        deadline,
    )?;
    if response.status == 401 {
        let auth = download
            .local
            .as_mut()
            .filter(|auth| auth.authorization.is_none())
            .ok_or(registry_auth::Unauthorized)?;
        let challenge = response
            .challenge
            .as_deref()
            .ok_or(registry_auth::Unauthorized)?;
        let header = match registry_auth::Challenge::parse(challenge, address, repository)? {
            registry_auth::Challenge::Basic => auth.credentials.basic_header()?,
            registry_auth::Challenge::Bearer { request_target } => {
                let basic = auth.credentials.basic_header()?;
                let token_response =
                    local_request(address, &request_target, Some(&basic), deadline)?;
                let mut raw = Vec::new();
                token_response.read(16 * 1024, deadline, &mut raw)?;
                registry_auth::token_authorization(&raw)?
            }
        };
        response = local_request(address, path, Some(&header), deadline)?;
        if response.status == 200 {
            auth.authorization = Some(header);
        }
    }
    response.read(bound, deadline, target)
}

struct LocalResponse {
    reader: BufReader<TcpStream>,
    status: u16,
    length: Option<usize>,
    challenge: Option<String>,
}

impl LocalResponse {
    fn read(
        mut self,
        bound: usize,
        deadline: Instant,
        target: &mut impl Write,
    ) -> anyhow::Result<u64> {
        if matches!(self.status, 401 | 403) {
            return Err(registry_auth::Unauthorized.into());
        }
        if self.status == 404 {
            return Err(NotFound("registry request failed").into());
        }
        ensure!(self.status == 200, "registry request failed");
        let length = self
            .length
            .filter(|length| *length <= bound)
            .context("registry blob is missing its length or exceeds its bound")?;
        let mut written = 0;
        let mut buffer = [0; 8192];
        while written < length {
            self.reader
                .get_ref()
                .set_read_timeout(Some(remaining(deadline)?))?;
            let count = buffer.len().min(length - written);
            let read = self.reader.read(&mut buffer[..count])?;
            ensure!(read > 0, "registry blob transfer was interrupted");
            target.write_all(&buffer[..read])?;
            written += read;
        }
        Ok(written as u64)
    }
}

fn local_request(
    address: SocketAddr,
    path: &str,
    authorization: Option<&str>,
    deadline: Instant,
) -> anyhow::Result<LocalResponse> {
    let mut socket = TcpStream::connect_timeout(&address, remaining(deadline)?)?;
    socket.set_write_timeout(Some(remaining(deadline)?))?;
    write!(
        socket,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nAccept: application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json, application/octet-stream\r\n"
    )?;
    if let Some(header) = authorization {
        write!(socket, "Authorization: {header}\r\n")?;
    }
    socket.write_all(b"\r\n")?;
    let mut reader = BufReader::new(socket);
    let mut headers = 0usize;
    let mut status = None;
    let mut length = None;
    let mut challenge = None;
    loop {
        reader
            .get_ref()
            .set_read_timeout(Some(remaining(deadline)?))?;
        let mut line = String::new();
        let read = (&mut reader)
            .take((MAX_HEADERS - headers) as u64)
            .read_line(&mut line)?;
        ensure!(
            read > 0 && line.ends_with("\r\n"),
            "invalid registry HTTP headers"
        );
        if headers == 0 {
            let mut fields = line.splitn(3, ' ');
            ensure!(
                matches!(fields.next(), Some("HTTP/1.0" | "HTTP/1.1")),
                "invalid registry status line"
            );
            status = fields
                .next()
                .filter(|value| value.len() == 3)
                .and_then(|value| value.parse::<u16>().ok())
                .filter(|status| (100..600).contains(status));
            ensure!(status.is_some(), "invalid registry status code");
        } else if line == "\r\n" {
            break;
        } else {
            let (key, value) = line
                .split_once(':')
                .context("invalid registry HTTP header")?;
            ensure!(
                !key.eq_ignore_ascii_case("transfer-encoding"),
                "registry must send a bounded fixed-length blob"
            );
            if key.eq_ignore_ascii_case("content-length") {
                ensure!(length.is_none(), "duplicate registry content length");
                length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| anyhow::anyhow!("invalid registry content length"))?,
                );
            }
            if key.eq_ignore_ascii_case("www-authenticate") {
                ensure!(
                    challenge.is_none(),
                    "duplicate registry authentication challenge"
                );
                challenge = Some(value.trim().to_owned());
            }
        }
        headers += read;
    }
    Ok(LocalResponse {
        reader,
        status: status.context("registry status is missing")?,
        length,
        challenge,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer_import(command: &str, wrong_diff: bool) -> archive::Import<'static> {
        platform_import(command, wrong_diff, "arm64")
    }

    fn platform_import(
        command: &str,
        wrong_diff: bool,
        architecture: &str,
    ) -> archive::Import<'static> {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o755);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(7);
        tar.append_data(&mut header, "probe", b"payload".as_slice())
            .unwrap();
        let layer = tar.into_inner().unwrap();
        let diff = if wrong_diff {
            format!("sha256:{}", "0".repeat(64))
        } else {
            archive::digest(&layer)
        };
        let config = serde_json::to_vec(&json!({"os":"linux", "architecture":architecture,
            "config":{"Cmd":[command]}, "rootfs":{"type":"layers","diff_ids":[diff]}}))
        .unwrap();
        let descriptor = |bytes: &[u8], media: &str| {
            json!({"mediaType":media,
            "digest":archive::digest(bytes),"size":bytes.len()})
        };
        let manifest = serde_json::to_vec(&json!({"schemaVersion":2,
            "mediaType":"application/vnd.oci.image.manifest.v1+json",
            "config":descriptor(&config,"application/vnd.oci.image.config.v1+json"),
            "layers":[descriptor(&layer,"application/vnd.oci.image.layer.v1.tar")]}))
        .unwrap();
        archive::Import {
            manifest: archive::digest(&manifest),
            indexes: vec![],
            tags: vec![],
            blobs: [manifest, config, layer]
                .into_iter()
                .map(|bytes| (archive::digest(&bytes), archive::Blob::Inline(bytes)))
                .collect(),
        }
    }

    #[test]
    fn staged_seed_is_independent_private_and_digest_checked() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let seed = root.join("layer");
        fs::write(&seed, b"original").unwrap();
        let file = File::open(&seed).unwrap();
        let blob = archive::Blob::Extent {
            file: &file,
            bytes: 0..8,
        };
        let expected = archive::digest(b"original");
        let stage = || {
            stage_blob(
                &root,
                &blob,
                oci_stage::ImageUse::Native,
                suffix(&expected).unwrap(),
            )
        };
        let pending = stage().unwrap();
        pending.as_file().sync_all().unwrap();
        assert_eq!(pending.as_file().metadata().unwrap().mode() & 0o777, 0o600);
        fs::write(&seed, b"replaced").unwrap();
        assert_eq!(fs::read(pending.path()).unwrap(), b"original");
        drop(pending);
        assert!(stage().is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }

    #[test]
    fn archive_staging_copies_only_the_requested_extent() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let source = root.join("archive");
        fs::write(&source, b"header-content-tail").unwrap();
        let file = File::open(&source).unwrap();
        let blob = archive::Blob::Extent {
            file: &file,
            bytes: 7..14,
        };
        let expected = archive::digest(b"content");
        let pending = stage_blob(
            &root,
            &blob,
            oci_stage::ImageUse::Archive,
            suffix(&expected).unwrap(),
        )
        .unwrap();
        assert_eq!(fs::read(pending.path()).unwrap(), b"content");
    }

    #[test]
    fn pinned_buildkit_pull_rejects_a_corrupt_packaged_manifest() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let seed = root.join("seed");
        let images = root.join("images");
        for path in [&seed, &images] {
            fs::create_dir(path).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let reference = super::super::buildkit::IMAGE;
        let digest = reference.split_once("@sha256:").unwrap().1;
        let blobs = seed.join("blobs/sha256");
        fs::create_dir_all(&blobs).unwrap();
        fs::write(blobs.join(digest), b"corrupt manifest").unwrap();
        let mut store = Store::open(images, &root, None, true, &json!({})).unwrap();
        let error = store
            .prepare(
                reference.trim_start_matches("docker.io/"),
                LinuxPlatform::Arm64,
                None,
                Some(&seed),
            )
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "stage the pinned BuildKit worker");
        assert_eq!(error.root_cause().to_string(), "OCI blob digest mismatch");
        assert!(store.get(reference).unwrap().is_none());
    }

    #[test]
    fn cross_build_archives_preserve_platform_without_native_installation() {
        let temp = tempfile::tempdir().unwrap();
        fs::set_permissions(
            temp.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut store = Store::open(
            root.clone(),
            root.parent().unwrap(),
            None,
            true,
            &json!({"disk_image_store":true}),
        )
        .unwrap();
        let mirror = store.build_mirror().unwrap();
        let _busy = mirror.blob_download.lock().unwrap();
        assert!(Arc::ptr_eq(&mirror, &store.build_mirror().unwrap()));
        let import = platform_import("/probe", false, "amd64");
        let reference = import.reference();
        store.import(vec![import]).unwrap();
        let image = store.get(&reference).unwrap().unwrap();
        assert_eq!(image.receipt["platform"], "linux/amd64");
        assert!(store.installed(&image).is_err());
        store.qemu_x86_64 = true;
        assert!(!store.installed(&image).unwrap());
        let mut info = json!({});
        store.add_image_metadata(&image, &mut info, None).unwrap();
        assert_eq!(info["Architecture"], "amd64");
        assert_eq!(
            info["Manifests"][0]["Descriptor"]["platform"]["architecture"],
            "amd64"
        );
        assert!(
            store
                .import(vec![platform_import("/probe", false, "unknown")])
                .is_err()
        );
    }

    #[test]
    fn mixed_index_preserves_selection_across_restart_and_partial_archive() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temp.path().canonicalize().unwrap();
        let open = || {
            Store::open(
                root.clone(),
                root.parent().unwrap(),
                None,
                true,
                &json!({"disk_image_store":true,"qemu_x86_64":true}),
            )
            .unwrap()
        };
        let store = open();
        assert!(store.qemu_x86_64);
        let mut intel = platform_import("/probe", false, "amd64");
        let arm = platform_import("/probe", false, "arm64");
        let descriptor = |image: &archive::Import<'_>, architecture: &str| {
            json!({"mediaType":IMAGE_MANIFEST, "digest":image.manifest,
                   "size":image.blobs[&image.manifest].len(),
                   "platform":{"os":"linux","architecture":architecture}})
        };
        let index = serde_json::to_vec(&json!({
            "schemaVersion":2, "mediaType":IMAGE_INDEX,
            "manifests":[descriptor(&arm,"arm64"),descriptor(&intel,"amd64")]
        }))
        .unwrap();
        let target = archive::digest(&index);
        intel.indexes.push(archive::IndexBlob {
            digest: target.clone(),
            bytes: index,
        });
        let intel_ref = intel.reference();
        let arm_ref = arm.reference();
        let intel_manifest = intel.manifest.clone();
        store.import(vec![intel, arm]).unwrap();
        drop(store);
        let store = open();
        let primary = store.get(&intel_ref).unwrap().unwrap();
        assert_eq!(primary.manifest, intel_manifest);
        let secondary = store.get(&arm_ref).unwrap().unwrap();
        assert!(secondary.matches(LinuxPlatform::Arm64));
        assert_eq!(
            store
                .platform_child(&primary, None, LinuxPlatform::Arm64)
                .unwrap(),
            Some(arm_ref)
        );
        assert_eq!(
            store
                .platform_child(&secondary, Some(&target), LinuxPlatform::Amd64)
                .unwrap(),
            Some(intel_ref.clone())
        );
        assert!(store
            .platform_child(&secondary, None, LinuxPlatform::Amd64)
            .unwrap()
            .is_none());

        let file = archive::export(
            &store,
            [((target.clone(), intel_manifest.clone()), BTreeSet::new())].into(),
        )
        .unwrap();
        let loaded = archive::read(&file, store.archive_layer_limit(), &[]).unwrap();
        assert_eq!(loaded[0].manifest, intel_manifest);
        let arm = serde_json::from_value(json!({"os":"linux","architecture":"arm64"})).unwrap();
        assert!(archive::read(&file, store.archive_layer_limit(), &[arm]).is_err());
        let intel = serde_json::from_value(json!({"os":"linux","architecture":"amd64"})).unwrap();
        let images = archive::read(&file, store.archive_layer_limit(), &[intel]).unwrap();
        assert_eq!(images[0].manifest, intel_manifest);
        let path = root.join("indexes").join(suffix(&target).unwrap());
        let mut proof = fs::read(&path).unwrap();
        assert!(proof.starts_with(AMD64_INDEX_HEADER));
        proof.push(b' ');
        fs::write(path, proof).unwrap();
        assert!(store.get(&intel_ref).is_err());
    }

    #[test]
    fn disk_import_preserves_shared_layers_and_defers_compatible_packages() {
        let temp = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temp.path().canonicalize().unwrap();
        let open = || {
            Store::open(
                root.clone(),
                root.parent().unwrap(),
                None,
                false,
                &json!({"disk_image_store":true}),
            )
            .unwrap()
        };
        let store = open();
        let first = layer_import("/probe", false);
        let second = layer_import("/other", false);
        let manifests = [first.manifest.clone(), second.manifest.clone()];
        store.import(vec![first, second]).unwrap();
        // Two manifests, two configs, exactly one original layer blob.
        assert_eq!(root.join("blobs/sha256").read_dir().unwrap().count(), 5);
        for manifest in &manifests {
            let path = store.path(manifest).unwrap();
            assert_eq!(path.read_dir().unwrap().count(), 1);
            assert_eq!(store.receipt(manifest).unwrap()["layer_store_version"], 1);
            assert!(!path.join("package.cjoci").exists());
            assert!(!path.join("fallback").exists());
        }
        let size = store.stored_bytes().unwrap();
        let interrupted = store.path(&manifests[0]).unwrap().join(".tmp-interrupted");
        fs::create_dir(&interrupted).unwrap();
        fs::write(interrupted.join("partial"), b"incomplete fallback").unwrap();
        drop(store);
        let mut store = open();
        assert!(!interrupted.exists());
        assert_eq!(store.stored_bytes().unwrap(), size);
        let image = store
            .get_manifest(
                &format!("{}@{}", archive::LOCAL, manifests[0]),
                &manifests[0],
            )
            .unwrap()
            .unwrap();
        let mut info = json!({"Config":{}});
        let mut sizes = BTreeMap::new();
        store
            .add_image_metadata(&image, &mut info, Some(&mut sizes))
            .unwrap();
        assert!(info["Size"].as_u64().unwrap() > 0);
        assert_eq!(info["Size"], sizes.values().sum::<u64>());
        assert_eq!(sizes[&format!("package:{}", manifests[0])], 7);
        // save/load works before any fallback has been materialized.
        let file = archive::export(
            &store,
            [(
                (manifests[0].clone(), manifests[0].clone()),
                BTreeSet::new(),
            )]
            .into_iter()
            .collect(),
        )
        .unwrap();
        assert_eq!(
            archive::read(&file, store.archive_layer_limit(), &[])
                .unwrap()
                .len(),
            1
        );
        let (path, receipt) = store.ensure_package(&image).unwrap();
        assert_eq!(receipt["config_digest"], image.metadata.config_digest);
        let mut file = io::BufReader::new(File::open(path.join("package.cjoci")).unwrap());
        let bytes = file.get_ref().metadata().unwrap().len();
        let parsed = conjet_launch_service::oci::packed::Index::read(&mut file, bytes).unwrap();
        let mut payload = Vec::new();
        parsed.copy_file(&mut file, "probe", &mut payload).unwrap();
        assert_eq!(payload, b"payload");
        assert_eq!(store.ensure_package(&image).unwrap().0, path);
        assert!(store.stored_bytes().unwrap() > size);
        assert!(!store.path(&manifests[1]).unwrap().join("fallback").exists());
        store.installed.insert(
            image.metadata.config_digest.clone(),
            receipt["package_sha256"].as_str().unwrap().to_owned(),
        );
        assert!(store.installed(&image).unwrap());
        store.remove_cached_image(&image).unwrap();
        // Pruning one image must retain the other image's shared content.
        assert_eq!(root.join("blobs/sha256").read_dir().unwrap().count(), 3);
        let remaining = store
            .get_manifest(
                &format!("{}@{}", archive::LOCAL, manifests[1]),
                &manifests[1],
            )
            .unwrap()
            .unwrap();
        assert!(store.ensure_package(&remaining).is_ok());
    }

    #[test]
    fn disk_store_accepts_rebuilds_beyond_sixteen_and_survives_reopen() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temp.path().canonicalize().unwrap();
        let open = || {
            Store::open(
                root.clone(),
                root.parent().unwrap(),
                None,
                false,
                &json!({"disk_image_store":true}),
            )
            .unwrap()
        };
        let store = open();
        let mut tags = image::Tags::default();
        let mut manifests = Vec::new();
        for n in 0..40 {
            let import = layer_import(&format!("/rebuild-{n}"), false);
            let manifest = import.manifest.clone();
            store.import(vec![import]).unwrap();
            tags.insert(
                "rebuild",
                "latest",
                format!("{}@{manifest}", archive::LOCAL),
            )
            .unwrap();
            tags.save(&root).unwrap();
            manifests.push(manifest);
        }
        assert_eq!(root.join("images").read_dir().unwrap().count(), 40);
        // Each build has a distinct config/manifest but reuses one layer blob.
        assert_eq!(root.join("blobs/sha256").read_dir().unwrap().count(), 81);
        drop(store);
        let store = open();
        for manifest in &manifests {
            store.receipt(manifest).unwrap();
        }
        assert_eq!(
            image::Tags::load(&root).unwrap().dangling_targets().count(),
            39
        );
        // Reimporting identical content must not consume another image record.
        store
            .import(vec![layer_import("/rebuild-39", false)])
            .unwrap();
        assert_eq!(root.join("images").read_dir().unwrap().count(), 40);
    }

    #[test]
    fn invalid_diffid_does_not_publish_layer_receipt_or_blobs() {
        let temp = tempfile::tempdir().unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store = Store::open(
            root.clone(),
            root.parent().unwrap(),
            None,
            false,
            &json!({"disk_image_store":true}),
        )
        .unwrap();
        assert!(
            store
                .import(vec![layer_import("/probe", true)])
                .unwrap_err()
                .to_string()
                .contains("diff ID")
        );
        assert_eq!(root.join("images").read_dir().unwrap().count(), 0);
        assert_eq!(root.join("blobs/sha256").read_dir().unwrap().count(), 0);
    }

    #[test]
    fn hub_login_routes_credentials_and_preserves_failures() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store =
            Store::open(root.clone(), root.parent().unwrap(), None, true, &json!({})).unwrap();
        let credentials = registry_auth::Credentials::from_json(
            br#"{"username":"synthetic-user","password":"synthetic-token","serveraddress":"https://index.docker.io/v1/"}"#,
        ).unwrap();
        assert_eq!(
            store.authenticate_using(&credentials, |_| Ok(())).unwrap(),
            ""
        );
        let error = store
            .authenticate_using(&credentials, |_| Err(registry_auth::Unauthorized.into()))
            .unwrap_err();
        assert_eq!(error.0, 401);
        let error = store
            .authenticate_using(&credentials, |_| anyhow::bail!("synthetic-secret"))
            .unwrap_err();
        assert_eq!(error.0, 500);
        assert!(!error.1.contains("synthetic-secret"));
        let download = store.download(Origin::Public, Some(&credentials)).unwrap();
        assert!(download.hub.is_some());
        assert!(download.local.is_none());
        let wrong = registry_auth::Credentials::from_json(br#"{"username":"u","password":"p","serveraddress":"https://index.docker.io.evil/v1/"}"#).unwrap();
        assert!(
            store
                .authenticate_using(&wrong, |_| panic!("untrusted origin reached Hub"))
                .is_err()
        );
        assert!(store.download(Origin::Public, Some(&wrong)).is_err());
        assert!(store.inspect_distribution("alpine", Some(&wrong)).is_err());
        let mut anonymous = store.download(Origin::Public, None).unwrap();
        assert!(anonymous.public_token("library/alpine").is_err());
        drop(store);
        let disabled = Store::open(
            root.clone(),
            root.parent().unwrap(),
            None,
            false,
            &json!({}),
        )
        .unwrap();
        assert!(
            disabled
                .authenticate_using(&credentials, |_| panic!("disabled Hub exchange"))
                .is_err()
        );
        assert_eq!(
            disabled.inspect_distribution("alpine", None).unwrap_err().0,
            400
        );
    }

    #[test]
    fn tagged_pulls_distinguish_trusted_hub_and_allowlisted_loopback() {
        use std::os::unix::fs::PermissionsExt;
        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let address: SocketAddr = "127.0.0.1:41045".parse().unwrap();
        let mut store = Store::open(
            root.clone(),
            root.parent().unwrap(),
            None,
            true,
            &serde_json::json!({}),
        )
        .unwrap();
        let tagged = store
            .tagged("docker.io/library/busybox:1.36.1-musl")
            .unwrap();
        assert_eq!(tagged.name, "docker.io/library/busybox");
        assert_eq!(tagged.tag, "1.36.1-musl");
        assert!(matches!(tagged.origin, Origin::Public));
        assert!(store.tagged("127.0.0.1:41045/fixture/app").is_err());
        assert!(store.tagged("example.test/fixture/app:latest").is_err());
        store.use_owned_registry(Some(address));
        let tagged = store.tagged("127.0.0.1:41045/fixture/app").unwrap();
        assert_eq!(tagged.name, "127.0.0.1:41045/fixture/app");
        assert_eq!(tagged.tag, "latest");
        assert!(matches!(tagged.origin, Origin::Loopback(candidate) if candidate == address));
        assert!(store.tagged("127.0.0.1:41046/fixture/app:test").is_err());
        assert!(store.tagged("127.0.0.1:41045/fixture/../app").is_err());
    }

    #[test]
    fn index_identity_survives_reopen_and_rejects_changed_proof() {
        check_index_recovery(false);
    }

    #[test]
    fn nested_index_identity_survives_reopen_and_rejects_changed_proof() {
        check_index_recovery(true);
    }

    fn check_index_recovery(nested: bool) {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temp.path().canonicalize().unwrap();
        let open = || {
            Store::open(
                root.clone(),
                root.parent().unwrap(),
                None,
                true,
                &serde_json::json!({}),
            )
            .unwrap()
        };
        let store = open();
        let child = format!("sha256:{}", "b".repeat(64));
        let config = format!("sha256:{}", "c".repeat(64));
        let inner = serde_json::to_vec(&serde_json::json!({"schemaVersion":2,
            "mediaType":"application/vnd.oci.image.index.v1+json", "manifests":[{
                "mediaType":"application/vnd.oci.image.manifest.v1+json", "digest":child,"size":512,
                "platform":{"os":"linux","architecture":"arm64"}}]}))
        .unwrap();
        let index = if nested {
            serde_json::to_vec(
                &json!({"schemaVersion":2, "mediaType":IMAGE_INDEX, "manifests":[{
                "mediaType":IMAGE_INDEX, "digest":archive::digest(&inner), "size":inner.len(),
                "platform":{"os":"linux","architecture":"arm64"}}]}),
            )
            .unwrap()
        } else {
            inner.clone()
        };
        let pinned = archive::digest(&index);
        let path = store.path(&child).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(
            path.join("receipt.json"),
            serde_json::to_vec(&serde_json::json!({
                "manifest_digest":child,"config_digest":config,"layers":[],"process":{}
            }))
            .unwrap(),
        )
        .unwrap();
        let proof = root.join("indexes").join(suffix(&pinned).unwrap());
        if nested {
            fs::write(path.join(package_name(PackageEncoding::Json)), b"fixture").unwrap();
            let chain = [
                archive::IndexBlob {
                    digest: pinned.clone(),
                    bytes: index.clone(),
                },
                archive::IndexBlob {
                    digest: archive::digest(&inner),
                    bytes: inner.clone(),
                },
            ];
            assert_eq!(
                store.publish_archive_index(&child, &chain).unwrap(),
                Some(proof.clone())
            );
        } else {
            fs::write(&proof, &index).unwrap();
        }
        let reference = format!("postgres:16-alpine@{pinned}");
        let check = |store: &Store| {
            let image = store.get(&reference).unwrap().unwrap();
            assert_eq!(image.manifest, child);
            let recorded = store.get_manifest(&reference, &child).unwrap().unwrap();
            assert_eq!(recorded.metadata.reference, reference);
            let (descriptor, summaries) = store.index_descriptors(&pinned, &child).unwrap();
            assert_eq!(descriptor["digest"], pinned);
            assert_eq!(descriptor["size"], index.len());
            assert_eq!(summaries[0]["digest"], child);
            let chain = store.verified_indexes(&pinned, &child).unwrap();
            assert_eq!(chain.len(), if nested { 2 } else { 1 });
            assert_eq!(chain.last().unwrap().bytes, inner);
            assert!(store.index_descriptors(&pinned, &config).is_err());
            assert!(store.uses_manifest(&reference, &child).unwrap());
            assert!(
                store
                    .uses_manifest(&format!("127.0.0.1:9000/fixture@{child}"), &child)
                    .unwrap()
            );
            assert!(!store.uses_manifest(&reference, &config).unwrap());
            assert_eq!(
                image.metadata.reference,
                format!("docker.io/library/postgres@{pinned}")
            );
        };
        check(&store);
        drop(store);
        let store = open();
        check(&store);
        let mut changed = fs::read(&proof).unwrap();
        if nested {
            *changed.last_mut().unwrap() = b' ';
        } else {
            changed.push(b' ');
        }
        fs::write(&proof, changed).unwrap();
        assert!(store.uses_manifest(&reference, &child).is_err());
        assert!(store.get_manifest(&reference, &child).is_err());
        assert!(store.index_descriptors(&pinned, &child).is_err());
        assert!(
            store
                .get(&reference)
                .err()
                .unwrap()
                .to_string()
                .contains(if nested {
                    "lacks an available"
                } else {
                    "digest mismatch"
                })
        );
    }

    #[test]
    fn full_pull_retracts_only_new_manifest_and_blobs() {
        use std::os::unix::fs::PermissionsExt;

        let temporary = tempfile::tempdir().unwrap();
        fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let mut store = Store::open(
            root.clone(),
            root.parent().unwrap(),
            None,
            true,
            &serde_json::json!({}),
        )
        .unwrap();
        let digest = |digit: &str| format!("sha256:{}", digit.repeat(64));
        let existing = digest("a");
        let published = digest("b");
        let config = digest("c");
        let index = digest("d");
        let blob = |id: &str| root.join("blobs/sha256").join(suffix(id).unwrap());
        for id in [&existing, &published, &config, &index] {
            fs::write(blob(id), b"test blob").unwrap();
        }
        for manifest in [&existing, &published] {
            let path = store.path(manifest).unwrap();
            fs::create_dir(&path).unwrap();
            fs::write(
                path.join("receipt.json"),
                serde_json::to_vec(&serde_json::json!({
                    "manifest_digest":manifest,"config_digest":config,"layers":[],"process":{}
                }))
                .unwrap(),
            )
            .unwrap();
        }
        let proof = root.join("indexes").join(suffix(&index).unwrap());
        fs::write(&proof, b"test proof").unwrap();
        let image = |store: &Store, id: &str| {
            store
                .get_manifest(&format!("{}@{id}", archive::LOCAL), id)
                .unwrap()
                .unwrap()
        };

        store.rollback_full_pull(&image(&store, &existing)).unwrap();
        assert!(image(&store, &existing).manifest == existing);

        let mut new_image = image(&store, &published);
        new_image.fresh_manifest = true;
        new_image.fresh_index = Some(NewIndex {
            proof: proof.clone(),
            downloaded_manifest: Some(index.clone()),
        });
        store.rollback_full_pull(&new_image).unwrap();
        assert!(!store.path(&published).unwrap().exists());
        assert!(!blob(&published).exists());
        assert!(!blob(&index).exists());
        assert!(!proof.exists());
        assert!(store.path(&existing).unwrap().is_dir());
        assert!(blob(&existing).is_file() && blob(&config).is_file());
    }

    #[test]
    fn public_blob_fetch_overlaps_requests_and_discards_invalid_batches() {
        use std::sync::{Condvar, Mutex};
        let root = tempfile::tempdir().unwrap();
        let blobs: Vec<oci_stage::Descriptor> = [b"a", b"b"]
            .iter()
            .map(|body| {
                serde_json::from_value(json!({
                    "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
                    "size": 1, "digest": format!("sha256:{:x}", Sha256::digest(body))
                }))
                .unwrap()
            })
            .collect();
        let jobs: Vec<_> = blobs
            .iter()
            .map(|blob| (blob, root.path().join(&blob.digest)))
            .collect();
        let started = Mutex::new(0);
        let ready = Condvar::new();
        let result = fetch_blobs(&jobs, |blob, file| {
            let mut count = started.lock().unwrap();
            *count += 1;
            ready.notify_all();
            let (count, _) = ready
                .wait_timeout_while(count, Duration::from_secs(1), |n| *n < 2)
                .unwrap();
            ensure!(*count == 2, "requests did not overlap");
            drop(count);
            file.write_all(if blob.digest == blobs[0].digest {
                b"a"
            } else {
                b"x"
            })?;
            Ok(1)
        });
        assert_eq!(
            result.unwrap_err().to_string(),
            "registry blob digest mismatch"
        );
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
        let truncated = fetch_blobs(&jobs[..1], |_, _| Ok(1));
        assert_eq!(
            truncated.unwrap_err().to_string(),
            "registry blob size mismatch"
        );
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn registry_errors_roll_back_downloaded_objects() {
        use sha2::{Digest, Sha256};
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;
        use std::thread;

        let untouched = |root: &Path| {
            assert_eq!(root.join("blobs/sha256").read_dir().unwrap().count(), 0);
            assert_eq!(root.join("images").read_dir().unwrap().count(), 0);
        };

        for (status, body, expected) in [
            ("200 OK", "wrong", "registry blob digest mismatch"),
            ("404 Not Found", "", "registry request failed"),
        ] {
            let root = tempfile::tempdir().unwrap();
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let root_path = root.path().canonicalize().unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let config = format!("sha256:{:x}", Sha256::digest(b"right"));
            let layer = serde_json::json!({
                "mediaType":"application/vnd.oci.image.layer.v1.tar+gzip",
                "size":5,"digest":config
            });
            let manifest = serde_json::json!({
                "schemaVersion":2,
                "config":{"mediaType":"application/vnd.oci.image.config.v1+json","size":5,"digest":config},
                "layers":[layer]
            }).to_string();
            let digest = format!("sha256:{:x}", Sha256::digest(manifest.as_bytes()));
            let serve = thread::spawn(move || {
                for (status, body) in [("200 OK", manifest.as_str()), (status, body)] {
                    let (mut client, _) = listener.accept().unwrap();
                    let mut request = BufReader::new(&client);
                    let mut first = String::new();
                    request.read_line(&mut first).unwrap();
                    let resource = if body == manifest {
                        "manifests"
                    } else {
                        "blobs"
                    };
                    assert!(
                        first.starts_with(&format!("GET /v2/fixture/{resource}/")),
                        "{first}"
                    );
                    loop {
                        let mut line = String::new();
                        request.read_line(&mut line).unwrap();
                        if line == "\r\n" {
                            break;
                        }
                        assert!(!line.is_empty());
                    }
                    write!(
                        client,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            });
            let mut store = Store::open(
                root_path.clone(),
                root_path.parent().unwrap(),
                Some(address),
                false,
                &serde_json::json!({}),
            )
            .unwrap();
            let reference = format!("{address}/fixture@{digest}");
            let result = store.prepare(&reference, LinuxPlatform::Arm64, None, None);
            serve.join().unwrap();
            assert_eq!(result.err().unwrap().to_string(), expected);
            untouched(root.path());
        }
    }

    #[test]
    fn extent_mutation_keeps_the_blob_and_image_private() {
        let root = tempfile::tempdir().unwrap();
        let store = Store {
            root: root.path().to_owned(),
            session_root: root.path().to_owned(),
            registry: None,
            owned_registry: None,
            tls: None,
            public: public_registry::Pins::default(),
            anonymous: Default::default(),
            resolved_public: BTreeMap::new(),
            build_mirror: None,
            encoding: PackageEncoding::DiskV2,
            qemu_x86_64: false,
            installed: BTreeMap::new(),
            _lock: tempfile::tempfile().unwrap(),
        };
        fs::create_dir(root.path().join("images")).unwrap();
        fs::create_dir(root.path().join("indexes")).unwrap();
        fs::create_dir_all(root.path().join("blobs/sha256")).unwrap();
        let mut source = tempfile::tempfile().unwrap();
        source.write_all(b"original").unwrap();
        let digest = format!("sha256:{}", oci_stage::digest_file(&mut source, 8).unwrap());
        source.write_all(b"modified").unwrap();
        let blobs = BTreeMap::from([(
            digest.clone(),
            archive::Blob::Extent {
                file: &source,
                bytes: 0..8,
            },
        )]);

        let error = store
            .publish_blobs(&digest, blobs, oci_stage::ImageUse::Archive)
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            "Docker archive blob changed before publication"
        );
        assert_eq!(
            root.path().join("blobs/sha256").read_dir().unwrap().count(),
            0
        );
        assert_eq!(root.path().join("images").read_dir().unwrap().count(), 0);
    }
}
