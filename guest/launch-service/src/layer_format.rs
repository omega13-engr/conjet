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
        TarBound::Exact(length),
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

// A seekable layer has a known length. A streaming import only knows
// how much of the image's decoded byte budget is still available.
enum TarBound {
    Exact(u64),
    Budget(u64),
}

fn members<R: Read>(
    source: tar::Entries<'_, R>,
    bound: TarBound,
    layer: usize,
    limit: usize,
    disk_image: &str,
    mut payload: impl FnMut(&Entry, &mut dyn Read) -> anyhow::Result<()>,
) -> anyhow::Result<(BTreeMap<String, Entry>, u64)> {
    let mut entries = BTreeMap::new();
    let mut names_left = oci::packed::NAME_BYTES_LIMIT;
    let mut end = 0;
    let mut root_seen = false;
    let mut extended = None;
    for entry in source.raw(true) {
        let mut entry = entry?;
        let header = entry.header();
        let file_type = header.entry_type();
        let payload_end = entry
            .raw_file_position()
            .checked_add(entry.size())
            .context("OCI tar member size overflow")?;
        end = payload_end
            .checked_next_multiple_of(512)
            .context("OCI tar padding overflow")?;
        match bound {
            TarBound::Exact(length) => {
                ensure!(payload_end <= length, "truncated OCI tar payload");
                ensure!(end <= length, "truncated OCI tar padding");
            }
            TarBound::Budget(remaining) => ensure!(
                end <= remaining,
                "decoded OCI image byte budget exceeded in layer {} (member ends at {end} bytes, {remaining} available)",
                layer + 1
            ),
        }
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
        let staged_mode = match kind {
            // Drop directory setuid at import. Keep setgid for group
            // inheritance and the sticky bit for shared directories.
            Kind::Directory => mode & !0o4000,
            // Strip set-ID from distribution helpers except the pinned worker.
            Kind::File | Kind::Hardlink
                if !oci::allowed_mode(kind, &path, mode, uid, gid, disk_image) =>
            {
                mode & !0o6000
            }
            _ => mode,
        };
        ensure!(
            oci::allowed_mode(kind, &path, staged_mode, uid, gid, disk_image)
                && uid < crate::spec::ID_MAP_WIDTH
                && gid < crate::spec::ID_MAP_WIDTH,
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
            start..payload_end
        } else {
            ensure!(entry.size() == 0, "unexpected OCI tar payload");
            0..0
        };
        // Validate the normalized name before handing the payload to the guest.
        // A repeated path in a later layer is a legal replacement.
        let count = entries.len();
        let slot = match entries.entry(path) {
            std::collections::btree_map::Entry::Occupied(slot) => {
                anyhow::bail!(
                    "duplicate OCI tar path {:?} in layer {}",
                    slot.key(),
                    layer + 1
                )
            }
            std::collections::btree_map::Entry::Vacant(slot) => slot,
        };
        ensure!(
            count < limit,
            "OCI tar entry limit of {limit} exceeded in layer {} at entry {}",
            layer + 1,
            count + 1
        );
        names_left = names_left
            .checked_sub(slot.key().len() + target.len())
            .with_context(|| {
                format!(
                    "OCI path and link names exceed byte limit in layer {}",
                    layer + 1
                )
            })?;
        let node = Entry {
            mode: staged_mode,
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
        slot.insert(node);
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
        TarBound::Budget(byte_limit),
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

fn remove_descendants(tree: &mut Tree, directory: &str) {
    use std::ops::Bound::{Included, Unbounded};

    if directory.is_empty() {
        tree.clear();
        return;
    }
    // Descendants are contiguous. A whole-tree scan per whiteout is
    // quadratic when a package manager removes thousands of files.
    let prefix = format!("{directory}/");
    while let Some((path, _)) = tree
        .range::<str, _>((Included(prefix.as_str()), Unbounded))
        .next()
    {
        if !path.starts_with(&prefix) {
            break;
        }
        tree.remove(&path.clone());
    }
}

fn parents(tree: &mut Tree, path: &str) -> anyhow::Result<()> {
    for (index, _) in path.match_indices('/') {
        let prefix = &path[..index];
        if let Some(entry) = tree.get(prefix) {
            ensure!(
                entry.kind == Kind::Directory,
                "OCI entry traverses a non-directory"
            );
        } else {
            tree.insert(
                prefix.to_owned(),
                Arc::new(Entry {
                    mode: 0o755,
                    uid: 0,
                    gid: 0,
                    kind: Kind::Directory,
                    layer: 0,
                    data: 0..0,
                    target: String::new(),
                }),
            );
        }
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
            remove_descendants(tree, directory);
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
            tree.remove(&target);
            remove_descendants(tree, &target);
        }
    }
    layer.retain(|path, _| !parent(path).1.starts_with(".wh."));
    let mut links = BTreeMap::new();
    for (path, entry) in layer {
        parents(tree, &path)?;
        if entry.kind != Kind::Directory
            && tree
                .get(&path)
                .is_some_and(|old| old.kind == Kind::Directory)
        {
            remove_descendants(tree, &path);
        }
        if entry.kind == Kind::Hardlink {
            tree.remove(&path);
            links.insert(path, entry.target);
        } else {
            tree.insert(path, Arc::new(entry));
        }
        ensure!(
            tree.len() + links.len() <= limit,
            "merged OCI rootfs exceeds the entry limit of {limit} (including implicit directories)"
        );
    }
    // Consume each pending link once, even for a long forward chain. A cycle
    // returns to an already removed name without reaching a regular file.
    let mut chain = Vec::new();
    while let Some((path, mut target)) = links.pop_first() {
        chain.push(path);
        while let Some((path, next)) = links.remove_entry(&target) {
            chain.push(path);
            target = next;
        }
        let file = tree
            .get(&target)
            .filter(|entry| entry.kind == Kind::File)
            .cloned()
            .context("OCI hard link does not resolve to a regular file")?;
        for path in chain.drain(..) {
            tree.insert(path, file.clone());
        }
    }
    Ok(())
}

pub fn records(tree: &Tree) -> impl Iterator<Item = (Record, Option<&Entry>)> {
    let mut targets = BTreeMap::new();
    tree.iter().map(move |(path, node)| {
        let mut kind = node.kind;
        let mut target = node.target.clone();
        let mut data = None;
        if kind == Kind::File && Arc::strong_count(node) == 1 {
            // A unique node cannot have an alias in this tree.
            data = Some(node.as_ref());
        } else if kind == Kind::File {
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

    fn files(names: impl IntoIterator<Item = String>) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        for name in names {
            let mut header = tar::Header::new_ustar();
            header.set_mode(0o644);
            header.set_uid(0);
            header.set_gid(0);
            header.set_size(0);
            tar.append_data(&mut header, name, std::io::empty())
                .unwrap();
        }
        tar.into_inner().unwrap()
    }

    fn directory_layer(mode: u32, uid: u64, gid: u64) -> Vec<u8> {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::Directory);
        header.set_mode(mode);
        header.set_uid(uid);
        header.set_gid(gid);
        header.set_size(0);
        tar.append_data(&mut header, "var/cache/data/", std::io::empty())
            .unwrap();
        tar.into_inner().unwrap()
    }

    #[test]
    fn decoded_budget_exhaustion_is_distinct_from_missing_payload_or_padding() {
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(1);
        tar.append_data(&mut header, "payload", &b"x"[..]).unwrap();
        let bytes = tar.into_inner().unwrap();
        for (length, expected) in [
            (512, "truncated OCI tar payload"),
            (513, "truncated OCI tar padding"),
        ] {
            let mut input = std::io::Cursor::new(&bytes[..length]);
            let error = archive(&mut input, length as u64, 2, 1, "").err().unwrap();
            assert_eq!(error.to_string(), expected);
            assert!(
                archive_stream(
                    &mut &bytes[..length],
                    bytes.len() as u64,
                    2,
                    1,
                    "",
                    |_, _| Ok(())
                )
                .is_err()
            );
        }
        let error = archive_stream(&mut bytes.as_slice(), 513, 2, 1, "", |_, _| {
            panic!("an over-budget payload must never be extracted")
        })
        .err()
        .unwrap();
        assert!(
            error
                .to_string()
                .contains("decoded OCI image byte budget exceeded in layer 3")
        );
    }

    #[test]
    fn directory_import_drops_only_setuid() {
        for (mode, expected, uid, gid) in [
            (0o7777, 0o3777, 0, 0),
            (0o4750, 0o750, 1000, 42),
            (0o2750, 0o2750, 1000, 42),
            (0o1777, 0o1777, 0, 0),
        ] {
            let bytes = directory_layer(mode, uid, gid);
            let len = bytes.len() as u64;
            let indexed = archive(&mut std::io::Cursor::new(&bytes), len, 0, 1, "").unwrap();
            let (streamed, _) = archive_stream(&mut bytes.as_slice(), len, 0, 1, "", |_, _| {
                panic!("directory must not deliver a payload")
            })
            .unwrap();
            for entries in [indexed, streamed] {
                let dir = &entries["var/cache/data"];
                assert!(dir.kind == Kind::Directory);
                assert_eq!(dir.mode, expected);
                assert_eq!((u64::from(dir.uid), u64::from(dir.gid)), (uid, gid));
            }
        }
    }

    #[test]
    fn directory_import_still_rejects_unknown_bits_and_unmapped_owners() {
        for (mode, uid, gid) in [(0o17777, 0, 0), (0o7777, 65536, 0), (0o7777, 0, 65536)] {
            let bytes = directory_layer(mode, uid, gid);
            let len = bytes.len() as u64;
            let error = archive(&mut std::io::Cursor::new(&bytes), len, 0, 1, "")
                .err()
                .unwrap();
            assert_eq!(
                error.to_string(),
                format!(
                    "unsafe OCI mode or ownership for \"var/cache/data\" (mode {mode:o}, uid {uid}, gid {gid})"
                )
            );
        }
    }

    #[test]
    fn disk_layers_and_merged_root_can_exceed_32k_entries() {
        let count = 32_769;
        let bytes = files((0..count).map(|i| format!("share/doc/{i}")));
        let mut input = bytes.as_slice();
        let (entries, length) = archive_stream(
            &mut input,
            bytes.len() as u64,
            0,
            oci::packed::RECORD_LIMIT,
            "",
            |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(length, bytes.len() as u64);
        assert_eq!(entries.len(), count);
        let mut tree = Tree::new();
        apply(&mut tree, entries, oci::packed::RECORD_LIMIT).unwrap();
        assert_eq!(tree.len(), count + 2);
        oci::Root {
            config_digest: format!("sha256:{}", "ab".repeat(32)),
            records: records(&tree).map(|(record, _)| record).collect(),
        }
        .validate_disk_metadata()
        .unwrap();
    }

    #[test]
    fn duplicate_and_count_failures_are_distinct_and_precede_payload_delivery() {
        for (last, expected) in [
            ("./first", "duplicate OCI tar path \"first\" in layer 3"),
            (
                "third",
                "OCI tar entry limit of 2 exceeded in layer 3 at entry 3",
            ),
        ] {
            let bytes = files(["first", "second", last].map(str::to_owned));
            let len = bytes.len() as u64;
            let error = archive(&mut std::io::Cursor::new(&bytes), len, 2, 2, "")
                .err()
                .unwrap();
            assert_eq!(error.to_string(), expected);
            let mut delivered = 0;
            let error = archive_stream(&mut bytes.as_slice(), len, 2, 2, "", |_, _| {
                delivered += 1;
                Ok(())
            })
            .err()
            .unwrap();
            assert_eq!(error.to_string(), expected);
            assert_eq!(delivered, 2);
        }
    }

    #[test]
    fn merged_limit_includes_implicit_parents_but_allows_replacements() {
        let mut tree = Tree::new();
        let layer = || BTreeMap::from([("a/file".into(), entry(Kind::File, ""))]);
        apply(&mut tree, layer(), 2).unwrap();
        apply(&mut tree, layer(), 2).unwrap();
        assert_eq!(tree.len(), 2);
        let extra = BTreeMap::from([("b/file".into(), entry(Kind::File, ""))]);
        assert!(
            apply(&mut tree, extra, 3)
                .unwrap_err()
                .to_string()
                .contains("merged OCI rootfs")
        );
    }

    #[test]
    fn forward_link_chains_preserve_one_payload_and_reject_cycles() {
        let mut tree = Tree::new();
        let mut layer = BTreeMap::from([("f1024".into(), entry(Kind::File, ""))]);
        for i in 0..1024 {
            layer.insert(
                format!("f{i:04}"),
                entry(Kind::Hardlink, &format!("f{:04}", i + 1)),
            );
        }
        apply(&mut tree, layer, 1025).unwrap();
        assert_eq!(tree.len(), 1025);
        assert_eq!(records(&tree).filter(|(_, file)| file.is_some()).count(), 1);
        assert!(Arc::ptr_eq(&tree["f0000"], &tree["f1024"]));
        let cycle = BTreeMap::from([
            ("x".into(), entry(Kind::Hardlink, "y")),
            ("y".into(), entry(Kind::Hardlink, "x")),
        ]);
        assert!(apply(&mut Tree::new(), cycle, 2).is_err());
    }

    #[test]
    fn whiteouts_remove_only_inherited_subtrees() {
        let mut tree = Tree::new();
        let mut base = BTreeMap::new();
        for path in ["a/old", "a.b/keep", "b/sub/old", "b/sub2/keep"] {
            base.insert(path.to_owned(), entry(Kind::File, ""));
        }
        apply(&mut tree, base, 20).unwrap();
        let layer = BTreeMap::from([
            ("a/.wh..wh..opq".into(), entry(Kind::File, "")),
            ("a/new".into(), entry(Kind::File, "")),
            ("b/.wh.sub".into(), entry(Kind::File, "")),
        ]);
        apply(&mut tree, layer, 20).unwrap();
        for path in ["a", "a/new", "a.b/keep", "b/sub2/keep"] {
            assert!(tree.contains_key(path));
        }
        assert!(!tree.contains_key("a/old"));
        assert!(!tree.contains_key("b/sub"));
        assert!(!tree.contains_key("b/sub/old"));
        let clear = BTreeMap::from([(".wh..wh..opq".into(), entry(Kind::File, ""))]);
        apply(&mut tree, clear, 20).unwrap();
        assert!(tree.is_empty());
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
