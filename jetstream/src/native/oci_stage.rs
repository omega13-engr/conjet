use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::docker::timing::Span;
use anyhow::{ensure, Context};
use base64::Engine;
use clap::Args;
use conjet_launch_service::handshake::{hex, unhex};
use conjet_launch_service::layer_format::{apply, archive, records, Tree};
use conjet_launch_service::layer_stream;
use conjet_launch_service::oci::{self, packed, Root};
use conjet_launch_service::startup_profile::{
    Operation as ProfileOperation, Reader as ProfileReader, Span as ProfileSpan,
};
use flate2::read::MultiGzDecoder;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) const METADATA_LIMIT: usize = 64 * 1024;
pub(super) const LAYER_BUDGET: usize = 40 * 1024 * 1024;
pub(super) const LAYERS_LIMIT: usize = 64;
pub(super) const DISK_COMPRESSED_BUDGET: u64 = packed::BYTE_LIMIT;

#[derive(Debug, Args)]
pub(super) struct Options {
    #[arg(long)]
    layout: PathBuf,
    #[arg(long)]
    manifest_digest: String,
    #[arg(long)]
    output: PathBuf,
    /// Stage verified file extents for the leased native disk image store.
    #[arg(long)]
    disk_package: bool,
}

#[derive(Deserialize)]
pub(super) struct Descriptor {
    #[serde(rename = "mediaType")]
    media_type: String,
    pub(super) size: usize,
    pub(super) digest: String,
}

#[derive(Deserialize)]
pub(super) struct Manifest {
    #[serde(rename = "mediaType")]
    pub(super) media_type: Option<String>,
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    pub(super) config: Descriptor,
    pub(super) layers: Vec<Descriptor>,
}

pub(super) fn open_bounded(root: &Path, path: &Path, bound: u64) -> anyhow::Result<File> {
    ensure!(
        path.starts_with(root) && path.canonicalize()? == path,
        "invalid OCI blob path"
    );
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= bound,
        "OCI blob exceeds its byte bound or is not a file"
    );
    Ok(file)
}

pub(super) fn read_bounded(root: &Path, path: &Path, bound: usize) -> anyhow::Result<Vec<u8>> {
    let file = open_bounded(root, path, bound as u64)?;
    let mut bytes = Vec::new();
    file.take(bound as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= bound, "OCI blob exceeds its byte bound");
    Ok(bytes)
}

pub(super) fn blob(root: &Path, digest: &str, bound: usize) -> anyhow::Result<Vec<u8>> {
    let suffix = digest
        .strip_prefix("sha256:")
        .context("expected a SHA-256 OCI digest")?;
    let expected = unhex::<32>(suffix)?;
    let bytes = read_bounded(root, &root.join("blobs/sha256").join(suffix), bound)?;
    ensure!(
        Sha256::digest(&bytes)[..] == expected,
        "OCI blob digest mismatch"
    );
    Ok(bytes)
}

fn read_descriptor(root: &Path, descriptor: &Descriptor, bound: usize) -> anyhow::Result<Vec<u8>> {
    ensure!(
        descriptor.size <= bound,
        "OCI descriptor exceeds its byte budget"
    );
    let bytes = blob(root, &descriptor.digest, descriptor.size)?;
    ensure!(
        descriptor.size == bytes.len(),
        "OCI descriptor size mismatch"
    );
    Ok(bytes)
}

fn process_metadata(config: &Value) -> anyhow::Result<Value> {
    let process = config["config"]
        .as_object()
        .context("missing OCI process config")?;
    let mut defaults = json!({});
    if let Some(signal) = process.get("StopSignal").and_then(Value::as_str) {
        defaults["StopSignal"] = json!(signal);
    }
    for key in ["Entrypoint", "Cmd", "Env"] {
        defaults[key] = match process.get(key) {
            None | Some(Value::Null) => json!([]),
            Some(value) if value.is_array() => value.clone(),
            _ => anyhow::bail!("invalid OCI process {key}"),
        };
    }
    for (key, fallback) in [("WorkingDir", "/"), ("User", "")] {
        defaults[key] = match process.get(key) {
            None | Some(Value::Null) => json!(fallback),
            Some(Value::String(value)) if value.is_empty() => json!(fallback),
            Some(Value::String(value)) => json!(value),
            _ => anyhow::bail!("invalid OCI process {key}"),
        };
    }
    Ok(defaults)
}

pub(super) fn read_manifest(layout: &Path, manifest_digest: &str) -> anyhow::Result<Manifest> {
    parse_manifest(&blob(layout, manifest_digest, METADATA_LIMIT)?)
}

pub(super) fn parse_manifest(bytes: &[u8]) -> anyhow::Result<Manifest> {
    let manifest: Manifest = serde_json::from_slice(bytes)?;
    ensure!(
        manifest.schema_version == 2
            && (1..=LAYERS_LIMIT).contains(&manifest.layers.len())
            && matches!(
                manifest.config.media_type.as_str(),
                "application/vnd.oci.image.config.v1+json"
                    | "application/vnd.docker.container.image.v1+json"
            ),
        "expected a bounded OCI image manifest"
    );
    Ok(manifest)
}

#[derive(Clone, Copy)]
pub(super) enum ImageUse {
    Native,
    Archive,
    Registry(super::docker::LinuxPlatform),
}

impl ImageUse {
    fn verify_platform(self, config: &Value) -> anyhow::Result<&'static str> {
        use super::docker::LinuxPlatform;

        let platform = match (self, config["architecture"].as_str()) {
            (Self::Registry(platform), _) => platform,
            (_, Some("arm64")) => return Ok(LinuxPlatform::Arm64.name()),
            (Self::Archive, Some("amd64")) => LinuxPlatform::Amd64,
            _ => anyhow::bail!("unsupported OCI architecture for this image operation"),
        };
        ensure!(
            platform.matches(config),
            "OCI config does not match the specified platform {}",
            platform.name()
        );
        Ok(platform.name())
    }
}

fn verify_metadata(
    layout: &Path,
    manifest_digest: &str,
    usage: ImageUse,
) -> anyhow::Result<(Manifest, Value)> {
    let manifest = read_manifest(layout, manifest_digest)?;
    let config: Value =
        serde_json::from_slice(&read_descriptor(layout, &manifest.config, METADATA_LIMIT)?)?;
    let platform = usage.verify_platform(&config)?;
    ensure!(
        config["os"] == "linux" && config["rootfs"]["type"] == "layers",
        "expected a layered Linux OCI rootfs"
    );
    let diff_ids = config["rootfs"]["diff_ids"]
        .as_array()
        .context("missing OCI diff IDs")?;
    ensure!(
        diff_ids.len() == manifest.layers.len(),
        "OCI layer and diff ID counts differ"
    );
    let receipt = json!({"config_digest":manifest.config.digest, "manifest_digest":manifest_digest,
                         "diff_ids":diff_ids, "layers":manifest.layers.iter().map(|layer| &layer.digest).collect::<Vec<_>>(),
                         "process":process_metadata(&config)?, "platform":platform});
    Ok((manifest, receipt))
}

fn verify(layout: &Path, manifest_digest: &str) -> anyhow::Result<(Root, Value)> {
    let (manifest, mut receipt) = verify_metadata(layout, manifest_digest, ImageUse::Native)?;
    let mut budget = LAYER_BUDGET;
    let mut compressed_budget = LAYER_BUDGET;
    let mut tree = Tree::new();
    let mut layers = Vec::new();
    for (index, descriptor) in manifest.layers.iter().enumerate() {
        let content = read_descriptor(layout, descriptor, compressed_budget)?;
        compressed_budget -= content.len();
        let layer = match descriptor.media_type.as_str() {
            "application/vnd.oci.image.layer.v1.tar" => content,
            "application/vnd.oci.image.layer.v1.tar+gzip"
            | "application/vnd.docker.image.rootfs.diff.tar.gzip" => {
                let mut bytes = Vec::new();
                MultiGzDecoder::new(content.as_slice())
                    .take(budget as u64 + 1)
                    .read_to_end(&mut bytes)?;
                bytes
            }
            _ => anyhow::bail!("unsupported OCI layer media type"),
        };
        ensure!(
            layer.len() <= budget,
            "OCI layers exceed the uncompressed byte budget"
        );
        ensure!(
            receipt["diff_ids"][index] == format!("sha256:{}", hex(&Sha256::digest(&layer))),
            "uncompressed OCI diff ID mismatch"
        );
        let len = layer.len();
        budget -= len;
        layers.push(layer);
        let entries = archive(
            &mut Cursor::new(&layers[index]),
            len as u64,
            index,
            oci::MAX_RECORDS,
            "",
        )?;
        apply(&mut tree, entries, oci::MAX_RECORDS)?;
    }
    let root = Root {
        config_digest: manifest.config.digest,
        records: records(&tree)
            .map(|(mut record, entry)| {
                if let Some(entry) = entry {
                    let range = entry.data.start as usize..entry.data.end as usize;
                    record.data = base64::engine::general_purpose::STANDARD
                        .encode(&layers[entry.layer][range]);
                }
                record
            })
            .collect(),
    };
    receipt["rootfs_entries"] = json!(root.records.len());
    Ok((root, receipt))
}

pub(super) fn digest_file(file: &mut File, size: u64) -> anyhow::Result<String> {
    let _hash = Span::new("", 0, "hash_file").bytes(size);
    file.rewind()?;
    let mut hash = Sha256::new();
    ensure!(
        io::copy(&mut file.take(size + 1), &mut hash)? == size,
        "OCI file size changed during verification"
    );
    file.rewind()?;
    Ok(hex(&hash.finalize()))
}

pub(super) struct DigestWriter<W> {
    output: W,
    hash: Sha256,
}

impl<W: Write> DigestWriter<W> {
    pub(super) fn new(output: W) -> Self {
        Self {
            output,
            hash: Sha256::new(),
        }
    }

    pub(super) fn finish(self) -> String {
        hex(&self.hash.finalize())
    }
}

impl<W: Write> Write for DigestWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let write = ProfileOperation::new("spool_write");
        let written = self.output.write(bytes)?;
        write.success(written as u64);
        let hash = ProfileOperation::new("diffid_hash");
        self.hash.update(&bytes[..written]);
        hash.success(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

fn open_layer<'a>(layout: &Path, descriptor: &'a Descriptor) -> anyhow::Result<(File, &'a str)> {
    let digest = descriptor
        .digest
        .strip_prefix("sha256:")
        .context("expected an OCI digest")?;
    unhex::<32>(digest)?;
    let source = open_bounded(
        layout,
        &layout.join("blobs/sha256").join(digest),
        descriptor.size as u64,
    )?;
    Ok((source, digest))
}

fn disk_layer(
    layout: &Path,
    workspace: &Path,
    descriptor: &Descriptor,
    budget: u64,
) -> anyhow::Result<(File, u64, String)> {
    let (mut source, digest) = open_layer(layout, descriptor)?;
    let blob_hash = ProfileSpan::new("blob_hash", &descriptor.digest, false);
    ensure!(
        digest_file(&mut source, descriptor.size as u64)? == digest,
        "OCI blob digest mismatch"
    );
    blob_hash.success(descriptor.size as u64);
    let source = ProfileReader(source, "source_read");
    let decode = ProfileSpan::new("decode_spool_diffid", &descriptor.digest, false);
    let _decode = Span::new(&descriptor.digest, 0, "layer_decompression_diffid")
        .bytes(descriptor.size as u64);
    let mut output = tempfile::tempfile_in(workspace)?;
    let mut verified = DigestWriter::new(&mut output);
    let size = match descriptor.media_type.as_str() {
        "application/vnd.oci.image.layer.v1.tar" => {
            io::copy(&mut source.take(budget + 1), &mut verified)?
        }
        "application/vnd.oci.image.layer.v1.tar+gzip"
        | "application/vnd.docker.image.rootfs.diff.tar.gzip" => {
            let decoder = MultiGzDecoder::new(BufReader::new(source));
            io::copy(&mut decoder.take(budget + 1), &mut verified)?
        }
        _ => anyhow::bail!("unsupported OCI layer media type"),
    };
    ensure!(
        size <= budget,
        "OCI layers exceed the uncompressed byte budget"
    );
    let diff_id = verified.finish();
    output.rewind()?;
    decode.success(size);
    Ok((output, size, diff_id))
}

fn write_disk_package(
    layout: &Path,
    manifest: &str,
    workspace: &Path,
) -> anyhow::Result<(String, Value)> {
    let (manifest, mut receipt) = verify_metadata(layout, manifest, ImageUse::Native)?;
    let mut compressed_budget = DISK_COMPRESSED_BUDGET;
    let mut budget = packed::BYTE_LIMIT;
    let mut tree = Tree::new();
    let mut layers = Vec::new();
    for (index, descriptor) in manifest.layers.iter().enumerate() {
        compressed_budget = compressed_budget
            .checked_sub(descriptor.size as u64)
            .context("OCI descriptor exceeds its disk byte budget")?;
        let (mut layer, size, diff_id) = disk_layer(layout, workspace, descriptor, budget)?;
        ensure!(
            receipt["diff_ids"][index] == format!("sha256:{diff_id}"),
            "uncompressed OCI diff ID mismatch"
        );
        budget -= size;
        let parse = Span::new(&descriptor.digest, 0, "layer_archive_parse").bytes(size);
        let entries = archive(
            &mut BufReader::new(&mut layer),
            size,
            index,
            packed::RECORD_LIMIT,
            &manifest.config.digest,
        )?;
        drop(parse);
        let _apply = Span::new(&descriptor.digest, 0, "layer_apply");
        apply(&mut tree, entries, packed::RECORD_LIMIT)?;
        layers.push(layer);
    }
    let flatten = Span::new(&manifest.config.digest, 0, "flatten_package");
    let mut package = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(workspace.join("package.cjoci"))?;
    let mut verified = DigestWriter::new(&mut package);
    packed::write_header(&mut verified, &manifest.config.digest, tree.len())?;
    for (record, entry) in records(&tree) {
        if let Some(entry) = entry {
            let layer = &mut layers[entry.layer];
            layer.seek(SeekFrom::Start(entry.data.start))?;
            packed::write_record(
                &mut verified,
                &record,
                layer,
                entry.data.end - entry.data.start,
            )?;
        } else {
            packed::write_record(&mut verified, &record, &mut io::empty(), 0)?;
        }
    }
    let sha256 = verified.finish();
    let size = package.metadata()?.len();
    package.rewind()?;
    packed::Index::read(&mut BufReader::new(&mut package), size)?;
    drop(flatten);
    let sync = Span::new(&manifest.config.digest, 0, "package_sync").bytes(size);
    package.sync_all()?;
    drop(sync);
    receipt["rootfs_entries"] = json!(tree.len());
    receipt["package_encoding"] = json!(oci::PackageEncoding::DiskV2);
    Ok((sha256, receipt))
}

pub(super) fn stage(options: Options, root: &Path) -> anyhow::Result<()> {
    let layout = options.layout.canonicalize()?;
    let parent = options
        .output
        .parent()
        .context("staging output lacks a parent")?
        .canonicalize()?;
    ensure!(
        layout.starts_with(root) && parent.starts_with(root),
        "OCI staging requires paths inside the native Docker root"
    );
    let name = options
        .output
        .file_name()
        .context("missing staging directory name")?;
    let output = parent.join(name);
    let package_sha256 = publish_with_encoding(
        &layout,
        &options.manifest_digest,
        &output,
        if options.disk_package {
            oci::PackageEncoding::DiskV2
        } else {
            oci::PackageEncoding::Json
        },
    )?;
    println!(
        "{}",
        json!({"output":output, "package_sha256":package_sha256,
                         "manifest_digest":options.manifest_digest})
    );
    Ok(())
}

/// Stream the original blobs directly into the shared verifier. Receipts need
/// metadata and extents only. The fallback package still needs seekable layers.
pub(super) fn publish_layer_receipt(
    layout: &Path,
    manifest_digest: &str,
    usage: ImageUse,
    output: &Path,
) -> anyhow::Result<()> {
    let _publish = Span::new(manifest_digest, 0, "layer_receipt_publication");
    let profile = super::docker::timing::Detail::new(manifest_digest);
    let metadata = ProfileSpan::new("manifest_config_validation", manifest_digest, false);
    let parent = output.parent().context("missing image output parent")?;
    let staged = tempfile::tempdir_in(parent)?;
    let (manifest, mut receipt) = verify_metadata(layout, manifest_digest, usage)?;
    metadata.success(0);
    let mut compressed = DISK_COMPRESSED_BUDGET;
    let mut budget = layer_stream::DECODED_IMAGE_LIMIT;
    let mut tree = Tree::new();
    for (index, descriptor) in manifest.layers.iter().enumerate() {
        compressed = compressed
            .checked_sub(descriptor.size as u64)
            .context("OCI descriptor exceeds its disk byte budget")?;
        let (source, _) = open_layer(layout, descriptor)?;
        let profile_parse =
            ProfileSpan::new("stream_archive_validation", &descriptor.digest, false);
        let parse = Span::new(&descriptor.digest, 0, "layer_stream_validation");
        let (entries, size) = layer_stream::inspect(
            source,
            layer_stream::Descriptor {
                blob: &descriptor.digest,
                diff_id: receipt["diff_ids"][index]
                    .as_str()
                    .context("invalid OCI diff ID")?,
                media_type: &descriptor.media_type,
                size: descriptor.size as u64,
                depth: index,
                config: &manifest.config.digest,
            },
            budget,
        )?;
        budget -= size;
        drop(parse.bytes(size));
        profile_parse.items_success(entries.len() as u64);
        let apply_profile = ProfileSpan::new("history_apply", &descriptor.digest, false);
        apply(&mut tree, entries, packed::RECORD_LIMIT)?;
        apply_profile.items_success(tree.len() as u64);
    }
    let metadata = ProfileSpan::new("root_metadata_validation", manifest_digest, false);
    let mut unpacked = 0u64;
    Root {
        config_digest: manifest.config.digest,
        records: records(&tree)
            .map(|(record, entry)| {
                if let Some(file) = entry {
                    unpacked += file.data.end - file.data.start;
                }
                record
            })
            .collect(),
    }
    .validate_disk_metadata()?;
    metadata.items_success(tree.len() as u64);
    let publication = ProfileSpan::new("receipt_serialize_sync_publish", manifest_digest, false);
    receipt["layer_store_version"] = json!(1);
    receipt["package_encoding"] = json!(oci::PackageEncoding::DiskV2);
    receipt["rootfs_entries"] = json!(tree.len());
    receipt["rootfs_bytes"] = json!(unpacked);
    let mut file = File::create(staged.path().join("receipt.json"))?;
    file.write_all(&serde_json::to_vec(&receipt)?)?;
    file.sync_all()?;
    File::open(layout.join("blobs/sha256"))?.sync_all()?;
    File::open(staged.path())?.sync_all()?;
    let source = std::ffi::CString::new(staged.path().as_os_str().as_bytes())?;
    let destination = std::ffi::CString::new(output.as_os_str().as_bytes())?;
    if unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(io::Error::last_os_error()).context("cannot publish layer receipt");
    }
    let _ = staged.keep();
    publication.success(0);
    profile.success();
    Ok(())
}

pub(super) fn publish_with_encoding(
    layout: &Path,
    manifest: &str,
    output: &Path,
    encoding: oci::PackageEncoding,
) -> anyhow::Result<String> {
    let _publish = Span::new(manifest, 0, "image_publication");
    let parent = output.parent().context("missing OCI output parent")?;
    let staged = tempfile::tempdir_in(parent)?;
    let write = |name: &str, data: &[u8]| -> std::io::Result<()> {
        let mut file = File::create(staged.path().join(name))?;
        file.write_all(data)?;
        file.sync_all()
    };
    let (package_sha256, mut receipt) = match encoding {
        oci::PackageEncoding::Json => {
            let (tree, receipt) = verify(layout, manifest)?;
            let package = serde_json::to_vec(&tree)?;
            Root::read(&package)?;
            write("package.json", &package)?;
            (hex(&Sha256::digest(&package)), receipt)
        }
        oci::PackageEncoding::DiskV2 => write_disk_package(layout, manifest, staged.path())?,
    };
    receipt["package_sha256"] = json!(package_sha256);
    write("receipt.json", &serde_json::to_vec(&receipt)?)?;
    let source = std::ffi::CString::new(staged.path().as_os_str().as_bytes())?;
    let destination = std::ffi::CString::new(output.as_os_str().as_bytes())?;
    // Exclusive rename publishes both complete outputs without replacing
    // a directory belonging to an earlier invocation.
    if unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) } != 0 {
        return Err(std::io::Error::last_os_error()).context("cannot publish staged OCI package");
    }
    let _ = staged.keep();
    Ok(package_sha256)
}

#[cfg(test)]
mod tests {
    use super::*;
    use conjet_launch_service::layer_format::Entry;
    use std::collections::BTreeMap;

    #[test]
    fn amd64_import_requires_a_supported_config_even_without_an_index() {
        use super::super::docker::LinuxPlatform;
        let mut config = json!({"os":"linux", "architecture":"amd64"});
        assert_eq!(
            ImageUse::Archive.verify_platform(&config).unwrap(),
            "linux/amd64"
        );
        assert!(ImageUse::Native.verify_platform(&config).is_err());
        assert!(ImageUse::Registry(LinuxPlatform::Arm64)
            .verify_platform(&config)
            .is_err());
        config["variant"] = json!("v3");
        assert!(ImageUse::Archive.verify_platform(&config).is_err());
        config["variant"] = json!("v1");
        assert!(ImageUse::Archive.verify_platform(&config).is_ok());
        config["os"] = json!("windows");
        assert!(ImageUse::Archive.verify_platform(&config).is_err());
    }

    #[test]
    fn digest_writer_hashes_only_bytes_accepted_by_a_short_writer() {
        struct ShortWriter(Vec<u8>);

        impl Write for ShortWriter {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                let count = data.len().min(3);
                self.0.extend_from_slice(&data[..count]);
                Ok(count)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let mut output = ShortWriter(Vec::new());
        let mut verified = DigestWriter::new(&mut output);
        verified.write_all(b"original contents").unwrap();
        assert_eq!(
            verified.finish(),
            hex(&Sha256::digest(b"original contents"))
        );
        assert_eq!(output.0, b"original contents");
    }

    fn read_layer(layer: &[u8]) -> anyhow::Result<BTreeMap<String, Entry>> {
        archive(
            &mut Cursor::new(layer),
            layer.len() as u64,
            0,
            oci::MAX_RECORDS,
            "",
        )
    }

    fn link_layer(fields: &[(&str, &[u8])]) -> Vec<u8> {
        let mut archive = tar::Builder::new(Vec::new());
        archive
            .append_pax_extensions(fields.iter().copied())
            .unwrap();
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_mode(0o755);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(0);
        header.set_link_name("placeholder").unwrap();
        archive
            .append_data(&mut header, "old-name", &[][..])
            .unwrap();
        archive.into_inner().unwrap()
    }

    #[test]
    fn distribution_setid_helpers_are_staged_without_privilege() {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, mode, gid) in [("usr/bin/chage", 0o2755, 42), ("usr/bin/passwd", 0o4755, 0)] {
            let mut header = tar::Header::new_ustar();
            header.set_mode(mode);
            header.set_uid(0);
            header.set_gid(gid);
            header.set_size(0);
            builder.append_data(&mut header, name, &[][..]).unwrap();
        }
        let entries = read_layer(&builder.into_inner().unwrap()).unwrap();
        assert_eq!(entries["usr/bin/chage"].mode, 0o755);
        assert_eq!(entries["usr/bin/chage"].gid, 42);
        assert_eq!(entries["usr/bin/passwd"].mode, 0o755);
    }

    #[test]
    fn local_pax_paths_override_the_immediately_following_member() {
        let entries = read_layer(&link_layer(&[
            ("path", b"etc/renamed"),
            ("linkpath", b"../bin/probe"),
        ]))
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries["etc/renamed"].target, "../bin/probe");
    }

    #[test]
    fn pax_cannot_override_ownership_or_bypass_root_path_validation() {
        for field in [
            ("uid", b"0".as_slice()),
            ("path", b"../outside".as_slice()),
            ("linkpath", b"../../outside".as_slice()),
        ] {
            assert!(read_layer(&link_layer(&[field])).is_err());
        }
        assert!(read_layer(&link_layer(&[("path", b"first"), ("path", b"second")])).is_err());
        let mut dangling = tar::Builder::new(Vec::new());
        dangling
            .append_pax_extensions([("path", b"unused".as_slice())])
            .unwrap();
        assert!(read_layer(&dangling.into_inner().unwrap()).is_err());
    }
}
