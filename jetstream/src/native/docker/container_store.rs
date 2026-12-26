//! Container records owned by a managed Docker profile.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

use anyhow::{ensure, Context};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use conjet_launch_service::initial_files::{self, InitialFile};
use conjet_launch_service::spec::{mount_paths_overlap, valid_retained_layer_id, VolumeMount};

use super::{request, volume, CONTAINERS};

const FILE: &str = "containers.json";
const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) name: String,
    /// Pinned by the local client at creation. Never read grants from Docker JSON.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) project_binds: Vec<super::project_bind::Grant>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) replacement_name: Option<String>,
    pub(super) created: u64,
    #[serde(default)]
    pub(super) created_nanos: u32,
    pub(super) config: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) inherited_volume: Option<volume::Mounted>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) additional_inherited_volumes: Vec<volume::Mounted>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) initial_files: Vec<InitialFile>,
    pub(super) image: String,
    pub(super) generation: u64,
    pub(super) started_at: Option<String>,
    pub(super) exit_code: Option<i64>,
    #[serde(default)]
    pub(super) restart_count: u64,
    #[serde(default)]
    pub(super) manually_stopped: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) removing: bool,
}

pub(super) type Records = BTreeMap<String, Record>;

impl Record {
    pub(super) fn inherited_volumes(&self) -> impl Iterator<Item = &volume::Mounted> {
        self.inherited_volume
            .iter()
            .chain(&self.additional_inherited_volumes)
    }

    fn valid_inheritance(&self) -> bool {
        if self.inherited_volume.is_none() {
            return self.additional_inherited_volumes.is_empty();
        }
        let Ok(Some((_, read_only))) = volume::source(&self.config["HostConfig"]["VolumesFrom"])
        else {
            return false;
        };
        self.additional_inherited_volumes.len() < VolumeMount::MAX_MOUNTS
            && self.inherited_volumes().enumerate().all(|(index, volume)| {
                volume.valid_inherited()
                    && (!read_only || volume.mount.read_only)
                    && !self
                        .inherited_volumes()
                        .take(index)
                        .any(|other| mount_paths_overlap(&volume.mount.target, &other.mount.target))
            })
    }
}

pub(super) fn load(root: &Path) -> anyhow::Result<Records> {
    let path = root.join(FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Records::new()),
        result => result?,
    };
    let bytes = super::super::oci_stage::read_bounded(root, &path, LIMIT)?;
    let records =
        serde_json::from_slice::<Records>(&bytes).context("invalid container record file")?;
    ensure!(
        records.len() <= CONTAINERS,
        "container record count exceeds capacity"
    );
    let mut names = std::collections::BTreeSet::new();
    for (id, record) in &records {
        ensure!(valid_retained_layer_id(id), "invalid saved container ID");
        ensure!(
            request::name(&record.name) && names.insert(&record.name),
            "invalid or duplicate saved container name"
        );
        ensure!(
            record.replacement_name.as_deref().is_none_or(|name| {
                request::name(name)
                    && record.name.split_once('_').is_some_and(|(id, suffix)| {
                        id.len() == 12
                            && suffix == name
                            && id.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                    && record.started_at.is_none()
            }),
            "invalid saved Compose replacement"
        );
        ensure!(
            record.config.is_object()
                && record.config["Image"].is_string()
                && !record.image.is_empty()
                && record.image.len() <= 512,
            "invalid saved container configuration"
        );
        ensure!(record.valid_inheritance(), "invalid saved inherited volume");
        ensure!(
            initial_files::valid(&record.initial_files),
            "invalid saved initial files"
        );
        ensure!(
            record.created_nanos < 1_000_000_000,
            "invalid saved container creation timestamp"
        );
        ensure!(
            record
                .exit_code
                .is_none_or(|code| (0..=255).contains(&code))
                && record
                    .started_at
                    .as_ref()
                    .is_none_or(|time| time.len() <= 64),
            "invalid saved container lifecycle"
        );
    }
    Ok(records)
}

pub(super) fn save(root: &Path, records: &Records) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(records)?;
    ensure!(
        records.len() <= CONTAINERS && bytes.len() <= LIMIT,
        "container records exceed capacity"
    );
    atomic_write(root, FILE, &bytes)
}

pub(super) fn atomic_write(root: &Path, name: &str, bytes: &[u8]) -> anyhow::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(root.join(name))?;
    File::open(root)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn container_records_retain_identity_configuration_and_exit_state() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        assert!(load(&root).unwrap().is_empty());
        let id = "9".repeat(64);
        let record = Record {
            project_binds: Vec::new(),
            name: "owned".into(),
            replacement_name: None,
            created: 17,
            created_nanos: 123_456_789,
            config: json!({"Image":"tag:local"}),
            inherited_volume: None,
            additional_inherited_volumes: Vec::new(),
            initial_files: Vec::new(),
            image: format!("docker.io/library/alpine@sha256:{}", "a".repeat(64)),
            generation: 2,
            started_at: Some("2026-11-28T00:00:00Z".into()),
            exit_code: Some(143),
            restart_count: 0,
            manually_stopped: false,
            removing: false,
        };
        let mut records = Records::from([(id.clone(), record)]);
        save(&root, &records).unwrap();
        let restored = load(&root).unwrap().remove(&id).unwrap();
        assert_eq!(restored.name, "owned");
        assert_eq!(restored.config["Image"], "tag:local");
        assert_eq!(
            super::super::events::format_time(
                restored.created.try_into().unwrap(),
                restored.created_nanos
            )
            .unwrap(),
            "1970-01-01T00:00:17.123456789Z"
        );
        assert_eq!(restored.generation, 2);
        assert_eq!(restored.exit_code, Some(143));
        assert!(restored.inherited_volume.is_none());

        let mut legacy = serde_json::to_value(&records).unwrap();
        legacy[&id].as_object_mut().unwrap().remove("created_nanos");
        atomic_write(&root, FILE, &serde_json::to_vec(&legacy).unwrap()).unwrap();
        let restored_legacy = load(&root).unwrap().remove(&id).unwrap();
        assert_eq!(
            (restored_legacy.created, restored_legacy.created_nanos),
            (17, 0)
        );
        legacy[&id]["created_nanos"] = json!(1_000_000_000);
        atomic_write(&root, FILE, &serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert!(load(&root).is_err());

        records.insert("1".repeat(64), restored);
        save(&root, &records).unwrap();
        assert!(load(&root).is_err());
        save(&root, &Records::new()).unwrap();
        assert!(load(&root).unwrap().is_empty());
    }

    #[test]
    fn inherited_volume_record_is_independent_of_the_source_container() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let id = "8".repeat(64);
        let mut records = Records::from([(
            id.clone(),
            Record {
                project_binds: Vec::new(),
                name: "dependent".into(),
                replacement_name: None,
                created: 17,
                created_nanos: 0,
                config: json!({"Image":"tag:local","HostConfig":{"VolumesFrom":["removed:ro"]}}),
                inherited_volume: Some(volume::Mounted {
                    mount: conjet_launch_service::spec::VolumeMount {
                        name: "shared".into(),
                        inode: 42,
                        read_only: true,
                        docker_copy_up: Some(false),
                        target: "/data".into(),
                    },
                    anonymous: false,
                }),
                additional_inherited_volumes: Vec::new(),
                initial_files: Vec::new(),
                image: "tag:local".into(),
                generation: 0,
                started_at: None,
                exit_code: None,
                restart_count: 0,
                manually_stopped: false,
                removing: false,
            },
        )]);
        save(&root, &records).unwrap();
        let inherited = load(&root)
            .unwrap()
            .remove(&id)
            .unwrap()
            .inherited_volume
            .unwrap();
        assert_eq!(
            (inherited.mount.name.as_str(), inherited.mount.inode),
            ("shared", 42)
        );
        assert!(inherited.mount.read_only);

        let mut second = inherited;
        second.mount.target = "/archive".into();
        second.mount.name = "archived".into();
        second.mount.inode = 77;
        records
            .get_mut(&id)
            .unwrap()
            .additional_inherited_volumes
            .push(second);
        save(&root, &records).unwrap();
        let restored = load(&root).unwrap();
        let mounts = restored[&id].inherited_volumes().collect::<Vec<_>>();
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[1].mount.inode, 77);
        assert_eq!(mounts[1].mount.target, "/archive");
        records.get_mut(&id).unwrap().additional_inherited_volumes[0]
            .mount
            .target = "/data/b".into();
        save(&root, &records).unwrap();
        assert!(load(&root).is_err());
        records
            .get_mut(&id)
            .unwrap()
            .additional_inherited_volumes
            .clear();

        records
            .get_mut(&id)
            .unwrap()
            .inherited_volume
            .as_mut()
            .unwrap()
            .mount
            .inode = 0;
        save(&root, &records).unwrap();
        assert!(load(&root).is_err());
    }
}
