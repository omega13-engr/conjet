//! Validated transport representation of one immutable OCI root.
use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::handshake::unhex;
use crate::spec::ID_MAP_WIDTH;

pub const MAX_RECORDS: usize = 4096;
pub const PACKAGE_LIMIT: u64 = 64 * 1024 * 1024;
pub const DISK_STORE_MARKER: &str = "/etc/conjet/native-image-store-disk";

macro_rules! ensure {
    ($condition:expr, $message:literal $(,)?) => {
        if !$condition {
            return Err(std::io::Error::other($message));
        }
    };
}

pub mod packed;

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageEncoding {
    #[default]
    Json,
    DiskV2,
}

impl PackageEncoding {
    pub fn byte_limit(self) -> u64 {
        match self {
            Self::Json => PACKAGE_LIMIT,
            Self::DiskV2 => packed::BYTE_LIMIT,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Root {
    pub config_digest: String,
    pub records: Vec<Record>,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Directory,
    File,
    Symlink,
    Hardlink,
}

pub fn mode_mask(kind: Kind) -> u32 {
    if kind == Kind::Directory {
        0o3777
    } else {
        0o1777
    }
}

pub fn allowed_mode(
    kind: Kind,
    path: &str,
    mode: u32,
    uid: u32,
    gid: u32,
    disk_image: &str,
) -> bool {
    mode & !mode_mask(kind) == 0
        || (crate::spec::approved_buildkit_config(disk_image)
            && kind == Kind::File
            && path == "usr/bin/fusermount3"
            && mode == 0o4755
            && uid == 0
            && gid == 0)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub path: String,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub data: String,
    pub target: String,
    pub kind: Kind,
}

pub fn rooted_symlink(path: &str, target: &str) -> bool {
    if target.is_empty() || target.len() > 1024 || target.contains('\0') {
        return false;
    }
    let mut depth = if target.starts_with('/') {
        0
    } else {
        path.matches('/').count()
    };
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." if depth == 0 => return false,
            ".." => depth -= 1,
            _ => depth += 1,
        }
    }
    true
}

pub fn root_path(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains('\0')
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

impl Root {
    pub fn link_groups(&self) -> BTreeMap<&str, Vec<&str>> {
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for record in &self.records {
            if record.kind == Kind::Hardlink {
                groups.entry(&record.target).or_default().push(&record.path);
            }
        }
        groups
    }

    pub fn read(bytes: &[u8]) -> std::io::Result<Self> {
        ensure!(
            bytes.len() as u64 <= PACKAGE_LIMIT,
            "OCI package exceeds its bound"
        );
        let root: Self = serde_json::from_slice(bytes)?;
        root.validate()
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn read_file(file: std::fs::File) -> std::io::Result<Self> {
        ensure!(
            file.metadata()?.len() <= PACKAGE_LIMIT,
            "OCI package exceeds its bound"
        );
        let root: Self = serde_json::from_reader(std::io::BufReader::new(file))?;
        root.validate()
    }

    /// Validate disk-layer metadata after the caller has verified blob/DiffID bytes.
    /// File contents stay in the content store, never in this metadata object.
    pub fn validate_disk_metadata(self) -> std::io::Result<Self> {
        ensure!(
            self.records.iter().all(|record| record.data.is_empty()),
            "disk metadata must not contain inline payloads"
        );
        self.validate_with_limit(packed::RECORD_LIMIT, true)
    }

    fn validate(self) -> std::io::Result<Self> {
        self.validate_with_limit(MAX_RECORDS, false)
    }

    fn validate_with_limit(self, max_records: usize, disk: bool) -> std::io::Result<Self> {
        let digest = self
            .config_digest
            .strip_prefix("sha256:")
            .ok_or_else(|| std::io::Error::other("invalid OCI image config digest"))?;
        unhex::<32>(digest).map_err(std::io::Error::other)?;
        ensure!(
            !self.records.is_empty() && self.records.len() <= max_records,
            "invalid OCI rootfs entry count"
        );
        // Merged roots can be verified once per layer during reconstruction.
        // This index is only for identity and parent lookups, never ordering.
        let mut types = HashMap::with_capacity(self.records.len());
        // The merged image can contain paths inherited from many small layers.
        let mut names_left = packed::NAME_BYTES_LIMIT;
        let disk_image = if disk {
            self.config_digest.as_str()
        } else {
            ""
        };
        for record in &self.records {
            ensure!(root_path(&record.path), "invalid OCI rootfs path");
            names_left = names_left
                .checked_sub(record.path.len() + record.target.len())
                .ok_or_else(|| {
                    std::io::Error::other("OCI rootfs path and link names exceed byte limit")
                })?;
            ensure!(
                allowed_mode(
                    record.kind,
                    &record.path,
                    record.mode,
                    record.uid,
                    record.gid,
                    disk_image
                ) && record.uid < ID_MAP_WIDTH
                    && record.gid < ID_MAP_WIDTH,
                "invalid OCI rootfs mode or ownership"
            );
            ensure!(
                types.insert(record.path.as_str(), record.kind).is_none(),
                "duplicate OCI rootfs entry"
            );
            ensure!(
                (record.kind == Kind::File || record.data.is_empty())
                    && (matches!(record.kind, Kind::Symlink | Kind::Hardlink)
                        || record.target.is_empty()),
                "invalid OCI rootfs entry payload"
            );
            if record.kind == Kind::Symlink {
                ensure!(
                    rooted_symlink(&record.path, &record.target),
                    "invalid OCI rootfs symlink"
                );
            }
        }
        for record in &self.records {
            if let Some((parent, _)) = record.path.rsplit_once('/') {
                ensure!(
                    types.get(parent) == Some(&Kind::Directory),
                    "OCI rootfs entry has a missing or non-directory parent"
                );
            }
            if record.kind == Kind::Hardlink {
                ensure!(
                    types.get(record.target.as_str()) == Some(&Kind::File),
                    "OCI hard link must refer to a regular file"
                );
                ensure!(
                    !crate::spec::approved_buildkit_config(disk_image)
                        || record.target != "usr/bin/fusermount3",
                    "pinned BuildKit helper cannot be aliased by a hard link"
                );
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate_mode(mode: u32, kind: Kind) -> bool {
        Root {
            config_digest: format!("sha256:{}", "af".repeat(32)),
            records: vec![Record {
                path: "home".into(),
                mode,
                uid: 1000,
                gid: 1000,
                kind,
                data: String::new(),
                target: String::new(),
            }],
        }
        .validate()
        .is_ok()
    }

    #[test]
    fn accepts_group_inheritance_only_on_directories() {
        assert!(validate_mode(0o2755, Kind::Directory));
        assert!(!validate_mode(0o2755, Kind::File));
        assert!(!validate_mode(0o4755, Kind::Directory));
        assert!(!validate_mode(0o4755, Kind::File));
    }

    #[test]
    fn buildkit_disk_mode_exception_keeps_exact_file_and_identity() {
        let digest = crate::spec::BUILDKIT_CONFIG;
        let path = "usr/bin/fusermount3";
        assert!(allowed_mode(Kind::File, path, 0o4755, 0, 0, digest));
        assert!(!allowed_mode(Kind::File, path, 0o4755, 0, 0, ""));
        assert!(!allowed_mode(Kind::File, path, 0o4755, 1000, 0, digest));
        assert!(!allowed_mode(Kind::File, "bin/copy", 0o4755, 0, 0, digest));
        assert!(!allowed_mode(Kind::File, path, 0o6755, 0, 0, digest));
    }
}
