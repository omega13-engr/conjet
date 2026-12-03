//! Derive physical layer-local changes from already validated logical history.
use crate::layer_format::{Entry, Tree};
use crate::oci::Kind;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub(crate) struct Plan {
    pub paths: BTreeSet<String>,
    pub whiteouts: BTreeSet<String>,
    pub opaque: BTreeSet<String>,
}

fn ancestors(paths: &mut BTreeSet<String>, path: &str) {
    for (index, _) in path.match_indices('/') {
        paths.insert(path[..index].to_owned());
    }
}

pub(crate) fn plan(parent: &Tree, merged: &Tree, entries: &BTreeMap<String, Entry>) -> Plan {
    let mut plan = Plan {
        paths: BTreeSet::new(),
        whiteouts: BTreeSet::new(),
        opaque: BTreeSet::new(),
    };
    for path in entries.keys() {
        if merged.contains_key(path) {
            plan.paths.insert(path.clone());
        }
        ancestors(&mut plan.paths, path);
        let (directory, name) = path.rsplit_once('/').unwrap_or(("", path));
        if name == ".wh..wh..opq" && !directory.is_empty() {
            plan.opaque.insert(directory.to_owned());
        } else if let Some(name) = name.strip_prefix(".wh.") {
            let target = if directory.is_empty() {
                name.to_owned()
            } else {
                format!("{directory}/{name}")
            };
            if merged
                .get(&target)
                .is_some_and(|entry| entry.kind == Kind::Directory)
            {
                plan.opaque.insert(target);
            }
        }
    }
    // Hide only the highest removed node. Root opacity is represented by these
    // bounded top-level whiteouts, avoiding a dependency on root xattr handling.
    for path in parent.keys().filter(|path| !merged.contains_key(*path)) {
        if path.match_indices('/').any(|(index, _)| {
            merged
                .get(&path[..index])
                .is_none_or(|entry| entry.kind != Kind::Directory)
        }) {
            continue;
        }
        plan.whiteouts.insert(path.clone());
        ancestors(&mut plan.paths, path);
    }
    // A newly created directory must never resurrect an older directory below
    // a replaced file or an earlier whiteout in the lower chain.
    for path in &plan.paths {
        if merged
            .get(path)
            .is_some_and(|entry| entry.kind == Kind::Directory)
            && parent
                .get(path)
                .is_none_or(|entry| entry.kind != Kind::Directory)
        {
            plan.opaque.insert(path.clone());
        }
    }
    plan.opaque.retain(|path| {
        merged
            .get(path)
            .is_some_and(|entry| entry.kind == Kind::Directory)
    });
    plan.paths.extend(plan.opaque.iter().cloned());
    // Materialize the complete affected hardlink group in this layer. Copy one
    // inode, then link its aliases locally; never add a link to a parent inode.
    let identities: BTreeSet<_> = plan
        .paths
        .iter()
        .filter_map(|path| merged.get(path))
        .filter(|entry| entry.kind == Kind::File)
        .map(|entry| Arc::as_ptr(entry) as usize)
        .collect();
    for (path, entry) in merged {
        if entry.kind == Kind::File && identities.contains(&(Arc::as_ptr(entry) as usize)) {
            plan.paths.insert(path.clone());
            ancestors(&mut plan.paths, path);
        }
    }
    plan.paths.retain(|path| merged.contains_key(path));
    plan.whiteouts.retain(|path| {
        !path
            .match_indices('/')
            .any(|(index, _)| plan.opaque.contains(&path[..index]))
    });
    plan
}

#[cfg(target_os = "linux")]
pub(crate) fn markers(plan: &Plan, root: &std::path::Path) -> anyhow::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    for path in &plan.whiteouts {
        let target = CString::new(root.join(path).as_os_str().as_bytes())?;
        let operation = crate::startup_profile::Operation::new("layer_whiteout");
        if unsafe { libc::mknod(target.as_ptr(), libc::S_IFCHR | 0o600, 0) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        operation.success(0);
    }
    for path in &plan.opaque {
        let target = CString::new(root.join(path).as_os_str().as_bytes())?;
        let operation = crate::startup_profile::Operation::new("layer_opaque");
        if unsafe {
            libc::setxattr(
                target.as_ptr(),
                c"user.overlay.opaque".as_ptr(),
                b"y".as_ptr().cast(),
                1,
                0,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        operation.success(0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layer_format;
    fn entry(kind: Kind, layer: usize, target: &str) -> Entry {
        Entry {
            mode: 0o755,
            uid: 0,
            gid: 0,
            kind,
            layer,
            data: 0..0,
            target: target.to_owned(),
        }
    }
    fn history(rows: &[(&str, Kind, &str)], layer: usize) -> BTreeMap<String, Entry> {
        rows.iter()
            .map(|(path, kind, target)| (path.to_string(), entry(*kind, layer, target)))
            .collect()
    }
    #[test]
    fn layer_delta_whiteout_opacity_types_and_inherited_alias_group() {
        let mut parent = Tree::new();
        layer_format::apply(
            &mut parent,
            history(
                &[
                    ("dir/old", Kind::File, ""),
                    ("dir/kept", Kind::File, ""),
                    ("gone/child", Kind::File, ""),
                    ("flip/old", Kind::File, ""),
                    ("base", Kind::File, ""),
                    ("existing-alias", Kind::Hardlink, "base"),
                    ("newdir", Kind::File, ""),
                ],
                0,
            ),
            100,
        )
        .unwrap();
        let entries = history(
            &[
                ("dir/.wh..wh..opq", Kind::File, ""),
                ("dir/new", Kind::File, ""),
                (".wh.gone", Kind::File, ""),
                ("flip", Kind::Symlink, "base"),
                ("newdir", Kind::Directory, ""),
                ("newdir/child", Kind::File, ""),
                ("new-alias", Kind::Hardlink, "existing-alias"),
            ],
            1,
        );
        let mut merged = parent.clone();
        layer_format::apply(&mut merged, entries.clone(), 100).unwrap();
        let plan = plan(&parent, &merged, &entries);
        assert_eq!(plan.whiteouts, BTreeSet::from(["gone".to_owned()]));
        assert_eq!(
            plan.opaque,
            BTreeSet::from(["dir".to_owned(), "newdir".to_owned()])
        );
        for name in ["base", "existing-alias", "new-alias"] {
            assert!(plan.paths.contains(name));
        }
        assert!(!plan.paths.contains("dir/old"));
        assert!(!plan.whiteouts.contains("flip/old"));
        assert!(parent.contains_key("dir/old"));
        assert!(Arc::ptr_eq(&merged["base"], &merged["new-alias"]));
    }
    #[test]
    fn layer_delta_root_opacity_and_recreated_directory_hide_older_names() {
        let mut parent = Tree::new();
        layer_format::apply(
            &mut parent,
            history(&[("dir/old", Kind::File, ""), ("other", Kind::File, "")], 0),
            100,
        )
        .unwrap();
        for rows in [
            vec![
                (".wh..wh..opq", Kind::File, ""),
                ("dir/new", Kind::File, ""),
            ],
            vec![(".wh.dir", Kind::File, ""), ("dir/new", Kind::File, "")],
        ] {
            let entries = history(&rows, 1);
            let mut merged = parent.clone();
            layer_format::apply(&mut merged, entries.clone(), 100).unwrap();
            let plan = plan(&parent, &merged, &entries);
            assert!(plan.opaque.contains("dir") || plan.whiteouts.contains("dir/old"));
            assert!(plan.paths.contains("dir/new"));
            assert!(!merged.contains_key("dir/old"));
            if rows[0].0 == ".wh..wh..opq" {
                assert!(plan.whiteouts.contains("other"));
            }
        }
    }
}
