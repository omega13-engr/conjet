//! Shared bounded OCI tar parsing and filesystem history semantics.
use crate::oci::{self, Kind, Record};
use anyhow::{Context, ensure};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::sync::Arc;

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub kind: Kind,
    pub layer: usize,
    pub data: Range<u64>,
    pub target: String,
}

pub type Tree = BTreeMap<String, Arc<Entry>>;

fn text_path(bytes: &[u8], directory: bool) -> anyhow::Result<String> {
    let raw = std::str::from_utf8(bytes).context("invalid rootfs path encoding")?;
    let raw = if directory {
        raw.trim_end_matches('/')
    } else {
        raw
    };
    let path = raw.strip_prefix("./").unwrap_or(raw);
    ensure!(oci::root_path(path), "invalid rootfs entry path");
    Ok(path.to_owned())
}

#[derive(Default)]
struct PaxPaths {
    pub path: Option<Vec<u8>>,
    pub link: Option<Vec<u8>>,
}

fn pax_paths(mut bytes: &[u8]) -> anyhow::Result<PaxPaths> {
    let mut paths = PaxPaths::default();
    ensure!(!bytes.is_empty(), "empty OCI PAX header");
    while !bytes.is_empty() {
        let separator = bytes
            .iter()
            .position(|byte| *byte == b' ')
            .context("invalid OCI PAX length")?;
        let length = std::str::from_utf8(&bytes[..separator])?;
        ensure!(
            !length.is_empty() && length.bytes().all(|byte| byte.is_ascii_digit()),
            "invalid OCI PAX length"
        );
        let length: usize = length.parse()?;
        ensure!(
            length > separator + 1 && length <= bytes.len(),
            "invalid OCI PAX record size"
        );
        let record = bytes[separator + 1..length]
            .strip_suffix(b"\n")
            .context("missing OCI PAX record terminator")?;
        let equals = record
            .iter()
            .position(|byte| *byte == b'=')
            .context("missing OCI PAX field value")?;
        let (key, value) = (&record[..equals], &record[equals + 1..]);
        ensure!(
            !value.is_empty() && value.len() <= 1024 && !value.contains(&0),
            "invalid OCI PAX path"
        );
        let slot = match key {
            b"path" => &mut paths.path,
            b"linkpath" => &mut paths.link,
            _ => anyhow::bail!("unsupported OCI PAX field"),
        };
        ensure!(
            slot.replace(value.to_vec()).is_none(),
            "duplicate OCI PAX field"
        );
        bytes = &bytes[length..];
    }
    Ok(paths)
}

pub fn archive(
    source: &mut (impl Read + Seek),
    length: u64,
    layer: usize,
    limit: usize,
    disk_image: &str,
) -> anyhow::Result<BTreeMap<String, Entry>> {
    let mut tar = tar::Archive::new(source);
    let (entries, mut end) = members(
        tar.entries_with_seek()?,
        length,
        layer,
        limit,
        disk_image,
        |_, _| Ok(()),
    )?;
    ensure!(
        length.is_multiple_of(512) && length - end >= 1024,
        "malformed OCI tar trailer"
    );
    let source = tar.into_inner();
    source.seek(SeekFrom::Start(end))?;
    let mut buffer = [0; 8192];
    while end < length {
        let chunk = (length - end).min(buffer.len() as u64) as usize;
        source.read_exact(&mut buffer[..chunk])?;
        ensure!(
            buffer[..chunk].iter().all(|byte| *byte == 0),
            "malformed OCI tar trailer"
        );
        end += chunk as u64;
    }
    Ok(entries)
}

fn members<R: Read>(
    source: tar::Entries<'_, R>,
    length: u64,
    layer: usize,
    limit: usize,
    disk_image: &str,
    mut payload: impl FnMut(&Entry, &mut dyn Read) -> anyhow::Result<()>,
) -> anyhow::Result<(BTreeMap<String, Entry>, u64)> {
    let mut entries = BTreeMap::new();
    let mut end = 0;
    let mut root_seen = false;
    let mut extended = None;
    for entry in source.raw(true) {
        let mut entry = entry?;
        let header = entry.header();
        let file_type = header.entry_type();
        ensure!(
            entry.raw_file_position() <= length && entry.size() <= length,
            "OCI tar member exceeds layer size"
        );
        end = entry.raw_file_position() + entry.size().div_ceil(512) * 512;
        ensure!(end <= length, "truncated OCI tar padding");
        if file_type == tar::EntryType::XHeader {
            ensure!(
                extended.is_none() && entry.size() <= 4096,
                "invalid OCI PAX header sequence or size"
            );
            let mut payload = Vec::new();
            entry.read_to_end(&mut payload)?;
            ensure!(
                payload.len() == entry.size() as usize,
                "truncated OCI PAX header"
            );
            extended = Some(pax_paths(&payload)?);
            continue;
        }
        let kind = match file_type {
            tar::EntryType::Regular => Kind::File,
            tar::EntryType::Directory => Kind::Directory,
            tar::EntryType::Symlink => Kind::Symlink,
            tar::EntryType::Link => Kind::Hardlink,
            _ => anyhow::bail!("unsupported OCI tar entry type"),
        };
        let extended = extended.take().unwrap_or_default();
        let raw = extended
            .path
            .map(std::borrow::Cow::Owned)
            .unwrap_or_else(|| entry.path_bytes());
        let mode = header.mode()?;
        let uid = u32::try_from(header.uid()?)?;
        let gid = u32::try_from(header.gid()?)?;
        if kind == Kind::Directory && matches!(raw.as_ref(), b"." | b"./") {
            ensure!(
                !root_seen
                    && extended.link.is_none()
                    && entry.size() == 0
                    && mode == 0o755
                    && uid == 0
                    && gid == 0,
                "unsupported OCI root directory metadata"
            );
            root_seen = true;
            continue;
        }
        let path = text_path(&raw, kind == Kind::Directory)?;
        // Unprivileged images may contain distribution helpers installed set-ID.
        // Keep the executable and its normal permissions, without granting that
        // privilege in the staged root. Preserve the verified worker exception.
        let mode = if matches!(kind, Kind::File | Kind::Hardlink)
            && !oci::allowed_mode(kind, &path, mode, uid, gid, disk_image)
        {
            mode & !0o6000
        } else {
            mode
        };
        ensure!(
            oci::allowed_mode(kind, &path, mode, uid, gid, disk_image)
                && uid <= 65535
                && gid <= 65535,
            "unsafe OCI mode or ownership for {path:?} (mode {mode:o}, uid {uid}, gid {gid})"
        );
        let link = extended
            .link
            .map(std::borrow::Cow::Owned)
            .or_else(|| entry.link_name_bytes());
        let target = match kind {
            Kind::Symlink => {
                let target =
                    std::str::from_utf8(link.as_deref().context("missing OCI symlink target")?)?;
                ensure!(
                    oci::rooted_symlink(&path, target),
                    "OCI symlink target escapes the guest root"
                );
                target.to_owned()
            }
            Kind::Hardlink => text_path(
                link.as_deref().context("missing OCI hard link target")?,
                false,
            )?,
            _ => {
                ensure!(link.is_none(), "unexpected OCI link target");
                String::new()
            }
        };
        let data = if kind == Kind::File {
            let start = entry.raw_file_position();
            start..start + entry.size()
        } else {
            ensure!(entry.size() == 0, "unexpected OCI tar payload");
            0..0
        };
        ensure!(
            entries.len() < limit && !entries.contains_key(&path),
            "duplicate or too many OCI tar entries"
        );
        let node = Entry {
            mode,
            uid,
            gid,
            kind,
            layer,
            data,
            target,
        };
        if node.kind == Kind::File {
            payload(&node, &mut entry)?;
        }
        entries.insert(path, node);
    }
    ensure!(extended.is_none(), "unattached OCI PAX header");
    Ok((entries, end))
}

/// Sequential counterpart of `archive`; both use exactly the same member policy.
/// Payload callbacks must only write private flat files, never archive paths.
pub fn archive_stream(
    source: &mut impl Read,
    byte_limit: u64,
    layer: usize,
    limit: usize,
    disk_image: &str,
    payload: impl FnMut(&Entry, &mut dyn Read) -> anyhow::Result<()>,
) -> anyhow::Result<(BTreeMap<String, Entry>, u64)> {
    struct Counted<R> {
        source: R,
        bytes: u64,
    }
    impl<R: Read> Read for Counted<R> {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            let n = self.source.read(bytes)?;
            self.bytes += n as u64;
            Ok(n)
        }
    }
    let mut tar = tar::Archive::new(Counted { source, bytes: 0 });
    let (entries, end) = members(
        tar.entries()?,
        byte_limit,
        layer,
        limit,
        disk_image,
        payload,
    )?;
    let mut source = tar.into_inner();
    // tar validates the first all-zero header. Inspect every remaining byte;
    // concatenated archives and non-zero trailing data are not accepted.
    let mut buffer = [0; 8192];
    loop {
        let n = source.read(&mut buffer)?;
        ensure!(source.bytes <= byte_limit, "decoded archive exceeds bound");
        if n == 0 {
            break;
        }
        ensure!(
            buffer[..n].iter().all(|byte| *byte == 0),
            "malformed OCI tar trailer"
        );
    }
    ensure!(
        source.bytes.is_multiple_of(512) && source.bytes.saturating_sub(end) >= 1024,
        "malformed OCI tar trailer"
    );
    Ok((entries, source.bytes))
}

fn parent(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn is_under(path: &str, directory: &str) -> bool {
    directory.is_empty()
        || path
            .strip_prefix(directory)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn parents(tree: &mut Tree, path: &str) -> anyhow::Result<()> {
    for (index, _) in path.match_indices('/') {
        let prefix = &path[..index];
        let entry = tree.entry(prefix.to_owned()).or_insert_with(|| {
            Arc::new(Entry {
                mode: 0o755,
                uid: 0,
                gid: 0,
                kind: Kind::Directory,
                layer: 0,
                data: 0..0,
                target: String::new(),
            })
        });
        ensure!(
            entry.kind == Kind::Directory,
            "OCI entry traverses a non-directory"
        );
    }
    Ok(())
}

pub fn apply(
    tree: &mut Tree,
    mut layer: BTreeMap<String, Entry>,
    limit: usize,
) -> anyhow::Result<()> {
    for (path, entry) in &layer {
        let (directory, name) = parent(path);
        let Some(whiteout) = name.strip_prefix(".wh.") else {
            continue;
        };
        ensure!(
            entry.kind == Kind::File && entry.data.is_empty(),
            "malformed OCI whiteout"
        );
        for (index, _) in path.match_indices('/') {
            let prefix = &path[..index];
            if let Some(ancestor) = layer
                .get(prefix)
                .map(|node| node.kind)
                .or_else(|| tree.get(prefix).map(|node| node.kind))
            {
                ensure!(
                    ancestor == Kind::Directory,
                    "OCI whiteout traverses a non-directory"
                );
            }
        }
        if whiteout == ".wh..opq" {
            tree.retain(|existing, _| !is_under(existing, directory));
        } else {
            ensure!(
                oci::root_path(whiteout) && !whiteout.starts_with(".wh."),
                "invalid OCI whiteout target"
            );
            let target = if directory.is_empty() {
                whiteout.to_owned()
            } else {
                format!("{directory}/{whiteout}")
            };
            tree.retain(|existing, _| existing != &target && !is_under(existing, &target));
        }
    }
    layer.retain(|path, _| !parent(path).1.starts_with(".wh."));
    let mut links = Vec::new();
    for (path, entry) in layer {
        parents(tree, &path)?;
        if entry.kind != Kind::Directory {
            // BTreeMap orders each descendant subtree contiguously. Visiting
            // only that range preserves replacement semantics without scanning
            // every inherited path for every new regular file during replay.
            let prefix = format!("{path}/");
            loop {
                let descendant = tree
                    .range(prefix.clone()..)
                    .next()
                    .filter(|(key, _)| key.starts_with(&prefix))
                    .map(|(key, _)| key.clone());
                let Some(descendant) = descendant else { break };
                tree.remove(&descendant);
            }
        }
        if entry.kind == Kind::Hardlink {
            tree.remove(&path);
            links.push((path, entry.target));
        } else {
            tree.insert(path, Arc::new(entry));
        }
        ensure!(
            tree.len() + links.len() <= limit,
            "OCI rootfs exceeds its entry bound"
        );
    }
    // This subset accepts direct hard links to a regular entry and aliases
    // to already-resolved links. It rejects dangling links and cycles.
    while !links.is_empty() {
        let before = links.len();
        links.retain(|(path, target)| {
            if let Some(entry) = tree
                .get(target)
                .filter(|entry| entry.kind == Kind::File)
                .cloned()
            {
                tree.insert(path.clone(), entry);
                false
            } else {
                true
            }
        });
        ensure!(
            links.len() < before,
            "OCI hard link does not resolve to a regular file"
        );
    }
    Ok(())
}

pub fn records(tree: &Tree) -> impl Iterator<Item = (Record, Option<&Entry>)> {
    let mut targets = BTreeMap::new();
    tree.iter().map(move |(path, node)| {
        let mut kind = node.kind;
        let mut target = node.target.clone();
        let mut data = None;
        if kind == Kind::File {
            match targets.entry(Arc::as_ptr(node)) {
                std::collections::btree_map::Entry::Occupied(entry) => {
                    kind = Kind::Hardlink;
                    target = String::clone(entry.get());
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(path.clone());
                    data = Some(node.as_ref());
                }
            }
        }
        (
            Record {
                path: path.clone(),
                mode: node.mode,
                uid: node.uid,
                gid: node.gid,
                kind,
                target,
                data: String::new(),
            },
            data,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(kind: Kind, target: &str) -> Entry {
        Entry {
            mode: 0o755,
            uid: 0,
            gid: 0,
            kind,
            layer: 0,
            data: 0..0,
            target: target.into(),
        }
    }
    #[test]
    fn replacement_removes_only_slash_bounded_descendants() {
        for replacement in [Kind::File, Kind::Symlink, Kind::Hardlink] {
            let mut tree = Tree::new();
            for path in ["a", "a/sub"] {
                tree.insert(path.into(), Arc::new(entry(Kind::Directory, "")));
            }
            for path in ["a/sub/file", "a/file", "a.b", "a0", "ab/file", "target"] {
                tree.insert(path.into(), Arc::new(entry(Kind::File, "")));
            }
            apply(
                &mut tree,
                BTreeMap::from([("a".into(), entry(replacement, "target"))]),
                100,
            )
            .unwrap();
            assert!(!tree.contains_key("a/file"));
            assert!(!tree.contains_key("a/sub"));
            assert!(!tree.contains_key("a/sub/file"));
            for path in ["a", "a.b", "a0", "ab/file", "target"] {
                assert!(tree.contains_key(path));
            }
            if replacement == Kind::Hardlink {
                assert!(Arc::ptr_eq(&tree["a"], &tree["target"]));
            }
        }
    }
}
