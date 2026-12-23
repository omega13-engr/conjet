//! Bounded Docker archive import and export using the verified OCI store.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

use anyhow::{ensure, Context};
use conjet_launch_service::handshake::{hex, unhex};
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    public_registry::{DOCKER_LIST, DOCKER_MANIFEST, IMAGE_INDEX, IMAGE_MANIFEST},
    registry::Store,
};
use crate::native::oci_stage;

// Archive payloads are spooled to private files, not retained in RAM.
// The OCI store independently enforces its encoding-specific ingest budget.
pub(super) const LIMIT: usize = 4 * 1024 * 1024 * 1024;
pub(super) const LOCAL: &str = "conjet.local/archive";
pub(super) const MAX_IMAGES: usize = 8;
const MAX_MEMBERS: usize = MAX_IMAGES * (4 * oci_stage::LAYERS_LIMIT + 16);
pub(super) const MAX_INDEX_CHAIN: usize = 8;
const MAX_INDEX_VISITS: usize = 32;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Record {
    config: String,
    repo_tags: Option<Vec<String>>,
    layers: Vec<String>,
}

pub(super) enum Blob<'a> {
    Inline(Vec<u8>),
    Extent { file: &'a File, bytes: Range<u64> },
}

impl Blob<'_> {
    pub(super) fn len(&self) -> u64 {
        match self {
            Self::Inline(bytes) => bytes.len() as u64,
            Self::Extent { bytes, .. } => bytes.end - bytes.start,
        }
    }

    pub(super) fn copy_to(&self, target: &mut impl Write) -> anyhow::Result<()> {
        match self {
            Self::Inline(bytes) => target.write_all(bytes)?,
            Self::Extent { file, bytes } => {
                let mut source = *file;
                source.seek(SeekFrom::Start(bytes.start))?;
                ensure!(
                    io::copy(&mut source.take(self.len()), target)? == self.len(),
                    "Docker archive layer ended during import"
                );
            }
        }
        Ok(())
    }
}

pub(super) struct Import<'a> {
    pub(super) manifest: String,
    pub(super) indexes: Vec<IndexBlob>,
    pub(super) blobs: BTreeMap<String, Blob<'a>>,
    pub(super) tags: Vec<String>,
}

impl Import<'_> {
    pub(super) fn target(&self) -> &str {
        self.indexes
            .first()
            .map_or(&self.manifest, |index| &index.digest)
    }

    pub(super) fn reference(&self) -> String {
        format!("{LOCAL}@{}", self.target())
    }
}

#[derive(Deserialize)]
pub(super) struct Platform {
    #[serde(default)]
    os: String,
    #[serde(default)]
    architecture: String,
    #[serde(default)]
    variant: Option<String>,
}

impl Platform {
    fn normalized(&self) -> (String, String, String) {
        let os = self.os.to_ascii_lowercase();
        let mut architecture = self.architecture.to_ascii_lowercase();
        let mut variant = self.variant.as_deref().unwrap_or("").to_ascii_lowercase();
        match architecture.as_str() {
            "aarch64" => architecture = "arm64".into(),
            "x86_64" | "x86-64" => architecture = "amd64".into(),
            _ => {}
        }
        if (architecture == "arm64" && matches!(variant.as_str(), "8" | "v8" | "8.0" | "v8.0"))
            || (architecture == "amd64" && variant == "v1")
        {
            variant.clear();
        }
        (os, architecture, variant)
    }

    fn matches(&self, actual: &Self) -> bool {
        self.normalized() == actual.normalized()
    }
}

impl std::fmt::Display for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (os, architecture, variant) = self.normalized();
        if variant.is_empty() {
            write!(f, "{os}/{architecture}")
        } else {
            write!(f, "{os}/{architecture}/{variant}")
        }
    }
}

pub(super) fn platform_list(platforms: &[Platform]) -> String {
    platforms
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn require_platforms(
    imports: &[Import<'_>],
    platforms: &[Platform],
) -> anyhow::Result<()> {
    if platforms.is_empty() {
        return Ok(());
    }
    for image in imports {
        let Some(Blob::Inline(bytes)) = image.blobs.get(&image.manifest) else {
            anyhow::bail!("missing OCI archive manifest");
        };
        let manifest = oci_stage::parse_manifest(bytes)?;
        let Some(Blob::Inline(bytes)) = image.blobs.get(&manifest.config.digest) else {
            anyhow::bail!("missing OCI archive config");
        };
        let actual: Platform = serde_json::from_slice(bytes)?;
        ensure!(
            platforms.iter().any(|platform| platform.matches(&actual)),
            "requested platform(s) ({}) not found in archive",
            platform_list(platforms)
        );
        for blob in &image.indexes {
            let index: OciIndex = serde_json::from_slice(&blob.bytes)?;
            for child in index.manifests {
                if child.digest != image.manifest
                    && !image.indexes.iter().any(|blob| blob.digest == child.digest)
                {
                    if let Some(platform) = child.platform {
                        ensure!(
                            !platforms
                                .iter()
                                .any(|requested| requested.matches(&platform)),
                            "requested platform ({platform}) found, but some content is missing"
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn matches_platform(
    root: &Path,
    manifest: &str,
    platforms: &[Platform],
) -> anyhow::Result<bool> {
    if platforms.is_empty() {
        return Ok(true);
    }
    let manifest = oci_stage::read_manifest(root, manifest)?;
    let config = oci_stage::blob(root, &manifest.config.digest, oci_stage::METADATA_LIMIT)?;
    let actual: Platform = serde_json::from_slice(&config)?;
    Ok(platforms.iter().any(|platform| platform.matches(&actual)))
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(bytes)))
}

fn member(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 512
        && name.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

fn read_metadata(mut file: &File, extent: Range<u64>) -> anyhow::Result<Vec<u8>> {
    let size = extent.end - extent.start;
    ensure!(
        size <= oci_stage::METADATA_LIMIT as u64,
        "Docker archive metadata exceeds its bound"
    );
    let mut bytes = vec![0; size as usize];
    file.seek(SeekFrom::Start(extent.start))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

pub(super) fn decompress(mut file: &File, scratch: &Path) -> anyhow::Result<Option<File>> {
    file.rewind()?;
    let mut magic = [0; 2];
    file.read_exact(&mut magic)?;
    file.rewind()?;
    if magic != [0x1f, 0x8b] {
        return Ok(None);
    }
    let mut output = tempfile::tempfile_in(scratch)?;
    let mut gzip = MultiGzDecoder::new(file).take(LIMIT as u64 + 1);
    ensure!(
        io::copy(&mut gzip, &mut output)? <= LIMIT as u64,
        "uncompressed Docker archive exceeds its byte bound"
    );
    output.rewind()?;
    Ok(Some(output))
}

pub(super) fn read<'a>(
    mut file: &'a File,
    layer_limit: u64,
    platforms: &[Platform],
) -> anyhow::Result<Vec<Import<'a>>> {
    let _parse = super::timing::Span::new("", 0, "archive_parse");
    file.rewind()?;
    let length = file.metadata()?.len();
    ensure!(
        length <= LIMIT as u64,
        "Docker archive exceeds its byte bound"
    );
    let mut parts = BTreeMap::new();
    let mut archive = tar::Archive::new(&mut file);
    let mut end = 0;
    let mut members = 0;
    for part in archive.entries_with_seek()?.raw(true) {
        let part = part?;
        members += 1;
        ensure!(members <= MAX_MEMBERS, "too many Docker archive members");
        let kind = part.header().entry_type();
        let raw = part.path_bytes();
        let decoded = std::str::from_utf8(&raw)?.trim_end_matches('/');
        if kind.is_dir() && decoded == "." {
            ensure!(part.size() == 0, "invalid Docker archive directory");
            end = part.raw_file_position();
            continue;
        }
        let name = decoded.strip_prefix("./").unwrap_or(decoded).to_owned();
        ensure!(member(&name), "invalid Docker archive member name");
        ensure!(
            part.size() <= LIMIT as u64,
            "Docker archive member exceeds bound"
        );
        end = part.raw_file_position() + part.size().div_ceil(512) * 512;
        ensure!(end <= length, "truncated Docker archive member");
        if kind.is_dir() {
            ensure!(part.size() == 0, "invalid Docker archive directory");
            continue;
        }
        ensure!(kind.is_file(), "unsupported Docker archive member");
        let bound = if name == "manifest.json" {
            oci_stage::METADATA_LIMIT
        } else {
            LIMIT
        };
        ensure!(
            part.size() <= bound as u64,
            "Docker archive member exceeds bound"
        );
        let start = part.raw_file_position();
        ensure!(
            parts.insert(name, start..start + part.size()).is_none(),
            "duplicate Docker archive member"
        );
    }
    archive.into_inner();
    ensure!(length >= end + 1024, "incomplete Docker archive terminator");
    file.seek(SeekFrom::Start(end))?;
    let mut padding = [0; 8192];
    loop {
        let size = file.read(&mut padding)?;
        if size == 0 {
            break;
        }
        ensure!(
            padding[..size].iter().all(|b| *b == 0),
            "unexpected Docker archive trailing bytes"
        );
    }
    if parts.contains_key("oci-layout") {
        return read_oci(file, &parts, layer_limit, platforms);
    }
    let records: Vec<Record> = serde_json::from_slice(&read_metadata(
        file,
        parts
            .remove("manifest.json")
            .context("missing Docker archive manifest")?,
    )?)?;
    ensure!(
        (1..=MAX_IMAGES).contains(&records.len()),
        "invalid Docker archive image count"
    );
    let mut descriptors = BTreeMap::new();
    records
        .into_iter()
        .map(|record| read_record(file, &parts, &mut descriptors, record, layer_limit))
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OciIndex {
    schema_version: u32,
    manifests: Vec<OciTarget>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OciTarget {
    media_type: String,
    pub(super) digest: String,
    size: u64,
    #[serde(default)]
    annotations: BTreeMap<String, String>,
    platform: Option<Platform>,
}

pub(super) struct IndexBlob {
    pub(super) digest: String,
    pub(super) bytes: Vec<u8>,
}

impl IndexBlob {
    pub(super) fn descriptors(&self) -> anyhow::Result<(&'static str, Vec<Value>)> {
        index_descriptors(&self.bytes)
    }
}

fn index_descriptors(bytes: &[u8]) -> anyhow::Result<(&'static str, Vec<Value>)> {
    let mut document: Value = serde_json::from_slice(bytes)?;
    ensure!(
        document["schemaVersion"] == 2,
        "invalid OCI image index schema"
    );
    let media = match document.get("mediaType") {
        None => IMAGE_INDEX,
        Some(media) if media == IMAGE_INDEX => IMAGE_INDEX,
        Some(media) if media == DOCKER_LIST => DOCKER_LIST,
        _ => anyhow::bail!("invalid OCI image index media type"),
    };
    let Value::Array(children) = document["manifests"].take() else {
        anyhow::bail!("OCI image index lacks manifest descriptors");
    };
    Ok((media, children))
}

pub(super) fn resolve_index(
    root: IndexBlob,
    platforms: &[super::LinuxPlatform],
    mut read_child: impl FnMut(&str) -> anyhow::Result<Option<Vec<u8>>>,
    available: impl Fn(&str) -> anyhow::Result<bool>,
) -> anyhow::Result<(OciTarget, Vec<IndexBlob>)> {
    ensure!(
        root.bytes.len() <= oci_stage::METADATA_LIMIT,
        "OCI image index exceeds its metadata bound"
    );
    ensure!(
        digest(&root.bytes) == root.digest,
        "OCI image index digest mismatch"
    );
    let mut visits = MAX_INDEX_VISITS;
    for &platform in platforms {
        let mut chain = Vec::new();
        if let Some(manifest) =
            select_index_manifest(&root, platform, &mut read_child, &mut chain, 1, &mut visits)?
        {
            // docker save may retain the original index and omit the
            // unselected platform's blobs. Never fall back on corrupt bytes.
            if available(&manifest.digest)? {
                chain.push(root);
                chain.reverse();
                return Ok((manifest, chain));
            }
        }
    }
    anyhow::bail!("OCI index lacks an available manifest for the requested platform")
}

fn select_index_manifest(
    index: &IndexBlob,
    requested: super::LinuxPlatform,
    read_child: &mut impl FnMut(&str) -> anyhow::Result<Option<Vec<u8>>>,
    chain: &mut Vec<IndexBlob>,
    depth: usize,
    visits: &mut usize,
) -> anyhow::Result<Option<OciTarget>> {
    ensure!(
        depth <= MAX_INDEX_CHAIN && *visits != 0,
        "OCI image index nesting exceeds its bound"
    );
    *visits -= 1;
    let (_, children) = index.descriptors()?;
    for child in children {
        let platform = &child["platform"];
        let matches = requested.matches(platform);
        match child["mediaType"].as_str() {
            Some(IMAGE_MANIFEST | DOCKER_MANIFEST) if matches => {
                let target: OciTarget = serde_json::from_value(child)?;
                ensure!(
                    super::request::digest(&target.digest)
                        && (1..=oci_stage::METADATA_LIMIT as u64).contains(&target.size),
                    "invalid OCI image manifest descriptor"
                );
                return Ok(Some(target));
            }
            Some(IMAGE_INDEX | DOCKER_LIST) if matches || platform.is_null() => {
                let target: OciTarget = serde_json::from_value(child)?;
                ensure!(
                    super::request::digest(&target.digest)
                        && (1..=oci_stage::METADATA_LIMIT as u64).contains(&target.size),
                    "invalid nested OCI image index descriptor"
                );
                let Some(bytes) = read_child(&target.digest)? else {
                    continue;
                };
                ensure!(
                    bytes.len() as u64 == target.size && digest(&bytes) == target.digest,
                    "nested OCI image index descriptor size or digest differs"
                );
                let child = IndexBlob {
                    digest: target.digest,
                    bytes,
                };
                ensure!(
                    child.descriptors()?.0 == target.media_type,
                    "nested OCI image index media type differs"
                );
                if let Some(manifest) =
                    select_index_manifest(&child, requested, read_child, chain, depth + 1, visits)?
                {
                    chain.push(child);
                    return Ok(Some(manifest));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

fn metadata_blob(
    file: &File,
    parts: &BTreeMap<String, Range<u64>>,
    expected: &str,
    size: u64,
) -> anyhow::Result<Vec<u8>> {
    let path = blob_path(expected)?;
    let extent = parts
        .get(&path)
        .with_context(|| format!("missing OCI archive blob {expected}"))?;
    ensure!(
        extent.end - extent.start == size,
        "OCI archive descriptor size differs"
    );
    let bytes = read_metadata(file, extent.clone())?;
    ensure!(
        digest(&bytes) == expected,
        "OCI archive metadata digest differs"
    );
    Ok(bytes)
}

fn read_oci<'a>(
    file: &'a File,
    parts: &BTreeMap<String, Range<u64>>,
    layer_limit: u64,
    platforms: &[Platform],
) -> anyhow::Result<Vec<Import<'a>>> {
    use super::LinuxPlatform;
    let candidates = [LinuxPlatform::Arm64, LinuxPlatform::Amd64]
        .into_iter()
        .filter(|p| platforms.is_empty() || platforms.iter().any(|v| v.to_string() == p.name()))
        .collect::<Vec<_>>();
    let layout: Value = serde_json::from_slice(&read_metadata(file, parts["oci-layout"].clone())?)?;
    ensure!(
        layout["imageLayoutVersion"] == "1.0.0",
        "unsupported OCI archive layout"
    );
    let index: OciIndex = serde_json::from_slice(&read_metadata(
        file,
        parts
            .get("index.json")
            .cloned()
            .context("missing OCI archive index")?,
    )?)?;
    ensure!(
        index.schema_version == 2 && !index.manifests.is_empty(),
        "invalid OCI archive index"
    );
    let mut imports = BTreeMap::new();
    let mut checked_layers = BTreeSet::new();
    let mut names = BTreeMap::new();
    for target in index.manifests {
        let (import, size, media_type) = match imports.entry(target.digest.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let import = read_oci_target(
                    file,
                    parts,
                    layer_limit,
                    &mut checked_layers,
                    &target,
                    &candidates,
                )?;
                entry.insert((import, target.size, target.media_type.clone()))
            }
        };
        ensure!(
            *size == target.size && *media_type == target.media_type,
            "OCI archive target has conflicting descriptors"
        );
        let name = target
            .annotations
            .get("io.containerd.image.name")
            .or_else(|| target.annotations.get("org.opencontainers.image.ref.name"));
        if let Some(name) = name {
            let name = super::image::Tags::key(name).into_owned();
            let previous = names.insert(name.clone(), target.digest.clone());
            ensure!(
                previous
                    .as_ref()
                    .is_none_or(|digest| digest == &target.digest),
                "OCI archive tag has conflicting targets"
            );
            if previous.is_none() {
                import.tags.push(name);
            }
        }
        ensure!(
            imports.len() <= MAX_IMAGES,
            "invalid OCI archive image count"
        );
    }
    Ok(imports.into_values().map(|(import, _, _)| import).collect())
}

fn read_oci_target<'a>(
    file: &'a File,
    parts: &BTreeMap<String, Range<u64>>,
    mut layer_limit: u64,
    checked_layers: &mut BTreeSet<String>,
    target: &OciTarget,
    candidates: &[super::LinuxPlatform],
) -> anyhow::Result<Import<'a>> {
    let root = metadata_blob(file, parts, &target.digest, target.size)?;
    let (manifest_digest, media_type, bytes, indexes, platform) = match target.media_type.as_str() {
        IMAGE_INDEX | DOCKER_LIST => {
            ensure!(
                index_descriptors(&root)?.0 == target.media_type,
                "OCI archive target media type differs from its content"
            );
            let (selected, indexes) = resolve_index(
                IndexBlob {
                    digest: target.digest.clone(),
                    bytes: root,
                },
                candidates,
                |digest| {
                    parts
                        .get(&blob_path(digest)?)
                        .map(|extent| read_metadata(file, extent.clone()))
                        .transpose()
                },
                |digest| Ok(parts.contains_key(&blob_path(digest)?)),
            )?;
            let bytes = metadata_blob(file, parts, &selected.digest, selected.size)?;
            (
                selected.digest,
                selected.media_type,
                bytes,
                indexes,
                selected.platform,
            )
        }
        IMAGE_MANIFEST | DOCKER_MANIFEST => (
            target.digest.clone(),
            target.media_type.clone(),
            root,
            Vec::new(),
            None,
        ),
        _ => anyhow::bail!("invalid OCI archive target media type"),
    };
    let image = oci_stage::parse_manifest(&bytes)?;
    ensure!(
        image
            .media_type
            .as_deref()
            .is_none_or(|media| media == media_type),
        "OCI archive manifest media type differs from its content"
    );
    let config = metadata_blob(file, parts, &image.config.digest, image.config.size as u64)?;
    if let Some(expected) = platform {
        ensure!(
            expected.matches(&serde_json::from_slice(&config)?),
            "OCI index platform differs from image config"
        );
    }
    let mut blobs = BTreeMap::from([
        (manifest_digest.clone(), Blob::Inline(bytes)),
        (image.config.digest, Blob::Inline(config)),
    ]);
    for layer in image.layers {
        let path = blob_path(&layer.digest)?;
        let bytes = parts
            .get(&path)
            .context("missing OCI archive image layer")?
            .clone();
        let blob = Blob::Extent { file, bytes };
        ensure!(
            blob.len() == layer.size as u64,
            "OCI archive layer size differs"
        );
        layer_limit = layer_limit
            .checked_sub(blob.len())
            .context("OCI archive layers exceed their ingest bound")?;
        if checked_layers.insert(layer.digest.clone()) {
            let mut hash = Sha256::new();
            blob.copy_to(&mut hash)?;
            ensure!(
                format!("sha256:{:x}", hash.finalize()) == layer.digest,
                "OCI archive layer digest differs"
            );
        }
        blobs.insert(layer.digest, blob);
    }
    Ok(Import {
        manifest: manifest_digest,
        indexes,
        blobs,
        tags: Vec::new(),
    })
}

struct Layer {
    digest: String,
    media: &'static str,
}

fn read_record<'a>(
    mut file: &'a File,
    parts: &BTreeMap<String, Range<u64>>,
    descriptors: &mut BTreeMap<String, Layer>,
    record: Record,
    layer_limit: u64,
) -> anyhow::Result<Import<'a>> {
    ensure!(
        (1..=oci_stage::LAYERS_LIMIT).contains(&record.layers.len()),
        "invalid Docker archive layer count"
    );
    let config = read_metadata(
        file,
        parts
            .get(&record.config)
            .cloned()
            .context("missing Docker archive config")?,
    )?;
    let config_digest = digest(&config);
    let expected = config_digest
        .strip_prefix("sha256:")
        .expect("SHA-256 digest");
    ensure!(
        record.config == format!("{expected}.json")
            || record.config == format!("blobs/sha256/{expected}"),
        "Docker archive config digest mismatch"
    );
    let mut layers = Vec::with_capacity(record.layers.len());
    let config_len = config.len();
    let mut blobs = BTreeMap::from([(config_digest.clone(), Blob::Inline(config))]);
    let mut total = 0;
    for name in record.layers {
        let bytes = parts.get(&name).context("missing Docker archive layer")?;
        let layer = Blob::Extent {
            file,
            bytes: bytes.clone(),
        };
        let size = layer.len();
        total += size;
        ensure!(
            total <= layer_limit,
            "Docker archive layers exceed their ingest bound"
        );
        let descriptor = match descriptors.entry(name) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let mut hash = Sha256::new();
                layer.copy_to(&mut hash)?;
                let digest = format!("sha256:{}", hex(&hash.finalize()));
                if let Some(expected) = entry.key().strip_prefix("blobs/sha256/") {
                    ensure!(
                        digest == format!("sha256:{expected}"),
                        "Docker archive layer digest mismatch"
                    );
                }
                let mut magic = [0; 2];
                if size >= 2 {
                    file.seek(SeekFrom::Start(bytes.start))?;
                    file.read_exact(&mut magic)?;
                }
                let media = if magic == [0x1f, 0x8b] {
                    "application/vnd.oci.image.layer.v1.tar+gzip"
                } else {
                    "application/vnd.oci.image.layer.v1.tar"
                };
                entry.insert(Layer { digest, media })
            }
        };
        layers.push(json!({"mediaType":descriptor.media,"digest":descriptor.digest,"size":size}));
        blobs.entry(descriptor.digest.clone()).or_insert(layer);
    }
    let oci = serde_json::to_vec(&json!({
        "schemaVersion":2, "mediaType":"application/vnd.oci.image.manifest.v1+json",
        "config":{"mediaType":"application/vnd.oci.image.config.v1+json",
                  "digest":config_digest,"size":config_len},
        "layers":layers,
    }))?;
    let manifest = digest(&oci);
    blobs.insert(manifest.clone(), Blob::Inline(oci));
    Ok(Import {
        manifest,
        indexes: Vec::new(),
        blobs,
        tags: record.repo_tags.unwrap_or_default(),
    })
}

#[derive(serde::Deserialize)]
struct HistoryStep {
    created: Option<String>,
    #[serde(default)]
    created_by: String,
    #[serde(default)]
    comment: String,
    #[serde(default)]
    empty_layer: bool,
}

pub(super) fn image_time(value: &str) -> anyhow::Result<i64> {
    Ok(image_timestamp(value)?.0)
}

pub(super) type ImageTimestamp = (i64, u32);

pub(super) fn image_timestamp(value: &str) -> anyhow::Result<ImageTimestamp> {
    let (base, zone) = value
        .get(..19)
        .zip(value.get(19..))
        .context("short image timestamp")?;
    let (zone, nanos) = if let Some(fraction) = zone.strip_prefix('.') {
        let zone = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
        let precision = (fraction.len() - zone.len()).min(9);
        ensure!(precision > 0, "invalid image timestamp fraction");
        let nanos = fraction[..precision].parse::<u32>()? * 10_u32.pow((9 - precision) as u32);
        (zone, nanos)
    } else {
        (zone, 0)
    };
    let offset = if zone == "Z" {
        0
    } else {
        let (sign, rest) = zone
            .get(..1)
            .zip(zone.get(1..))
            .context("missing image timestamp zone")?;
        let (hours, minutes) = rest
            .split_once(':')
            .context("invalid image timestamp zone")?;
        ensure!(
            hours.len() == 2 && minutes.len() == 2,
            "invalid image timestamp zone"
        );
        let (hours, minutes) = (hours.parse::<u8>()?, minutes.parse::<u8>()?);
        ensure!(hours < 24 && minutes < 60, "invalid image timestamp offset");
        let seconds = i64::from(hours) * 3600 + i64::from(minutes) * 60;
        match sign {
            "+" => seconds,
            "-" => -seconds,
            _ => anyhow::bail!("invalid image timestamp zone"),
        }
    };
    let base = std::ffi::CString::new(base)?;
    let mut time: libc::tm = unsafe { std::mem::zeroed() };
    // The format consumes only the bounded local date fields. Apply the
    // explicitly parsed offset without consulting the daemon's time zone.
    let end = unsafe { libc::strptime(base.as_ptr(), c"%Y-%m-%dT%H:%M:%S".as_ptr(), &mut time) };
    ensure!(
        end.cast_const() == unsafe { base.as_ptr().add(19) },
        "invalid image timestamp"
    );
    Ok((unsafe { libc::timegm(&mut time) } - offset, nanos))
}

pub(super) fn history(
    root: &Path,
    target: &str,
    selected: &str,
    tags: &[String],
    modern: bool,
) -> anyhow::Result<Value> {
    let manifest = oci_stage::read_manifest(root, selected)?;
    let bytes = oci_stage::blob(root, &manifest.config.digest, oci_stage::METADATA_LIMIT)?;
    let config: Value = serde_json::from_slice(&bytes)?;
    let history = serde_json::from_value::<Option<Vec<HistoryStep>>>(config["history"].clone())?
        .unwrap_or_default();
    let mut layers = manifest.layers.iter();
    let mut records = Vec::with_capacity(history.len());
    for step in history {
        let bytes = if step.empty_layer {
            0
        } else {
            layers
                .next()
                .context("image history has excess filesystem layers")?
                .size
        };
        let created = step
            .created
            .as_deref()
            .map(image_time)
            .transpose()?
            .unwrap_or_default();
        records.push(json!({
            "Id":"<missing>", "Created":created, "CreatedBy":step.created_by,
            "Tags":Value::Null, "Size":bytes, "Comment":step.comment,
        }));
    }
    records.reverse();
    if let Some(record) = records.first_mut() {
        record["Id"] = if !modern && target == selected {
            json!(manifest.config.digest)
        } else {
            json!(target)
        };
        if !tags.is_empty() {
            record["Tags"] = json!(tags);
        }
    }
    Ok(json!(records))
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct ExportRecord {
    config: String,
    repo_tags: BTreeSet<String>,
    layers: Vec<String>,
}

fn blob_path(digest: &str) -> anyhow::Result<String> {
    let suffix = digest
        .strip_prefix("sha256:")
        .context("missing image blob digest")?;
    unhex::<32>(suffix)?;
    Ok(format!("blobs/sha256/{suffix}"))
}

/// containerd imports this annotation verbatim. Use the fully qualified
/// repository so Docker can look up the tag after normalizing user input.
/// The legacy manifest.json RepoTags keep their familiar Docker spelling.
fn oci_image_name(tag: &str) -> String {
    match tag.split_once('/') {
        None => format!("docker.io/library/{tag}"),
        Some((authority, _)) if authority == "localhost" || authority.contains(['.', ':']) => {
            tag.to_owned()
        }
        Some(_) => format!("docker.io/{tag}"),
    }
}

pub(super) fn export(
    store: &Store,
    targets: BTreeMap<(String, String), BTreeSet<String>>,
) -> anyhow::Result<File> {
    let root = store.root();
    let mut budget = store.archive_layer_limit();
    let spool = tempfile::tempfile_in(root)?;
    let mut tar = tar::Builder::new(spool);
    let mut bytes = 0;
    let mut append = |name: &str, size: u64, data: &mut dyn Read| -> anyhow::Result<()> {
        bytes += 512 + size.div_ceil(512) * 512;
        ensure!(
            bytes + 1024 <= LIMIT as u64,
            "Docker archive exceeds its byte bound"
        );
        let mut header = tar::Header::new_ustar();
        header.set_size(size);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data.take(size))?;
        Ok(())
    };
    let mut records = BTreeMap::new();
    let mut descriptors = Vec::new();
    let mut written = BTreeSet::new();
    for ((target, manifest), tags) in targets {
        let bytes = oci_stage::blob(root, &manifest, oci_stage::METADATA_LIMIT)?;
        let image = oci_stage::parse_manifest(&bytes)?;
        let path = blob_path(&manifest)?;
        if written.insert(path.clone()) {
            append(&path, bytes.len() as u64, &mut bytes.as_slice())?;
        }

        let descriptor = if target == manifest {
            let media = image.media_type.as_deref().unwrap_or(DOCKER_MANIFEST);
            json!({"mediaType":media, "digest":target, "size":bytes.len()})
        } else {
            let indexes = store.verified_indexes(&target, &manifest)?;
            for index in &indexes {
                let path = blob_path(&index.digest)?;
                if written.insert(path.clone()) {
                    append(&path, index.bytes.len() as u64, &mut index.bytes.as_slice())?;
                }
            }
            let root = &indexes[0];
            json!({"mediaType":root.descriptors()?.0, "digest":target, "size":root.bytes.len()})
        };
        if tags.is_empty() {
            descriptors.push(descriptor);
        } else {
            for tag in &tags {
                let mut named = descriptor.clone();
                let (_, version) = tag.rsplit_once(':').context("invalid image archive tag")?;
                named["annotations"] = json!({
                    "io.containerd.image.name": oci_image_name(tag),
                    "org.opencontainers.image.ref.name": version,
                });
                descriptors.push(named);
            }
        }

        let config = blob_path(&image.config.digest)?;
        if written.insert(config.clone()) {
            let data = oci_stage::blob(root, &image.config.digest, oci_stage::METADATA_LIMIT)?;
            append(&config, data.len() as u64, &mut data.as_slice())?;
        }
        let mut layers = Vec::with_capacity(image.layers.len());
        for layer in image.layers {
            let path = blob_path(&layer.digest)?;
            if written.insert(path.clone()) {
                let size = layer.size as u64;
                budget = budget
                    .checked_sub(size)
                    .context("Docker export exceeds its layer budget")?;
                let mut source = oci_stage::open_bounded(root, &root.join(&path), size)?;
                ensure!(
                    oci_stage::digest_file(&mut source, size)? == &layer.digest["sha256:".len()..],
                    "stored layer digest changed"
                );
                append(&path, size, &mut source)?;
            }
            layers.push(path);
        }
        records
            .entry(manifest)
            .or_insert_with(|| ExportRecord {
                config,
                repo_tags: BTreeSet::new(),
                layers,
            })
            .repo_tags
            .extend(tags);
    }
    let layout = br#"{"imageLayoutVersion":"1.0.0"}"#;
    append("oci-layout", layout.len() as u64, &mut layout.as_slice())?;
    let index = serde_json::to_vec(&json!({"schemaVersion":2, "manifests":descriptors}))?;
    append("index.json", index.len() as u64, &mut index.as_slice())?;
    let metadata = serde_json::to_vec(&records.into_values().collect::<Vec<_>>())?;
    append(
        "manifest.json",
        metadata.len() as u64,
        &mut metadata.as_slice(),
    )?;
    let mut spool = tar.into_inner()?;
    spool.flush()?;
    ensure!(
        spool.metadata()?.len() <= LIMIT as u64,
        "Docker archive exceeds its byte bound"
    );
    spool.rewind()?;
    Ok(spool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_tags_have_containerd_repository_names() {
        for (tag, expected) in [
            ("web:qa", "docker.io/library/web:qa"),
            ("team/web:qa", "docker.io/team/web:qa"),
            ("localhost:5000/web:qa", "localhost:5000/web:qa"),
            (
                "registry.example/team/web:qa",
                "registry.example/team/web:qa",
            ),
            (
                "docker.io/library/node:25-alpine",
                "docker.io/library/node:25-alpine",
            ),
        ] {
            assert_eq!(oci_image_name(tag), expected);
            assert_eq!(
                super::super::image::Tags::key(expected),
                super::super::image::Tags::key(tag)
            );
        }
    }

    #[test]
    fn nested_index_checks_child_size_and_digest() {
        let child = serde_json::to_vec(&json!({
            "schemaVersion":2, "mediaType":IMAGE_INDEX, "manifests":[{
                "mediaType":IMAGE_MANIFEST, "digest":digest(b"manifest"), "size":8,
                "platform":{"os":"linux","architecture":"arm64"}}],
        }))
        .unwrap();
        for (size, expected) in [
            (child.len() + 1, digest(&child)),
            (child.len(), digest(b"wrong")),
        ] {
            let bytes = serde_json::to_vec(&json!({
                "schemaVersion":2, "mediaType":IMAGE_INDEX, "manifests":[{
                    "mediaType":IMAGE_INDEX, "digest":expected, "size":size}],
            }))
            .unwrap();
            let result = resolve_index(
                IndexBlob {
                    digest: digest(&bytes),
                    bytes,
                },
                &[super::super::LinuxPlatform::Arm64],
                |_| Ok(Some(child.clone())),
                |_| Ok(true),
            );
            assert!(result
                .err()
                .unwrap()
                .to_string()
                .contains("size or digest differs"));
        }
    }

    #[test]
    fn oci_archive_checks_descriptors_and_layers_before_import() {
        let configuration = b"{}";
        let layer = b"filesystem bytes";
        let descriptor = |bytes: &[u8], media: &str| json!({"digest":digest(bytes), "size":bytes.len(), "mediaType":media});
        let manifest = serde_json::to_vec(&json!({
            "schemaVersion":2, "mediaType":IMAGE_MANIFEST,
            "config":descriptor(configuration, "application/vnd.oci.image.config.v1+json"),
            "layers":[descriptor(layer, "application/vnd.oci.image.layer.v1.tar")],
        }))
        .unwrap();
        let target = descriptor(&manifest, IMAGE_MANIFEST);
        for (descriptor_size, layer_contents, failure) in [
            (manifest.len(), layer.as_slice(), None),
            (
                manifest.len() + 1,
                layer.as_slice(),
                Some("descriptor size"),
            ),
            (
                manifest.len(),
                b"filesystem byteX".as_slice(),
                Some("layer digest"),
            ),
        ] {
            let mut declaration = target.clone();
            declaration["size"] = json!(descriptor_size);
            let index =
                serde_json::to_vec(&json!({"schemaVersion":2, "manifests":[declaration]})).unwrap();
            let mut tar = tar::Builder::new(tempfile::tempfile().unwrap());
            for (name, data) in [
                (
                    "oci-layout".into(),
                    br#"{"imageLayoutVersion":"1.0.0"}"#.as_slice(),
                ),
                ("index.json".into(), index.as_slice()),
                (blob_path(&digest(&manifest)).unwrap(), &manifest),
                (blob_path(&digest(configuration)).unwrap(), configuration),
                (blob_path(&digest(layer)).unwrap(), layer_contents),
            ] {
                let mut header = tar::Header::new_ustar();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                tar.append_data(&mut header, name, data).unwrap();
            }
            let file = tar.into_inner().unwrap();
            let result = read(&file, 1024, &[]);
            if let Some(expected) = failure {
                assert!(result.err().unwrap().to_string().contains(expected));
            } else {
                let imports = result.unwrap();
                assert_eq!(imports.len(), 1);
                assert_eq!(imports[0].manifest, digest(&manifest));
            }
        }
    }

    #[test]
    fn archive_and_oci_manifest_share_the_layer_count_bound() {
        for count in [17, oci_stage::LAYERS_LIMIT, oci_stage::LAYERS_LIMIT + 1] {
            let mut builder = tar::Builder::new(tempfile::tempfile().unwrap());
            let config = b"{}";
            let name = format!("{}.json", hex(&Sha256::digest(config)));
            let layers = (0..count)
                .map(|i| format!("layer-{i}.tar"))
                .collect::<Vec<_>>();
            let metadata = serde_json::to_vec(&json!([{"Config":name,"Layers":layers}])).unwrap();
            for (name, bytes) in [
                (name.as_str(), config.as_slice()),
                ("manifest.json", metadata.as_slice()),
            ]
            .into_iter()
            .chain(
                layers
                    .iter()
                    .map(|name| (name.as_str(), b"layer".as_slice())),
            ) {
                let mut header = tar::Header::new_ustar();
                header.set_size(bytes.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, name, bytes).unwrap();
            }
            let mut file = builder.into_inner().unwrap();
            file.rewind().unwrap();
            let result = read(&file, 1024 * 1024, &[]);
            if count > oci_stage::LAYERS_LIMIT {
                assert!(result.err().unwrap().to_string().contains("layer count"));
                continue;
            }
            let imported = result.unwrap();
            assert_eq!(imported.len(), 1);
            let imported = &imported[0];
            let root = tempfile::tempdir().unwrap();
            let canonical_root = root.path().canonicalize().unwrap();
            let blobs = canonical_root.join("blobs/sha256");
            std::fs::create_dir_all(&blobs).unwrap();
            let manifest = imported.manifest.strip_prefix("sha256:").unwrap();
            let mut output = File::create(blobs.join(manifest)).unwrap();
            imported.blobs[&imported.manifest]
                .copy_to(&mut output)
                .unwrap();
            assert_eq!(
                oci_stage::read_manifest(&canonical_root, &imported.manifest)
                    .unwrap()
                    .layers
                    .len(),
                count
            );
        }
    }

    #[test]
    fn gzip_requires_a_complete_verified_stream() {
        use flate2::{write::GzEncoder, Compression};

        let root = tempfile::tempdir().unwrap();
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        let bytes = b"uncompressed Docker archive";
        encoder.write_all(bytes).unwrap();
        let gzip = encoder.finish().unwrap();
        let mut input = tempfile::tempfile_in(root.path()).unwrap();

        input.write_all(bytes).unwrap();
        assert!(decompress(&input, root.path()).unwrap().is_none());

        input.set_len(0).unwrap();
        input.rewind().unwrap();
        input.write_all(&gzip).unwrap();
        let mut unpacked = decompress(&input, root.path()).unwrap().unwrap();
        let mut actual = Vec::new();
        unpacked.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, bytes);

        input.set_len(gzip.len() as u64 - 1).unwrap();
        assert!(decompress(&input, root.path()).is_err());
    }

    #[test]
    fn large_image_layers_are_file_backed_and_respect_ingest_budget() {
        let size = 65 * 1024 * 1024;
        let file = tempfile::tempfile().unwrap();
        let mut archive = tar::Builder::new(file);
        let config = b"{}";
        let name = format!("{}.json", hex(&Sha256::digest(config)));
        let metadata = serde_json::to_vec(&json!([{
            "Config": name, "RepoTags":["large:local"], "Layers":["layer.tar"]
        }]))
        .unwrap();
        for (name, bytes) in [
            (name.as_str(), config.as_slice()),
            ("manifest.json", metadata.as_slice()),
        ] {
            let mut header = tar::Header::new_ustar();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            archive.append_data(&mut header, name, bytes).unwrap();
        }
        let mut header = tar::Header::new_ustar();
        header.set_size(size);
        header.set_mode(0o644);
        header.set_cksum();
        archive
            .append_data(&mut header, "layer.tar", io::repeat(0).take(size))
            .unwrap();
        let mut file = archive.into_inner().unwrap();
        file.rewind().unwrap();
        let images = read(&file, size, &[]).unwrap();
        assert_eq!(images.len(), 1);
        assert!(images[0].blobs.values().any(
            |blob| matches!(blob, Blob::Extent { bytes, .. } if bytes.end - bytes.start == size)
        ));
        drop(images);
        file.rewind().unwrap();
        assert!(read(&file, size - 1, &[])
            .err()
            .unwrap()
            .to_string()
            .contains("ingest bound"));
    }
}
