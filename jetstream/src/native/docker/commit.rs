use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;

use anyhow::Context;
use conjet_launch_service::wire::{read_exec_stream, EXEC_STREAM_CHUNK};
use flate2::{write::GzEncoder, Compression};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{archive, events, Item, Owner, Rejected};
use crate::native::oci_stage;

pub(super) struct Options<'a> {
    pub(super) repository: Option<&'a str>,
    pub(super) tag: &'a str,
    pub(super) pause: bool,
    pub(super) author: &'a str,
    pub(super) message: &'a str,
    pub(super) changes: &'a [String],
    pub(super) config: Value,
}

const IMAGE_FIELDS: &[&str] = &[
    "User",
    "ExposedPorts",
    "Env",
    "Entrypoint",
    "Cmd",
    "Volumes",
    "WorkingDir",
    "Labels",
    "StopSignal",
    "Healthcheck",
    "ArgsEscaped",
    "Shell",
    "OnBuild",
];

impl Owner {
    pub(super) fn commit_container(
        &self,
        item: &Item,
        options: Options<'_>,
    ) -> Result<Value, Rejected> {
        let _control = item.control.lock().unwrap();
        let handle = super::workload_copy::archive_handle(item)?;
        let mut config = json!({});
        let mut tags = {
            let ledger = self.ledger.lock().unwrap();
            let mut tags = ledger.tags.clone();
            if let Some(repository) = options.repository {
                // Validate the name before freezing or reading the workload.
                tags.insert(repository, options.tag, String::new())?;
            }
            tags
        };
        merge_config(&mut config, &item.container.config);
        merge_config(&mut config, &options.config);
        for change in options.changes {
            change_config(&mut config, change)?;
        }

        let temporary = {
            let ledger = self.ledger.lock().unwrap();
            let store = self.image_store(&ledger)?;
            tempfile::tempfile_in(store.root())
                .map_err(|error| Rejected::internal(format!("stage commit layer: {error}")))?
        };
        let freeze = options.pause && !item.state().paused;
        if freeze {
            self.change_pause(item, true)?;
        }
        let snapshot = self.scoped_peer().and_then(|peer| {
            let source = peer
                .container_archive(&handle, true)
                .map_err(Rejected::guest)?;
            read_layer(source, temporary).map_err(|error| {
                Rejected::internal(format!("read container commit layer: {error:#}"))
            })
        });
        if freeze {
            self.change_pause(item, false)?;
        }
        let (layer, diff_id) = snapshot?;
        let size = layer
            .metadata()
            .map_err(|error| Rejected::internal(error.to_string()))?
            .len();

        let mut ledger = self.ledger.lock().unwrap();
        if ledger.closing || ledger.poisoned {
            return Err(Rejected(409, "native image store is unresolved".into()));
        }
        let store = self.image_store(&ledger)?;
        let base_digest = item.container.spec["image_digest"]
            .as_str()
            .unwrap_or_default();
        let base = store
            .list(&ledger.registry_images)
            .map_err(|error| Rejected::internal(error.to_string()))?
            .into_iter()
            .find(|image| image.metadata.config_digest == base_digest)
            .ok_or_else(|| Rejected(404, "container base image is not staged".into()))?;
        let created = events::daemon_time()?;
        let (import, id) = package(
            store.root(),
            &base.manifest,
            &layer,
            size,
            &diff_id,
            config,
            &options,
            &created,
        )
        .map_err(|error| Rejected::internal(format!("stage container commit image: {error:#}")))?;

        // Merge against the latest tags in case another operation published an
        // unrelated image while this snapshot was being transferred.
        tags.clone_from(&ledger.tags);
        if let Some(repository) = options.repository {
            tags.insert(repository, options.tag, import.reference())?;
        }
        store.import(vec![import]).map_err(|error| {
            Rejected::internal(format!("install container commit image: {error:#}"))
        })?;
        if let Err(error) = self.publish_tags(&mut ledger, tags) {
            ledger.poisoned = true;
            return Err(error);
        }
        Ok(json!({"Id": id}))
    }
}

fn merge_config(config: &mut Value, source: &Value) {
    for &key in IMAGE_FIELDS {
        if let Some(value) = source.get(key).filter(|value| !value.is_null()) {
            config[key] = value.clone();
        }
    }
}

fn change_config(config: &mut Value, change: &str) -> Result<(), Rejected> {
    let (instruction, arguments) = change
        .trim()
        .split_once(char::is_whitespace)
        .ok_or_else(|| Rejected::bad("invalid container commit change"))?;
    let arguments = arguments.trim_start();
    let (key, value) = arguments
        .split_once('=')
        .or_else(|| arguments.split_once(char::is_whitespace))
        .ok_or_else(|| Rejected::bad("expected a container commit key and value"))?;
    let value = value.trim_end();
    match instruction.to_ascii_uppercase().as_str() {
        "ENV" if valid_env_key(key) => {
            if !config["Env"].is_array() {
                config["Env"] = json!([]);
            }
            let environment = config["Env"].as_array_mut().expect("environment array");
            let assignment = json!(format!("{key}={value}"));
            if let Some(entry) = environment.iter_mut().find(|entry| {
                entry
                    .as_str()
                    .and_then(|entry| entry.split_once('='))
                    .is_some_and(|(name, _)| name == key)
            }) {
                *entry = assignment;
            } else {
                environment.push(assignment);
            }
        }
        "LABEL"
            if !key.is_empty()
                && key.len() <= 128
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-/".contains(&byte)) =>
        {
            if !config["Labels"].is_object() {
                config["Labels"] = json!({});
            }
            config["Labels"][key] = json!(value);
        }
        _ => {
            return Err(Rejected::bad(
                "unsupported native commit change instruction or key",
            ))
        }
    }
    Ok(())
}

fn valid_env_key(key: &str) -> bool {
    key.len() <= 128
        && key
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn read_layer(mut source: impl std::io::Read, output: File) -> anyhow::Result<(File, String)> {
    let mut encoder = GzEncoder::new(output, Compression::fast());
    let mut hash = Sha256::new();
    let mut bytes = [0; EXEC_STREAM_CHUNK];
    loop {
        let (kind, count) = read_exec_stream(&mut source, &mut bytes)?;
        match kind {
            1 => {
                hash.update(&bytes[..count]);
                encoder.write_all(&bytes[..count])?;
            }
            4 if bytes[0] == 0 => break,
            _ => anyhow::bail!("guest did not complete the commit layer"),
        }
    }
    Ok((encoder.finish()?, format!("sha256:{:x}", hash.finalize())))
}

fn package<'a>(
    root: &std::path::Path,
    base: &str,
    layer: &'a File,
    size: u64,
    diff_id: &str,
    config: Value,
    options: &Options<'_>,
    created: &str,
) -> anyhow::Result<(archive::Import<'a>, String)> {
    let description = oci_stage::read_manifest(root, base)?;
    let mut manifest: Value =
        serde_json::from_slice(&oci_stage::blob(root, base, oci_stage::METADATA_LIMIT)?)?;
    let mut metadata: Value = serde_json::from_slice(&oci_stage::blob(
        root,
        &description.config.digest,
        oci_stage::METADATA_LIMIT,
    )?)?;
    let mut settings = metadata["config"].clone();
    if !settings.is_object() {
        settings = json!({});
    }
    merge_config(&mut settings, &config);
    metadata["config"] = settings;
    metadata["created"] = json!(created);
    if !options.author.is_empty() {
        metadata["author"] = json!(options.author);
    }
    metadata["rootfs"]["diff_ids"]
        .as_array_mut()
        .context("base image has no layer identities")?
        .push(json!(diff_id));
    if !metadata["history"].is_array() {
        metadata["history"] = json!([]);
    }
    let mut history = json!({"created":created,"comment":options.message});
    if !options.author.is_empty() {
        history["author"] = json!(options.author);
    }
    metadata["history"]
        .as_array_mut()
        .expect("image history")
        .push(history);
    let config = serde_json::to_vec(&metadata)?;
    let id = format!("sha256:{:x}", Sha256::digest(&config));

    let file = layer.try_clone()?;
    let mut digest_input = file;
    let compressed = oci_stage::digest_file(&mut digest_input, size)?;
    let digest = format!("sha256:{compressed}");
    manifest["config"]["digest"] = json!(id);
    manifest["config"]["size"] = json!(config.len());
    manifest["layers"]
        .as_array_mut()
        .context("base manifest has no layers")?
        .push(json!({
            "mediaType":"application/vnd.oci.image.layer.v1.tar+gzip",
            "digest":digest,
            "size":size,
        }));
    let encoded = serde_json::to_vec(&manifest)?;
    let manifest = format!("sha256:{:x}", Sha256::digest(&encoded));
    let blobs = BTreeMap::from([
        (id.clone(), archive::Blob::Inline(config)),
        (manifest.clone(), archive::Blob::Inline(encoded)),
        (
            digest,
            archive::Blob::Extent {
                file: layer,
                bytes: 0..size,
            },
        ),
    ]);
    Ok((
        archive::Import {
            manifest,
            indexes: Vec::new(),
            blobs,
            tags: Vec::new(),
        },
        id,
    ))
}
