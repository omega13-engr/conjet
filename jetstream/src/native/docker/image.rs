use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, ensure};
use base64::Engine;
use clap::Args;
use conjet_launch_service::handshake::{hex, random, unhex};
use conjet_launch_service::oci::{PackageEncoding, Root, packed};
use conjet_launch_service::wire::Kind;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::archive::ImageTimestamp;
use super::image_time::from_system_time;
use super::{CHUNK, Rejected, admission_lock, client, private_directory};

pub(super) fn id_prefix(reference: &str) -> Option<&str> {
    let digest = reference.strip_prefix("sha256:").unwrap_or(reference);
    ((4..=64).contains(&digest.len())
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then_some(digest)
}

const MAX_TAGS: usize = 64;
const MAX_TAG_SNAPSHOT: usize = 144 * 1024;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Tags {
    names: BTreeMap<String, Tag>,
    dangling: BTreeMap<String, ImageTimestamp>,
    #[serde(default)]
    digests: BTreeMap<String, DigestRecord>,
    #[serde(default)]
    managed_manifests: BTreeSet<String>,
    #[serde(default)]
    pull_origins: BTreeMap<String, BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    retired: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    parents: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    removed_platforms: BTreeMap<String, RemovedPlatform>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct RemovedPlatform {
    pub(super) media_type: String,
    pub(super) size: usize,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Tag {
    target: String,
    recorded_by: ImageTimestamp,
    // A tag that selects a secondary leaf still belongs to the exact
    // registry index observed on that pull. A digest reference never follows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_index: Option<String>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct DigestRecord {
    pub(super) manifest: String,
    pub(super) created: ImageTimestamp,
    #[serde(default, skip_serializing)]
    verified_pull: bool,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum SavedTags {
    Current(Tags),
    Legacy(BTreeMap<String, String>),
}

impl Tags {
    pub(super) fn load(root: &Path) -> anyhow::Result<Self> {
        let path = root.join("tags.json");
        let metadata = match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            result => result?,
        };
        let bytes = super::super::oci_stage::read_bounded(root, &path, MAX_TAG_SNAPSHOT)?;
        let Self {
            names: entries,
            dangling,
            digests,
            mut managed_manifests,
            pull_origins,
            retired,
            parents,
            removed_platforms,
        } = match serde_json::from_slice(&bytes)? {
            SavedTags::Current(tags) => tags,
            SavedTags::Legacy(names) => {
                // The legacy snapshot records when the names were already
                // present. Their individual creation times are unavailable.
                let recorded_by = from_system_time(metadata.modified()?);
                Self {
                    names: names
                        .into_iter()
                        .map(|(name, target)| {
                            (
                                name,
                                Tag {
                                    target,
                                    recorded_by,
                                    source_index: None,
                                },
                            )
                        })
                        .collect(),
                    ..Self::default()
                }
            }
        };
        let mut tags = Self::default();
        for (name, record) in entries {
            let (repository, tag) = name.rsplit_once(':').context("invalid saved image tag")?;
            let (source, digest) = record
                .target
                .rsplit_once('@')
                .context("invalid saved tag target")?;
            ensure!(
                !source.is_empty()
                    && source.len() <= 512
                    && super::request::digest(digest)
                    && record
                        .source_index
                        .as_deref()
                        .map_or(true, super::request::digest)
                    && record.recorded_by.1 < 1_000_000_000,
                "invalid saved tag target"
            );
            ensure!(
                Self::key(&name).as_ref() == name,
                "noncanonical saved image tag"
            );
            tags.insert_record(repository, tag, record)
                .map_err(|error| anyhow::anyhow!(error.1))?;
        }
        // The serialized snapshot bound above limits metadata allocation.
        // Persistent image identities must not inherit a tiny fixture count cap.
        for (digest, time) in &dangling {
            ensure!(
                super::request::digest(digest) && time.1 < 1_000_000_000,
                "invalid dangling image record"
            );
        }
        tags.dangling = dangling;
        ensure!(
            pull_origins.values().map(BTreeSet::len).sum::<usize>() <= MAX_TAGS,
            "too many saved pull origins"
        );
        for (manifest, repositories) in &pull_origins {
            ensure!(
                super::request::digest(manifest)
                    && repositories.iter().all(|name| name.len() <= 512
                        && name
                            .split_once('/')
                            .is_some_and(|(host, path)| !host.is_empty()
                                && !path.is_empty()
                                && name.bytes().all(|byte| byte.is_ascii_lowercase()
                                    || byte.is_ascii_digit()
                                    || b"./_-:[]".contains(&byte)))),
                "invalid saved pull origin"
            );
        }
        tags.pull_origins = pull_origins;
        ensure!(
            digests.len() <= MAX_TAGS,
            "too many registry digest records"
        );
        for (name, record) in &digests {
            ensure!(
                name.rsplit_once('@').is_some_and(|(repository, digest)| {
                    repository.len() <= 512
                        && !repository.contains('@')
                        && repository.split_once('/').is_some_and(|(host, path)| {
                            !host.is_empty()
                                && !path.is_empty()
                                && repository != super::archive::LOCAL
                        })
                        && super::request::digest(digest)
                }) && super::request::digest(&record.manifest)
                    && record.created.1 < 1_000_000_000,
                "invalid saved registry digest record"
            );
            managed_manifests.insert(record.manifest.clone());
            if record.verified_pull {
                tags.record_pull_origin(&record.manifest, name);
            }
        }
        ensure!(
            managed_manifests
                .iter()
                .all(|digest| super::request::digest(digest)),
            "invalid registry-managed manifest set"
        );
        tags.digests = digests;
        tags.managed_manifests = managed_manifests;
        ensure!(
            retired.iter().all(|(target, manifest)| {
                super::request::digest(target) && super::request::digest(manifest)
            }),
            "invalid retired image targets"
        );
        tags.retired = retired;
        ensure!(
            parents.iter().all(|(child, parent)| {
                child != parent && super::request::digest(child) && super::request::digest(parent)
            }),
            "invalid saved image parents"
        );
        tags.parents = parents;
        ensure!(
            removed_platforms.iter().all(|(target, platform)| {
                super::request::digest(target)
                    && (1..=super::super::oci_stage::METADATA_LIMIT).contains(&platform.size)
                    && matches!(
                        platform.media_type.as_str(),
                        super::public_registry::IMAGE_MANIFEST
                            | super::public_registry::DOCKER_MANIFEST
                    )
            }),
            "invalid removed image platforms"
        );
        tags.removed_platforms = removed_platforms;
        Ok(tags)
    }

    pub(super) fn save(&self, root: &Path) -> anyhow::Result<()> {
        use std::io::Write;
        let bytes = serde_json::to_vec(self)?;
        ensure!(
            bytes.len() <= MAX_TAG_SNAPSHOT,
            "saved image tags exceed metadata bound"
        );
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(root.join("tags.json"))?;
        std::fs::File::open(root)?.sync_all()?;
        Ok(())
    }

    pub(super) fn insert(
        &mut self,
        repository: &str,
        tag: &str,
        target: String,
    ) -> Result<(), Rejected> {
        self.insert_pull(repository, tag, target, None)
    }

    pub(super) fn insert_pull(
        &mut self,
        repository: &str,
        tag: &str,
        target: String,
        source_index: Option<String>,
    ) -> Result<(), Rejected> {
        self.insert_record(
            repository,
            tag,
            Tag {
                target,
                recorded_by: from_system_time(SystemTime::now()),
                source_index,
            },
        )
    }

    pub(super) fn check_tag(&self, repository: &str, tag: &str) -> Result<String, Rejected> {
        let tag = if tag.is_empty() { "latest" } else { tag };
        let repository = Self::familiar(repository);
        let repository_path = match repository.split_once('/') {
            Some((authority, path))
                if authority
                    .parse::<std::net::SocketAddr>()
                    .is_ok_and(|address| address.ip().is_loopback() && address.port() > 0)
                    || (authority.contains(':')
                        && super::registry_tls::valid_authority(authority)) =>
            {
                path
            }
            _ => repository,
        };
        let valid_repository = !repository_path.is_empty()
            && repository.len() <= 200
            && repository != "sha256"
            && repository_path.split('/').all(|part| {
                part.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
                    && part.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)
                    })
            });
        let valid_tag = super::public_registry::valid_tag(tag);
        if !valid_repository || !valid_tag {
            return Err(Rejected::bad("invalid local Docker image tag"));
        }
        let name = format!("{repository}:{tag}");
        if self.names.len() >= MAX_TAGS && !self.names.contains_key(&name) {
            return Err(Rejected(409, "native image tag capacity exceeded".into()));
        }
        Ok(name)
    }

    fn insert_record(&mut self, repository: &str, tag: &str, record: Tag) -> Result<(), Rejected> {
        let name = self.check_tag(repository, tag)?;
        if self.names.get(&name).is_some_and(|existing| {
            existing.target == record.target && existing.source_index == record.source_index
        }) {
            return Ok(());
        }
        if let Some((_, digest)) = record.target.rsplit_once('@') {
            self.retired.remove(digest);
            if Self::local_digest(&record.target).is_some() {
                self.dangling.remove(digest);
            }
        }
        let recorded_by = record.recorded_by;
        if let Some(previous) = self.names.insert(name, record) {
            self.record_dangling(&previous.target, recorded_by);
        }
        Ok(())
    }

    pub(super) fn familiar(reference: &str) -> &str {
        let name = reference
            .strip_prefix("docker.io/")
            .or_else(|| reference.strip_prefix("index.docker.io/"))
            .unwrap_or(reference);
        name.strip_prefix("library/").unwrap_or(name)
    }

    pub(super) fn key(reference: &str) -> std::borrow::Cow<'_, str> {
        if reference.contains('@') {
            return reference.into();
        }
        let reference = Self::familiar(reference);
        let last = reference.rsplit('/').next().expect("reference component");
        if last.contains(':') {
            reference.into()
        } else {
            format!("{reference}:latest").into()
        }
    }

    pub(super) fn resolve<'a>(&'a self, reference: &'a str) -> &'a str {
        if self.names.is_empty() {
            return reference;
        }
        self.names
            .get(Self::key(reference).as_ref())
            .map_or(reference, |tag| tag.target.as_str())
    }

    pub(super) fn source_index(&self, reference: &str) -> Option<&str> {
        self.names
            .get(Self::key(reference).as_ref())?
            .source_index
            .as_deref()
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.names
            .iter()
            .map(|(name, tag)| (name.as_str(), tag.target.as_str()))
    }

    pub(super) fn names_for<'a>(&'a self, reference: &'a str) -> impl Iterator<Item = &'a str> {
        self.names
            .iter()
            .filter_map(move |(name, tag)| (tag.target == reference).then_some(name.as_str()))
    }

    pub(super) fn names_for_digest<'a>(&'a self, digest: &'a str) -> impl Iterator<Item = &'a str> {
        self.entries().filter_map(move |(name, target)| {
            target
                .rsplit_once('@')
                .is_some_and(|(_, target)| target == digest)
                .then_some(name)
        })
    }

    pub(super) fn recorded_by(&self, name: &str) -> Option<ImageTimestamp> {
        self.names.get(name).map(|tag| tag.recorded_by)
    }

    pub(super) fn record_digest(&mut self, name: &str, manifest: &str) -> Result<bool, Rejected> {
        if let Some(existing) = self.digests.get(name) {
            if existing.manifest != manifest {
                return Err(Rejected(
                    409,
                    "registry digest resolves to a different manifest".into(),
                ));
            }
            return Ok(false);
        }
        if self.digests.len() >= MAX_TAGS {
            return Err(Rejected(
                409,
                "native registry digest capacity exceeded".into(),
            ));
        }
        self.digests.insert(
            name.to_owned(),
            DigestRecord {
                manifest: manifest.to_owned(),
                created: from_system_time(SystemTime::now()),
                verified_pull: false,
            },
        );
        self.managed_manifests.insert(manifest.to_owned());
        if let Some((_, target)) = name.rsplit_once('@') {
            self.retired.remove(target);
        }
        Ok(true)
    }

    pub(super) fn record_pull_origin(&mut self, manifest: &str, reference: &str) -> bool {
        let Some((repository, _)) = reference.rsplit_once('@') else {
            return false;
        };
        let Some((authority, path)) = repository.split_once('/') else {
            return false;
        };
        // Containerd distribution metadata uses the registry hostname.
        let host = authority
            .rsplit_once(':')
            .filter(|(_, port)| port.parse::<u16>().is_ok())
            .map_or(authority, |(host, _)| host);
        if self.pull_origins.values().map(BTreeSet::len).sum::<usize>() >= MAX_TAGS {
            return false;
        }
        self.pull_origins
            .entry(manifest.to_owned())
            .or_default()
            .insert(format!("{host}/{path}"))
    }

    pub(super) fn pull_origins(&self, manifest: &str) -> impl Iterator<Item = &str> {
        self.pull_origins
            .get(manifest)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    pub(super) fn digest_record(&self, name: &str) -> Option<&DigestRecord> {
        self.digests.get(name)
    }

    pub(super) fn digest_records<'a>(
        &'a self,
        manifest: &'a str,
    ) -> impl Iterator<Item = (&'a str, &'a DigestRecord)> {
        self.digests.iter().filter_map(move |(name, record)| {
            (record.manifest == manifest).then_some((name.as_str(), record))
        })
    }

    pub(super) fn digest_references(&self) -> impl Iterator<Item = &str> {
        self.digests.keys().map(String::as_str)
    }

    pub(super) fn remove_digest(&mut self, name: &str) {
        if self.digests.remove(name).is_some() {
            let (_, target) = name.rsplit_once('@').expect("qualified image digest");
            for tag in self.names.values_mut().filter(|tag| tag.target == name) {
                // The tag still owns the image target. Preserve the tag and
                // its timestamp when the registry name stops owning it.
                tag.target = format!("{}@{target}", super::archive::LOCAL);
            }
        }
    }

    pub(super) fn manages_digest_names(&self, manifest: &str) -> bool {
        self.managed_manifests.contains(manifest)
    }

    pub(super) fn remove_manifest_digests(&mut self, manifest: &str) {
        self.digests.retain(|_, entry| entry.manifest != manifest);
    }

    pub(super) fn record_untagged(&mut self, target: &str) {
        if let Some(digest) = Self::local_digest(target) {
            self.retired.remove(digest);
        }
        self.record_dangling(target, from_system_time(SystemTime::now()));
    }

    pub(super) fn remove_untagged(&mut self, target: &str) {
        self.dangling.remove(target);
    }

    pub(super) fn dangling_targets(&self) -> impl Iterator<Item = &str> {
        self.dangling.keys().map(String::as_str)
    }

    pub(super) fn dangling_since(&self, manifest: &str) -> Option<ImageTimestamp> {
        self.dangling.get(manifest).copied()
    }

    pub(super) fn record_parent(&mut self, child: &str, parent: &str) {
        self.parents.insert(child.to_owned(), parent.to_owned());
    }

    pub(super) fn parent(&self, target: &str) -> Option<&str> {
        self.parents.get(target).map(String::as_str)
    }

    pub(super) fn removed_platform(&self, manifest: &str) -> Option<&RemovedPlatform> {
        self.removed_platforms.get(manifest)
    }

    pub(super) fn has_removed_platforms(&self) -> bool {
        !self.removed_platforms.is_empty()
    }

    pub(super) fn removed_platforms(&self) -> impl Iterator<Item = &str> {
        self.removed_platforms.keys().map(String::as_str)
    }

    pub(super) fn mark_platform_removed(
        &mut self,
        manifest: &str,
        platform: RemovedPlatform,
    ) -> Result<(), Rejected> {
        if self.removed_platforms.len() >= MAX_TAG_SNAPSHOT / 64
            && !self.removed_platforms.contains_key(manifest)
        {
            return Err(Rejected(
                409,
                "removed image platform metadata exceeds capacity".into(),
            ));
        }
        self.removed_platforms.insert(manifest.to_owned(), platform);
        Ok(())
    }

    pub(super) fn restore_platform(&mut self, manifest: &str) -> bool {
        self.removed_platforms.remove(manifest).is_some()
    }

    pub(super) fn retire(&mut self, target: &str, manifest: &str) {
        self.dangling.remove(target);
        self.retired.insert(target.to_owned(), manifest.to_owned());
    }

    pub(super) fn retired(&self, target: &str) -> Option<&str> {
        self.retired.get(target).map(String::as_str)
    }

    pub(super) fn retired_targets(&self) -> impl Iterator<Item = (&str, &str)> {
        self.retired
            .iter()
            .map(|(target, manifest)| (target.as_str(), manifest.as_str()))
    }

    pub(super) fn is_retained_leaf(&self, digest: &str) -> bool {
        self.retired.values().any(|leaf| leaf == digest)
    }

    pub(super) fn forget_retired(&mut self, target: &str) {
        self.retired.remove(target);
    }

    pub(super) fn retain_stored_manifests(&mut self, root: &Path) {
        let present = |digest: &str| {
            digest
                .strip_prefix("sha256:")
                .is_some_and(|suffix| root.join("images").join(suffix).is_dir())
        };
        let present_or_removed =
            |digest: &str| present(digest) || self.removed_platforms.contains_key(digest);
        self.dangling.retain(|digest, _| {
            present_or_removed(digest)
                || super::registry::index_child(root, digest)
                    .ok()
                    .flatten()
                    .is_some_and(|selected| present_or_removed(&selected))
        });
        self.digests
            .retain(|_, record| present_or_removed(&record.manifest));
        self.managed_manifests
            .retain(|digest| present_or_removed(digest));
        self.pull_origins
            .retain(|digest, _| present_or_removed(digest));
        self.retired.retain(|_, manifest| present(manifest));
        self.parents.retain(|child, _| present(child));
        if self.removed_platforms.is_empty() {
            return;
        }
        let mut owned = BTreeSet::new();
        for target in self
            .names
            .values()
            .filter_map(|tag| tag.target.rsplit_once('@').map(|(_, target)| target))
            .chain(self.dangling.keys().map(String::as_str))
        {
            owned.insert(target.to_owned());
            if let Ok(Some(selected)) = super::registry::index_child(root, target) {
                owned.insert(selected);
            }
        }
        self.removed_platforms.retain(|digest, _| {
            present(digest)
                || owned.contains(digest)
                || self
                    .digests
                    .values()
                    .any(|record| &record.manifest == digest)
        });
    }

    pub(super) fn local_digest(target: &str) -> Option<&str> {
        let (repository, digest) = target.rsplit_once('@')?;
        (repository == super::archive::LOCAL).then_some(digest)
    }

    fn record_dangling(&mut self, target: &str, recorded_by: ImageTimestamp) {
        if let Some(digest) =
            Self::local_digest(target).filter(|_| !self.references_manifest(target))
        {
            self.dangling
                .entry(digest.to_owned())
                .or_insert(recorded_by);
        }
    }

    pub(super) fn remove(&mut self, reference: &str) -> Option<String> {
        let key = Self::key(reference);
        let previous = self.names.remove(key.as_ref())?;
        self.record_dangling(&previous.target, from_system_time(SystemTime::now()));
        Some(key.into_owned())
    }

    pub(super) fn references_manifest(&self, reference: &str) -> bool {
        let digest = reference.rsplit_once('@').map(|(_, digest)| digest);
        self.names.values().any(|target| {
            target
                .target
                .rsplit_once('@')
                .is_some_and(|(_, target)| Some(target) == digest)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn larger_image_writes_fit_the_authenticated_frame_and_preserve_all_bytes() {
        use conjet_launch_service::wire::{Frame, IMAGE_CHUNK_BYTES, MAX_PAYLOAD};
        let bytes: Vec<_> = (0..IMAGE_CHUNK_BYTES)
            .map(|index| (index % 256) as u8)
            .collect();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let request = json!({"boot_id":"a".repeat(32), "budget_ms":u64::MAX,
            "operation":{"action":"write", "transfer":"b".repeat(32), "offset":u64::MAX, "data":encoded}});
        assert!(serde_json::to_vec(&request).unwrap().len() <= MAX_PAYLOAD);
        let mut frame = Vec::new();
        Frame::write(&mut frame, Kind::Image, [1; 16], &request).unwrap();
        let decoded: Value = Frame::read(frame.as_slice())
            .unwrap()
            .expect(Kind::Image, [1; 16])
            .unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(decoded["operation"]["data"].as_str().unwrap())
                .unwrap(),
            bytes
        );
        assert!(IMAGE_CHUNK_BYTES > CHUNK);
    }

    #[test]
    fn removed_platform_survives_reopen_until_its_target_is_deleted() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let manifest = format!("sha256:{}", "a".repeat(64));
        let reference = format!("{}@{manifest}", super::super::archive::LOCAL);
        let mut tags = Tags::default();
        tags.insert("fixture", "local", reference).unwrap();
        tags.mark_platform_removed(
            &manifest,
            RemovedPlatform {
                media_type: super::super::public_registry::IMAGE_MANIFEST.to_owned(),
                size: 128,
            },
        )
        .unwrap();
        tags.retain_stored_manifests(&root);
        tags.save(&root).unwrap();

        let mut tags = Tags::load(&root).unwrap();
        assert_eq!(tags.removed_platform(&manifest).unwrap().size, 128);
        tags.remove("fixture:local").unwrap();
        tags.retain_stored_manifests(&root);
        assert!(tags.removed_platform(&manifest).is_some());
        tags.remove_untagged(&manifest);
        tags.retain_stored_manifests(&root);
        assert!(!tags.has_removed_platforms());
    }

    #[test]
    fn committed_parent_survives_reopen_and_is_pruned_with_the_child_record() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let child = format!("sha256:{}", "a".repeat(64));
        let parent = format!("sha256:{}", "b".repeat(64));
        let child_data = root.join("images").join(&child["sha256:".len()..]);
        std::fs::create_dir_all(&child_data).unwrap();
        let mut tags = Tags::default();
        tags.record_parent(&child, &parent);
        tags.save(&root).unwrap();

        let mut restored = Tags::load(&root).unwrap();
        restored.retain_stored_manifests(&root);
        assert_eq!(restored.parent(&child), Some(parent.as_str()));
        std::fs::remove_dir(child_data).unwrap();
        restored.retain_stored_manifests(&root);
        assert!(restored.parent(&child).is_none());
    }

    #[test]
    fn removing_registry_digest_preserves_the_index_target_of_other_tags() {
        let index = format!("sha256:{}", "a".repeat(64));
        let leaf = format!("sha256:{}", "b".repeat(64));
        let registry = format!("registry.example/team/image@{index}");
        let mut tags = Tags::default();
        assert!(tags.record_digest(&registry, &leaf).unwrap());
        tags.insert("keeper", "local", registry.clone()).unwrap();
        let recorded_by = tags.recorded_by("keeper:local");

        tags.remove_digest(&registry);

        assert!(tags.digest_record(&registry).is_none());
        assert_eq!(
            tags.resolve("keeper:local"),
            format!("{}@{index}", super::super::archive::LOCAL)
        );
        assert_eq!(tags.recorded_by("keeper:local"), recorded_by);
        assert!(tags.manages_digest_names(&leaf));
    }

    #[test]
    fn retired_index_keeps_its_leaf_identity_and_can_be_published_again() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let target = format!("sha256:{}", "a".repeat(64));
        let manifest = format!("sha256:{}", "b".repeat(64));
        let reference = format!("{}@{target}", super::super::archive::LOCAL);
        let mut tags = Tags::default();
        tags.record_untagged(&reference);
        tags.retire(&target, &manifest);
        assert!(tags.dangling_since(&target).is_none());
        tags.save(&root).unwrap();

        let mut restored = Tags::load(&root).unwrap();
        assert_eq!(restored.retired(&target), Some(manifest.as_str()));
        assert!(restored.is_retained_leaf(&manifest));
        restored.insert("local", "again", reference).unwrap();
        assert!(restored.retired(&target).is_none());
        assert!(!restored.is_retained_leaf(&manifest));
    }

    #[test]
    fn managed_image_metadata_above_sixteen_survives_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut tags = Tags::default();
        for n in 0..40 {
            let manifest = format!("sha256:{n:064x}");
            let reference = format!("127.0.0.1:30123/fixture/image@{manifest}");
            tags.record_digest(&reference, &manifest).unwrap();
            tags.record_pull_origin(&manifest, &reference);
            if n > 0 {
                tags.record_parent(&manifest, &format!("sha256:{:064x}", n - 1));
            }
        }
        tags.save(&root).unwrap();
        let saved = Tags::load(&root).unwrap();
        assert_eq!(saved.managed_manifests.len(), 40);
        assert_eq!(saved.pull_origins.len(), 40);
        assert_eq!(saved.parents.len(), 39);
        // Metadata remains size bounded even though the manifest-count cap is gone.
        std::fs::write(root.join("tags.json"), vec![b' '; MAX_TAG_SNAPSHOT + 1]).unwrap();
        assert!(Tags::load(&root).is_err());
    }

    #[test]
    fn removed_digest_keeps_managed_content_and_rebases_retained_tags() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let manifest = format!("sha256:{}", "a".repeat(64));
        let registry = format!("127.0.0.1:30123/fixture/image@{manifest}");
        let mut tags = Tags::default();
        tags.record_digest(&registry, &manifest).unwrap();
        assert!(tags.record_pull_origin(&manifest, &registry));
        tags.insert("keeper", "local", registry.clone()).unwrap();
        let tag_time = tags.recorded_by("keeper:local");
        tags.remove_digest(&registry);
        tags.save(&root).unwrap();
        let saved = Tags::load(&root).unwrap();
        assert!(saved.manages_digest_names(&manifest));
        assert!(saved.digest_record(&registry).is_none());
        assert_eq!(
            saved.pull_origins(&manifest).collect::<Vec<_>>(),
            ["127.0.0.1/fixture/image"]
        );
        assert_eq!(
            saved.resolve("keeper:local"),
            format!("conjet.local/archive@{manifest}")
        );
        assert_eq!(saved.recorded_by("keeper:local"), tag_time);
    }

    #[test]
    fn digest_alias_clock_and_verified_origin_survive_store_reopen() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        // The previous snapshot revision contains no digest-record field.
        std::fs::write(root.join("tags.json"), br#"{"names":{},"dangling":{}}"#).unwrap();
        let mut tags = Tags::load(&root).unwrap();
        let manifest = format!("sha256:{}", "a".repeat(64));
        let registry = format!("127.0.0.1:30123/fixture/image@{manifest}");
        let labels = [
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61),
        ];
        let other = format!(
            "{}:443/fixture/{}@{manifest}",
            labels.join("."),
            "e".repeat(182)
        );
        assert!(tags.record_digest(&registry, &manifest).unwrap());
        let created = tags.digest_record(&registry).unwrap().created;
        assert!(!tags.record_digest(&registry, &manifest).unwrap());
        assert!(tags.record_digest(&other, &manifest).unwrap());
        let mut old_snapshot = serde_json::to_value(&tags).unwrap();
        old_snapshot.as_object_mut().unwrap().remove("pull_origins");
        old_snapshot["digests"][&registry]["verified_pull"] = json!(true);
        std::fs::write(root.join("tags.json"), old_snapshot.to_string()).unwrap();
        let mut reopened = Tags::load(&root).unwrap();
        let record = reopened.digest_record(&registry).unwrap();
        assert_eq!(record.created, created);
        assert_eq!(
            reopened.pull_origins(&manifest).collect::<Vec<_>>(),
            ["127.0.0.1/fixture/image"]
        );
        assert!(!reopened.record_pull_origin(&manifest, &registry));
        assert_eq!(reopened.digest_records(&manifest).count(), 2);
        reopened.remove_digest(&registry);
        reopened.save(&root).unwrap();
        let saved = Tags::load(&root).unwrap();
        assert!(saved.digest_record(&registry).is_none());
        assert_eq!(saved.digest_records(&manifest).count(), 1);
    }

    #[test]
    fn untagged_index_record_survives_reopen_and_follows_child_lifetime() {
        use sha2::{Digest, Sha256};

        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let child = "a".repeat(64);
        let child_dir = root.join("images").join(&child);
        std::fs::create_dir_all(&child_dir).unwrap();
        let indexes = root.join("indexes");
        std::fs::create_dir(&indexes).unwrap();
        let index = serde_json::to_vec(&serde_json::json!({
            "schemaVersion":2, "mediaType":super::super::public_registry::IMAGE_INDEX,
            "manifests":[{"mediaType":super::super::public_registry::IMAGE_MANIFEST,
                           "digest":format!("sha256:{child}"), "size":128,
                           "platform":{"os":"linux","architecture":"arm64"}}]
        }))
        .unwrap();
        let digest = format!("{:x}", Sha256::digest(&index));
        let target = format!("sha256:{digest}");
        std::fs::write(indexes.join(digest), index).unwrap();
        let reference = format!("{}@{target}", super::super::archive::LOCAL);
        let mut tags = Tags::default();
        tags.record_untagged(&reference);
        tags.retain_stored_manifests(&root);
        let recorded = tags.dangling_since(&target).unwrap();
        tags.save(&root).unwrap();

        let mut tags = Tags::load(&root).unwrap();
        assert_eq!(tags.dangling_targets().collect::<Vec<_>>(), [&target]);
        assert_eq!(tags.dangling_since(&target), Some(recorded));
        tags.insert("fixture", "index", reference.clone()).unwrap();
        assert!(tags.dangling_since(&target).is_none());
        tags.remove("fixture:index").unwrap();
        assert!(tags.dangling_since(&target).is_some());
        std::fs::remove_dir(child_dir).unwrap();
        tags.retain_stored_manifests(&root);
        assert!(tags.dangling_since(&target).is_none());
    }

    #[test]
    fn provenance_is_pruned_with_the_staged_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let digest = "a".repeat(64);
        let manifest = format!("sha256:{digest}");
        let package_dir = root.join("images").join(digest);
        std::fs::create_dir_all(&package_dir).unwrap();
        let mut tags = Tags::default();
        assert!(tags.record_pull_origin(
            &manifest,
            &format!("127.0.0.1:30123/fixture/image@{manifest}")
        ));
        tags.retain_stored_manifests(&root);
        assert_eq!(tags.pull_origins(&manifest).count(), 1);
        std::fs::remove_dir(package_dir).unwrap();
        tags.retain_stored_manifests(&root);
        assert_eq!(tags.pull_origins(&manifest).count(), 0);
    }

    #[test]
    fn tag_cutoffs_survive_replacement_and_legacy_snapshot_migration() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let snapshot = root.join("tags.json");
        let first = format!("conjet.local/archive@sha256:{}", "a".repeat(64));
        let second = format!("conjet.local/archive@sha256:{}", "b".repeat(64));
        std::fs::write(&snapshot, json!({"sample:first":first}).to_string()).unwrap();
        let legacy = from_system_time(std::fs::metadata(&snapshot).unwrap().modified().unwrap());
        let mut tags = Tags::load(&root).unwrap();
        assert_eq!(tags.resolve("sample:first"), first);
        assert_eq!(tags.recorded_by("sample:first"), Some(legacy));

        tags.insert_record(
            "sample",
            "first",
            Tag {
                target: first.clone(),
                recorded_by: (7, 0),
                source_index: None,
            },
        )
        .unwrap();
        assert_eq!(tags.recorded_by("sample:first"), Some(legacy));
        tags.insert_record(
            "sample",
            "first",
            Tag {
                target: second.clone(),
                recorded_by: (8, 1),
                source_index: None,
            },
        )
        .unwrap();
        tags.insert_record(
            "sample",
            "other",
            Tag {
                target: second.clone(),
                recorded_by: (9, 0),
                source_index: None,
            },
        )
        .unwrap();
        tags.save(&root).unwrap();
        let saved = Tags::load(&root).unwrap();
        assert_eq!(saved.resolve("sample:first"), second);
        assert_eq!(saved.recorded_by("sample:first"), Some((8, 1)));
        assert_eq!(saved.recorded_by("sample:other"), Some((9, 0)));
    }

    #[test]
    fn saved_tags_survive_retarget_removal_and_reject_invalid_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let first = format!("conjet.local/archive@sha256:{}", "a".repeat(64));
        let second = format!("conjet.local/archive@sha256:{}", "b".repeat(64));
        let mut tags = Tags::load(&root).unwrap();
        tags.insert("artex", "local", first.clone()).unwrap();
        tags.save(&root).unwrap();
        assert_eq!(Tags::load(&root).unwrap().resolve("artex:local"), first);
        tags.insert("artex", "local", second.clone()).unwrap();
        tags.save(&root).unwrap();
        assert_eq!(Tags::load(&root).unwrap().resolve("artex:local"), second);
        tags.remove("artex:local");
        tags.save(&root).unwrap();
        assert_eq!(
            Tags::load(&root).unwrap().resolve("artex:local"),
            "artex:local"
        );
        std::fs::write(root.join("tags.json"), br#"{"artex:local":"invalid"}"#).unwrap();
        assert!(Tags::load(&root).is_err());
        std::fs::remove_file(root.join("tags.json")).unwrap();
        std::os::unix::fs::symlink("missing", root.join("tags.json")).unwrap();
        assert!(Tags::load(&root).is_err());
    }

    #[test]
    fn loopback_registry_tags_keep_the_authority_and_retarget_atomically() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let repo = "127.0.0.1:41045/fixture/canary";
        let tagged = format!("{repo}:mutable");
        let first = format!("{repo}@sha256:{}", "a".repeat(64));
        let second = format!("{repo}@sha256:{}", "b".repeat(64));
        let mut tags = Tags::default();
        tags.insert(repo, "mutable", first.clone()).unwrap();
        tags.save(&root).unwrap();
        assert_eq!(Tags::load(&root).unwrap().resolve(&tagged), first);
        tags.insert(repo, "mutable", second.clone()).unwrap();
        tags.save(&root).unwrap();
        let saved = Tags::load(&root).unwrap();
        assert_eq!(saved.resolve(&tagged), second);
        assert_eq!(saved.resolve(&first), first);
        assert!(
            tags.insert("127.0.0.1:0/fixture/canary", "mutable", second)
                .is_err()
        );
    }

    #[test]
    fn tags_resolve_retarget_and_remove_without_network_access() {
        let mut tags = Tags::default();
        let first = "localhost/one@sha256:1";
        let second = "localhost/two@sha256:2";
        assert_eq!(tags.resolve("local"), "local");
        tags.insert("docker.io/library/local", "", first.into())
            .unwrap();
        assert_eq!(tags.resolve("local"), first);
        assert_eq!(tags.resolve("docker.io/library/local:latest"), first);
        assert!(tags.references_manifest("localhost/other@sha256:1"));
        tags.insert("local", "latest", second.into()).unwrap();
        assert_eq!(tags.resolve("local:latest"), second);
        assert!(!tags.references_manifest(first));
        assert_eq!(tags.names_for(second).collect::<Vec<_>>(), ["local:latest"]);
        assert_eq!(tags.remove("local").as_deref(), Some("local:latest"));
        assert_eq!(tags.resolve("local"), "local");
    }

    #[test]
    fn tag_keys_preserve_valid_https_registry_ports_and_reject_invalid_ones() {
        let mut tags = Tags::default();
        let repository = "registry.example.test:443/collection/image";
        let source = format!("{repository}@sha256:{}", "a".repeat(64));
        tags.insert(repository, "canary", source.clone()).unwrap();
        assert_eq!(tags.resolve(&format!("{repository}:canary")), source);
        for invalid in [
            "registry.example.test:0/a",
            "registry.example.test:0443/a",
            "-registry.example.test:443/a",
            "user@registry.example.test:443/a",
        ] {
            assert!(tags.insert(invalid, "canary", source.clone()).is_err());
        }
    }

    #[test]
    fn tag_namespace_is_bounded_and_cannot_shadow_digests() {
        let mut tags = Tags::default();
        for repository in ["", "a//b", "../a", "CAPS", "sha256", "repo@sha256:abc"] {
            assert!(tags.insert(repository, "latest", "target".into()).is_err());
        }
        assert!(tags.insert("local", ".bad", "target".into()).is_err());
        for index in 0..MAX_TAGS {
            tags.insert("local", &format!("tag{index}"), "target".into())
                .unwrap();
        }
        assert!(tags.insert("another", "latest", "target".into()).is_err());
        assert!(tags.insert("local", "tag0", "replacement".into()).is_ok());
    }
}

#[derive(Debug, Args)]
pub(in crate::native) struct InstallOptions {
    #[arg(long)]
    session: PathBuf,
    #[arg(long)]
    package: PathBuf,
    #[arg(long)]
    sha256: String,
    /// Install a streamed v2 package on a guest with the disk image profile.
    #[arg(long)]
    disk_package: bool,
}

pub(in crate::native) fn install(options: InstallOptions, root: &Path) -> anyhow::Result<()> {
    private_directory(&options.session, root)?;
    let path = options.package.canonicalize()?;
    ensure!(
        path == options.package && path.starts_with(root),
        "expected an OCI package inside the native Docker root"
    );
    let encoding = if options.disk_package {
        PackageEncoding::DiskV2
    } else {
        PackageEncoding::Json
    };
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    let size = metadata.len();
    ensure!(
        metadata.is_file() && size > 0 && size <= encoding.byte_limit(),
        "invalid OCI package file"
    );
    let mut file = BufReader::new(file);
    let digest = unhex::<32>(&options.sha256)?;
    let mut hash = Sha256::new();
    ensure!(
        io::copy(&mut (&mut file).take(size + 1), &mut hash)? == size
            && hash.finalize()[..] == digest,
        "OCI package SHA-256 mismatch"
    );
    file.rewind()?;
    let image = match encoding {
        PackageEncoding::DiskV2 => packed::Index::read(&mut file, size)?.root.config_digest,
        PackageEncoding::Json => {
            let mut package = Vec::new();
            (&mut file).take(size + 1).read_to_end(&mut package)?;
            Root::read(&package)?.config_digest
        }
    };
    file.rewind()?;
    let _lock = admission_lock(&options.session)?;
    let (identity, key) = client::load(&options.session)?;
    let mut peer = client::Connection::open(&options.session, &identity, &key)?;
    ensure!(peer.oci, "native guest lacks OCI capability");
    let state = peer.inspect()?;
    ensure!(
        (state["workload"].is_null() || state["workload"]["cleanup"] == "complete")
            && state["active_workloads"]
                .as_array()
                .map_or(true, Vec::is_empty),
        "native image installation requires an idle Docker guest"
    );
    let response = install_reader(&mut peer, &image, &options.sha256, encoding, size, file)?;
    println!(
        "{}",
        json!({"boot_id":peer.boot,"image":response,"package_sha256":options.sha256})
    );
    Ok(())
}

pub(super) fn image_request(
    peer: &mut client::Connection,
    mut operation: Value,
    budget_ms: u64,
) -> anyhow::Result<Value> {
    let profiling = super::timing::profiling()
        && operation["action"]
            .as_str()
            .is_some_and(|action| action.starts_with("layer_") && action != "layer_profile_read");
    if profiling {
        operation["profile"] = json!(true);
    }
    let reply = peer
        .exchange(
            Kind::Image,
            Kind::Image,
            &json!({"boot_id":peer.boot, "budget_ms":budget_ms, "operation":operation}),
            Duration::from_millis(budget_ms + 1000),
        )
        .with_context(|| {
            let action = operation["action"]
                .as_str()
                .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
                .unwrap_or("unknown");
            format!("guest image operation={action}")
        })?;
    if profiling {
        let subject = operation["manifest"]
            .as_str()
            .or_else(|| operation["digest"].as_str())
            .or_else(|| operation["transfer"].as_str())
            .unwrap_or("maintenance");
        drain_profile(peer, &reply, subject, &operation["action"])?;
    }
    Ok(reply)
}

pub(super) fn drain_profile(
    peer: &mut client::Connection,
    reply: &Value,
    subject: &str,
    action: &Value,
) -> anyhow::Result<()> {
    if super::timing::profiling() {
        let summary = &reply["profile"];
        let pages = summary["pages"].as_u64().unwrap_or(0);
        super::timing::profile_page(
            "guest_link",
            subject,
            json!({"action":action,"summary":summary}),
        );
        if pages > 0 && pages <= 128 {
            let _drain = super::timing::Span::new(subject, 0, "profile_drain");
            for page in 0..pages {
                let value = peer.exchange(
                    Kind::Image,
                    Kind::Image,
                    &json!({"boot_id":peer.boot,"budget_ms":1000,
                        "operation":{"action":"layer_profile_read","page":page}}),
                    Duration::from_millis(2000),
                )?;
                ensure!(
                    value["page"] == page
                        && value["pages"] == pages
                        && value["metadata"]["request"] == summary["request"],
                    "profile page correlation differs"
                );
                super::timing::profile_page("guest", subject, value);
            }
        }
    }
    Ok(())
}

pub(super) fn install_reader(
    peer: &mut client::Connection,
    image: &str,
    sha256: &str,
    encoding: PackageEncoding,
    size: u64,
    mut package: impl Read,
) -> anyhow::Result<Value> {
    let timeout = match encoding {
        PackageEncoding::Json => 45,
        PackageEncoding::DiskV2 => 180,
    };
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let transfer = hex(&random::<16>()?);
    let mut operation = json!({
        "action":"begin", "transfer":transfer, "config_digest":image,
        "package_digest":format!("sha256:{sha256}"), "size":size
    });
    if encoding == PackageEncoding::DiskV2 {
        operation["encoding"] = json!(encoding);
    }
    let begin = image_request(peer, operation, 1000)?;
    ensure!(
        begin["offset"] == 0,
        "unexpected initial OCI transfer offset"
    );
    let mut offset = 0u64;
    let chunk_size = if peer.binary_image_upload {
        conjet_launch_service::wire::IMAGE_UPLOAD_LIMIT
    } else if peer.large_image_chunks {
        conjet_launch_service::wire::IMAGE_CHUNK_BYTES
    } else {
        CHUNK
    };
    let upload = super::timing::Span::new(image, 0, "image_transfer").bytes(size);
    let mut buffer = vec![0; chunk_size];
    while offset < size {
        ensure!(
            Instant::now() < deadline && !super::STOP.load(std::sync::atomic::Ordering::Acquire),
            "OCI transfer deadline elapsed or the owner stopped"
        );
        let chunk = &mut buffer[..(size - offset).min(chunk_size as u64) as usize];
        package.read_exact(chunk)?;
        let reply = if peer.binary_image_upload {
            peer.upload_image_chunk(&transfer, offset, chunk)?
        } else {
            image_request(
                peer,
                json!({
                    "action":"write", "transfer":transfer, "offset":offset,
                    "data":base64::engine::general_purpose::STANDARD.encode(&*chunk)
                }),
                1000,
            )?
        };
        offset += chunk.len() as u64;
        ensure!(
            reply["offset"].as_u64() == Some(offset),
            "unexpected OCI transfer acknowledgement"
        );
    }
    drop(upload);
    let _commit = super::timing::Span::new(image, 0, "guest_image_commit");
    // A lost commit reply may have published the image. Drop the
    // connection and use Inspect to reconcile before attempting again.
    let budget = deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .min(if encoding == PackageEncoding::DiskV2 {
            30_000
        } else {
            10_000
        }) as u64;
    ensure!(budget > 0, "OCI transfer deadline elapsed");
    let reply = image_request(peer, json!({"action":"commit","transfer":transfer}), budget)
        .context("OCI commit outcome requires inspection if the connection was lost")?;
    ensure!(
        reply["state"] == "installed" && reply["config_digest"] == image,
        "invalid OCI installation acknowledgement"
    );
    super::timing::guest(image, &reply["timings"]);
    Ok(reply)
}
