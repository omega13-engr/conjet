//! Content-addressed Docker Hub reads for BuildKit, without importing images
//! into the container runtime. Only manifest-authorized blobs can be served.
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{public_registry, request};
use crate::native::oci_stage;

const METADATA: usize = 1024 * 1024;
const BLOB: usize = 1024 * 1024 * 1024;
const CACHE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const OBJECTS: usize = 8192;
const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
const DOCKER_INDEX: &str = "application/vnd.docker.distribution.manifest.list.v2+json";

pub(super) fn repository(name: &str) -> bool {
    if name.is_empty() || name.len() > 255 {
        return false;
    }
    name.split('/').all(|part| {
        let bytes = part.as_bytes();
        let mut offset = 0;
        loop {
            let start = offset;
            while offset < bytes.len()
                && (bytes[offset].is_ascii_lowercase() || bytes[offset].is_ascii_digit())
            {
                offset += 1;
            }
            if offset == start {
                return false;
            }
            if offset == bytes.len() {
                return true;
            }
            match bytes[offset] {
                b'.' => offset += 1,
                b'_' => {
                    offset += 1;
                    if bytes.get(offset) == Some(&b'_') {
                        offset += 1;
                    }
                }
                b'-' => {
                    while bytes.get(offset) == Some(&b'-') {
                        offset += 1;
                    }
                }
                _ => return false,
            }
        }
    })
}

#[derive(Clone, Copy)]
struct Descriptor {
    size: usize,
    manifest: bool,
    config: bool,
}

type Manifest = (&'static str, Vec<(String, Descriptor)>);

struct Verified {
    file: File,
    manifest: Option<Manifest>,
}

type Lookup = (String, String, bool);
type Flight = OnceLock<Result<String, String>>;

#[derive(Default)]
struct Downloads(Mutex<BTreeMap<Lookup, Arc<Flight>>>);

impl Downloads {
    // Only overlap is shared. A later request for a mutable tag must consult
    // the registry again, even when the previous result is still on disk.
    fn resolve(
        &self,
        key: Lookup,
        fetch: impl FnOnce() -> anyhow::Result<String>,
    ) -> anyhow::Result<(String, bool)> {
        let flight = self
            .0
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default()
            .clone();
        let mut shared = true;
        let result = flight.get_or_init(|| {
            shared = false;
            let result = fetch().map_err(|error| format!("{error:#}"));
            self.0.lock().unwrap().remove(&key);
            result
        });
        result
            .clone()
            .map(|digest| (digest, shared))
            .map_err(anyhow::Error::msg)
    }
}

pub(super) struct Cache {
    root: PathBuf,
    grants: Mutex<BTreeMap<(String, String), Descriptor>>,
    downloads: Downloads,
    client: public_registry::metadata::Client,
    // At most two concurrent layers and only one 8 MiB response buffer.
    // The other two pooled handles remain available for metadata.
    buffered_layer: Mutex<()>,
    pub(super) blob_download: Mutex<()>,
    usage: Mutex<Usage>,
}

#[derive(Default)]
struct Usage {
    objects: usize,
    bytes: u64,
}

// Account for both in-flight and published files. An error or a duplicate
// publication releases the entire reservation.
struct Reservation<'a> {
    usage: &'a Mutex<Usage>,
    bound: u64,
    published: Option<u64>,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        let mut usage = self.usage.lock().unwrap();
        usage.bytes -= self.bound - self.published.unwrap_or_default();
        if self.published.is_none() {
            usage.objects -= 1;
        }
    }
}

impl Cache {
    pub(super) fn new(root: PathBuf) -> anyhow::Result<Self> {
        match std::fs::DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        super::private_directory(&root, root.parent().context("missing mirror parent")?)?;
        let mut usage = Usage::default();
        for entry in root.read_dir()? {
            usage.objects += 1;
            usage.bytes = usage
                .bytes
                .checked_add(entry?.metadata()?.len())
                .context("mirror size overflow")?;
        }
        Ok(Self {
            root,
            grants: Mutex::default(),
            downloads: Downloads::default(),
            client: public_registry::metadata::Client::for_builds(),
            buffered_layer: Mutex::new(()),
            blob_download: Mutex::new(()),
            usage: Mutex::new(usage),
        })
    }

    fn layer_gate(&self, bytes: usize) -> &Mutex<()> {
        if bytes <= public_registry::metadata::BUFFERED_LIMIT {
            &self.buffered_layer
        } else {
            &self.blob_download
        }
    }

    fn acquire_layer(&self, bytes: usize) -> std::sync::MutexGuard<'_, ()> {
        let preferred = self.layer_gate(bytes);
        if bytes > public_registry::metadata::BUFFERED_LIMIT {
            if let Ok(slot) = preferred.try_lock() {
                return slot;
            }
            // A second file stream needs no body buffer. Use the idle slot
            // so a frontend can arrive while another image is downloading.
            if let Ok(spare) = self.buffered_layer.try_lock() {
                return spare;
            }
        }
        preferred.lock().unwrap()
    }

    fn reserve(&self, bound: u64) -> anyhow::Result<Reservation<'_>> {
        let mut usage = self.usage.lock().unwrap();
        ensure!(usage.objects < OBJECTS, "mirror object capacity exceeded");
        ensure!(
            bound <= CACHE_BYTES && usage.bytes <= CACHE_BYTES - bound,
            "build mirror cache capacity exceeded"
        );
        usage.objects += 1;
        usage.bytes += bound;
        Ok(Reservation {
            usage: &self.usage,
            bound,
            published: None,
        })
    }

    fn publish(
        &self,
        reference: &str,
        manifest: bool,
        descriptor: Option<Descriptor>,
        bound: usize,
        download: impl FnOnce(usize, &mut oci_stage::DigestWriter<&mut File>) -> anyhow::Result<u64>,
    ) -> anyhow::Result<(String, Option<Verified>)> {
        let mut reservation = self.reserve(bound as u64)?;
        let mut pending = tempfile::NamedTempFile::new_in(&self.root)?;
        let mut writer = oci_stage::DigestWriter::new(pending.as_file_mut());
        let size = download(bound, &mut writer)?;
        let actual = writer.finish();
        ensure!(size > 0, "empty registry object");
        ensure!(
            size <= bound as u64 && size == pending.as_file().metadata()?.len(),
            "registry object size mismatch"
        );
        ensure!(
            !request::digest(reference) || actual == reference[7..],
            "registry object digest mismatch"
        );
        if let Some(d) = descriptor {
            ensure!(size == d.size as u64, "registry descriptor size mismatch");
        }
        let path = self.root.join(&actual);
        let resolved = format!("sha256:{actual}");
        // An unchanged tag still requires a registry lookup. Verify its existing
        // file below instead of parsing and syncing a disposable duplicate.
        if manifest && path.try_exists()? {
            return Ok((resolved, None));
        }
        let manifest = manifest
            .then(|| read_manifest(pending.as_file_mut(), size, &resolved))
            .transpose()?;
        pending.as_file().sync_all()?;
        match pending.persist_noclobber(path) {
            Ok(file) => {
                reservation.published = Some(size);
                Ok((resolved, Some(Verified { file, manifest })))
            }
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                Ok((resolved, None))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn cached(
        &self,
        resolved: &str,
        manifest: bool,
        descriptor: Option<Descriptor>,
        bound: usize,
    ) -> anyhow::Result<Verified> {
        let mut file =
            oci_stage::open_bounded(&self.root, &self.root.join(&resolved[7..]), bound as u64)?;
        let size = file.metadata()?.len();
        if let Some(d) = descriptor {
            ensure!(size == d.size as u64, "cached descriptor size mismatch");
        }
        let manifest = if manifest {
            Some(read_manifest(&mut file, size, resolved)?)
        } else {
            ensure!(
                oci_stage::digest_file(&mut file, size)? == resolved[7..],
                "cached registry digest mismatch"
            );
            None
        };
        Ok(Verified { file, manifest })
    }

    pub(super) fn read(
        &self,
        repo: &str,
        reference: &str,
        manifest: bool,
    ) -> anyhow::Result<(File, &'static str, String, bool)> {
        self.read_with(repo, reference, manifest, |bound, writer| {
            let deadline = Instant::now() + Duration::from_secs(110);
            if !manifest && bound > public_registry::metadata::BUFFERED_LIMIT {
                return self
                    .client
                    .stream_layer(repo, reference, bound, deadline, writer);
            }
            let kind = if manifest { "manifests" } else { "blobs" };
            self.client
                .download(repo, kind, reference, bound, deadline, writer)
        })
    }

    fn read_with(
        &self,
        repo: &str,
        reference: &str,
        manifest: bool,
        download: impl FnOnce(usize, &mut oci_stage::DigestWriter<&mut File>) -> anyhow::Result<u64>,
    ) -> anyhow::Result<(File, &'static str, String, bool)> {
        ensure!(repository(repo), "invalid Docker Hub repository");
        let digest = request::digest(reference);
        ensure!(
            digest || (manifest && public_registry::valid_tag(reference)),
            "invalid registry reference"
        );
        let descriptor = self
            .grants
            .lock()
            .unwrap()
            .get(&(repo.to_owned(), reference.to_owned()))
            .copied();
        let bound = if manifest {
            ensure!(
                descriptor.map_or(true, |d| d.manifest),
                "object is not a manifest"
            );
            METADATA
        } else {
            let d = descriptor.context("blob is not authorized by a verified manifest")?;
            ensure!(!d.manifest, "object is not a blob");
            d.size
        };
        let exists = || digest && self.root.join(&reference[7..]).is_file();
        // Only the publisher can reuse the open file whose bytes it hashed
        // while writing. Waiters and race losers reverify the winning inode.
        let mut published = None;
        let (resolved, cached) = if exists() {
            (reference.to_owned(), true)
        } else {
            let key = (repo.to_owned(), reference.to_owned(), manifest);
            self.downloads.resolve(key, || {
                // Config JSON belongs to metadata resolution, even though the
                // distribution API exposes it through the blobs endpoint.
                let metadata =
                    manifest || descriptor.is_some_and(|d| d.config && d.size <= METADATA);
                let _layer = (!metadata).then(|| self.acquire_layer(bound));
                if exists() {
                    return Ok(reference.to_owned());
                }
                let (resolved, fresh) =
                    self.publish(reference, manifest, descriptor, bound, download)?;
                published = fresh;
                Ok(resolved)
            })?
        };
        ensure!(
            !digest || resolved == reference,
            "cached registry digest mismatch"
        );
        let Verified { mut file, manifest } = match published {
            Some(fresh) => fresh,
            None => self.cached(&resolved, manifest, descriptor, bound)?,
        };
        let content_type = if let Some((kind, descriptors)) = manifest {
            let mut grants = self.grants.lock().unwrap();
            ensure!(
                grants.len().saturating_add(
                    descriptors
                        .iter()
                        .filter(|(hash, _)| !grants.contains_key(&(repo.to_owned(), hash.clone())))
                        .count()
                ) <= OBJECTS,
                "mirror descriptor capacity exceeded"
            );
            for (hash, descriptor) in descriptors {
                grants.insert((repo.to_owned(), hash), descriptor);
            }
            kind
        } else {
            "application/octet-stream"
        };
        file.rewind()?;
        Ok((file, content_type, resolved, cached))
    }
}

fn read_manifest(file: &mut File, size: u64, resolved: &str) -> anyhow::Result<Manifest> {
    ensure!(size <= METADATA as u64, "manifest exceeds metadata limit");
    file.rewind()?;
    let mut body = Vec::with_capacity(size as usize + 1);
    file.take(size + 1).read_to_end(&mut body)?;
    ensure!(
        body.len() as u64 == size && format!("sha256:{:x}", Sha256::digest(&body)) == resolved,
        "cached registry digest mismatch"
    );
    metadata(&body)
}

fn metadata(body: &[u8]) -> anyhow::Result<Manifest> {
    let v: Value = serde_json::from_slice(body)?;
    ensure!(v["schemaVersion"] == 2, "unsupported manifest schema");
    let (kind, manifest) = match v["mediaType"].as_str() {
        Some(OCI_INDEX) => (OCI_INDEX, true),
        Some(DOCKER_INDEX) => (DOCKER_INDEX, true),
        Some(OCI_MANIFEST) => (OCI_MANIFEST, false),
        Some(DOCKER_MANIFEST) => (DOCKER_MANIFEST, false),
        _ => anyhow::bail!("unsupported manifest media type"),
    };
    let children = if manifest {
        v["manifests"]
            .as_array()
            .context("missing index descriptors")?
    } else {
        v["layers"].as_array().context("missing layers")?
    };
    let config = (!manifest).then(|| &v["config"]);
    let count = children.len() + usize::from(config.is_some());
    ensure!(count > 0 && count <= 1024, "invalid descriptor count");
    let mut result = Vec::with_capacity(count);
    for (position, entry) in children.iter().chain(config).enumerate() {
        let hash = entry["digest"]
            .as_str()
            .filter(|s| request::digest(s))
            .context("invalid descriptor digest")?;
        let size = entry["size"]
            .as_u64()
            .filter(|s| *s > 0 && *s <= if manifest { METADATA } else { BLOB } as u64)
            .context("invalid descriptor size")? as usize;
        result.push((
            hash.to_owned(),
            Descriptor {
                size,
                manifest,
                config: !manifest && position + 1 == count,
            },
        ));
    }
    Ok((kind, result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn publisher_returns_complete_verified_bytes_and_rechecks_existing_tag_content() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().canonicalize().unwrap().join("mirror")).unwrap();
        let repo = "library/test";
        let blob = b"fixture layer";
        let hash = format!("sha256:{:x}", Sha256::digest(blob));
        let document = serde_json::to_vec(&serde_json::json!({
            "schemaVersion":2, "mediaType":DOCKER_MANIFEST,
            "config":{"digest":format!("sha256:{:x}", Sha256::digest(b"{}")),"size":2},
            "layers":[{"digest":hash,"size":blob.len()}]
        }))
        .unwrap();
        let identity = format!("sha256:{:x}", Sha256::digest(&document));
        let tag = || {
            cache.read_with(repo, "latest", true, |bound, writer| {
                assert_eq!(bound, METADATA);
                writer.write_all(&document)?;
                Ok(document.len() as u64)
            })
        };
        for _ in 0..2 {
            let (mut file, kind, digest, cached) = tag().unwrap();
            assert!(!cached);
            assert_eq!(kind, DOCKER_MANIFEST);
            assert_eq!(digest, identity);
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, document);
            assert_eq!(cache.usage.lock().unwrap().objects, 1);
        }
        // The layer grant is active, but a corrupt fetch must never be published.
        let rejected = cache
            .read_with(repo, &hash, false, |_, writer| {
                let mut corrupted = *blob;
                corrupted[0] ^= 1;
                writer.write_all(&corrupted)?;
                Ok(blob.len() as u64)
            })
            .unwrap_err();
        assert_eq!(rejected.to_string(), "registry object digest mismatch");
        assert_eq!(cache.root.read_dir().unwrap().count(), 1);
        let (mut file, _, digest, cached) = cache
            .read_with(repo, &hash, false, |bound, writer| {
                assert_eq!(bound, blob.len());
                writer.write_all(blob)?;
                Ok(blob.len() as u64)
            })
            .unwrap();
        assert_eq!(digest, hash);
        assert!(!cached);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, blob);
        assert_eq!(cache.usage.lock().unwrap().objects, 2);
        std::fs::write(cache.root.join(&identity[7..]), vec![0; document.len()]).unwrap();
        assert_eq!(
            tag().unwrap_err().to_string(),
            "cached registry digest mismatch"
        );
    }

    #[test]
    fn losing_publication_rechecks_the_winning_file_and_drops_the_reservation() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().canonicalize().unwrap().join("mirror")).unwrap();
        let repo = "library/test";
        let blob = b"good";
        let hash = format!("sha256:{:x}", Sha256::digest(blob));
        cache.grants.lock().unwrap().insert(
            (repo.into(), hash.clone()),
            Descriptor {
                size: blob.len(),
                manifest: false,
                config: false,
            },
        );
        let result = cache.read_with(repo, &hash, false, |_, writer| {
            writer.write_all(blob)?;
            std::fs::write(cache.root.join(&hash[7..]), b"oops")?;
            Ok(blob.len() as u64)
        });
        assert_eq!(
            result.unwrap_err().to_string(),
            "cached registry digest mismatch"
        );
        assert_eq!(cache.usage.lock().unwrap().objects, 0);
        assert_eq!(cache.root.read_dir().unwrap().count(), 1);
    }

    #[test]
    fn simultaneous_tags_share_only_the_active_lookup() {
        let downloads = Downloads::default();
        let key = ("library/test".to_owned(), "latest".to_owned(), true);
        std::thread::scope(|threads| {
            let (started, wait) = std::sync::mpsc::channel();
            let (release, ready) = std::sync::mpsc::channel();
            let group = &downloads;
            let first_key = key.clone();
            let first = threads.spawn(move || {
                group.resolve(first_key, || {
                    started.send(()).unwrap();
                    ready.recv_timeout(Duration::from_secs(2)).unwrap();
                    Ok("first".into())
                })
            });
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            let next_key = key.clone();
            let second =
                threads.spawn(move || group.resolve(next_key, || panic!("duplicate download")));
            let limit = Instant::now() + Duration::from_secs(1);
            while Arc::strong_count(&downloads.0.lock().unwrap()[&key]) < 3 {
                assert!(Instant::now() < limit);
                std::thread::yield_now();
            }
            let other = ("library/other".to_owned(), "latest".to_owned(), true);
            assert_eq!(
                downloads.resolve(other, || Ok("other".into())).unwrap().0,
                "other"
            );
            release.send(()).unwrap();
            assert_eq!(first.join().unwrap().unwrap(), ("first".to_owned(), false));
            assert_eq!(second.join().unwrap().unwrap(), ("first".to_owned(), true));
        });
        assert!(downloads
            .resolve(key.clone(), || anyhow::bail!("offline"))
            .is_err());
        assert_eq!(
            downloads.resolve(key, || Ok("new".into())).unwrap().0,
            "new"
        );
        assert!(downloads.0.lock().unwrap().is_empty());
    }

    #[test]
    fn streaming_and_buffered_layers_overlap_without_doubling_buffer_capacity() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().canonicalize().unwrap().join("mirror")).unwrap();
        let limit = public_registry::metadata::BUFFERED_LIMIT;
        let _stream = cache.layer_gate(limit + 1).lock().unwrap();
        let _buffered = cache.layer_gate(limit).try_lock().unwrap();
        assert!(cache.layer_gate(1).try_lock().is_err());
        assert!(cache.layer_gate(BLOB).try_lock().is_err());
    }

    #[test]
    fn two_streamed_layers_can_share_the_existing_two_slots() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().canonicalize().unwrap().join("mirror")).unwrap();
        let _base = cache.acquire_layer(BLOB);
        let frontend = cache.acquire_layer(public_registry::metadata::BUFFERED_LIMIT + 1);
        assert!(cache.layer_gate(1).try_lock().is_err());
        assert!(cache.layer_gate(BLOB).try_lock().is_err());
        drop(frontend);
        assert!(cache.layer_gate(1).try_lock().is_ok());
        assert!(cache.layer_gate(BLOB).try_lock().is_err());
    }

    #[test]
    fn concurrent_downloads_reserve_capacity_and_release_unused_bytes() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().canonicalize().unwrap().join("mirror")).unwrap();
        let mut layer = cache.reserve(CACHE_BYTES - 10).unwrap();
        assert!(cache.reserve(11).is_err());
        let metadata = cache.reserve(10).unwrap();
        assert!(cache.reserve(1).is_err());
        drop(metadata);
        layer.published = Some(9);
        drop(layer);
        assert_eq!(cache.usage.lock().unwrap().objects, 1);
        assert!(cache.reserve(CACHE_BYTES - 8).is_err());
        assert!(cache.reserve(CACHE_BYTES - 9).is_ok());
    }

    #[test]
    fn cached_blobs_require_a_manifest_grant_and_matching_content() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::new(root.path().canonicalize().unwrap().join("mirror")).unwrap();
        let blob = b"verified blob";
        let blob_hash = format!("sha256:{:x}", Sha256::digest(blob));
        std::fs::write(cache.root.join(&blob_hash[7..]), blob).unwrap();
        assert!(cache.read("library/test", &blob_hash, false).is_err());
        let manifest = serde_json::to_vec(&serde_json::json!({
            "schemaVersion":2,"mediaType":OCI_MANIFEST,
            "config":{"digest":blob_hash,"size":blob.len()},"layers":[]
        }))
        .unwrap();
        let hash = format!("sha256:{:x}", Sha256::digest(&manifest));
        std::fs::write(cache.root.join(&hash[7..]), &manifest).unwrap();
        // Cached metadata remains readable even while both download lanes are occupied.
        let _layer = cache.blob_download.lock().unwrap();
        let _buffered = cache.buffered_layer.lock().unwrap();
        let _manifest = cache.downloads.0.lock().unwrap();
        let (_, kind, identity, cached) = cache.read("library/test", &hash, true).unwrap();
        assert_eq!(kind, OCI_MANIFEST);
        assert_eq!(identity, hash);
        assert!(cached);
        assert!(cache.read("library/other", &blob_hash, false).is_err());
        assert!(cache.read("library/test", &blob_hash, false).is_ok());
        std::fs::write(cache.root.join(&blob_hash[7..]), b"corrupt blob!").unwrap();
        assert!(cache.read("library/test", &blob_hash, false).is_err());
    }

    #[test]
    fn repositories_cannot_change_the_registry_origin_or_query() {
        for name in ["docker/dockerfile", "library/node", "org/nested/image"] {
            assert!(repository(name));
        }
        for name in [
            "",
            "../alpine",
            "library//node",
            "https://evil/x",
            "org/x?scope=y",
            "org/x%2fy",
            "UPPER/x",
            "a..b/c",
            "a___b/c",
            "a.-b/c",
        ] {
            assert!(!repository(name));
        }
    }
    #[test]
    fn descriptors_bound_blob_downloads_and_preserve_index_identity() {
        let hash = format!("sha256:{:x}", Sha256::digest(b"blob"));
        let mut value = serde_json::json!({"schemaVersion":2,"mediaType":OCI_INDEX,
            "manifests":[{"digest":hash,"size":100}]});
        let (kind, d) = metadata(&serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(kind, OCI_INDEX);
        assert!(d[0].1.manifest);
        assert_eq!(d[0].1.size, 100);
        value["manifests"][0]["size"] = (METADATA + 1).into();
        assert!(metadata(&serde_json::to_vec(&value).unwrap()).is_err());
    }
}
