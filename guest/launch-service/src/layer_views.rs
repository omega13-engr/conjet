//! Boot-local read-only views over durable raw or opt-in EROFS layers;
//! recovery rebuilds views, and quota inventory never walks mounted union trees.
use crate::layer_store::Store;
use anyhow::{Context, ensure};
use std::ffi::CString;
use std::fs::{self, File};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

const DIRECTORY: &str = "/run/conjet/layer-views";

pub(crate) fn directory(chain: &str) -> anyhow::Result<PathBuf> {
    let suffix = chain
        .strip_prefix("sha256:")
        .context("invalid view identity")?;
    crate::handshake::unhex::<32>(suffix)?;
    Ok(Path::new(DIRECTORY).join(suffix))
}
fn owned_directory(path: &Path) -> anyhow::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o755))?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
        "invalid layer view directory"
    );
    Ok(())
}
fn mounted(path: &Path) -> anyhow::Result<bool> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(matches!(
        unsafe { stat.assume_init() }.f_type,
        0x794c7630 | 0xe0f5e1e2
    ))
}
pub(crate) fn publish(store: &Store, chain: &str) -> anyhow::Result<()> {
    let mut lowers = store.lower_roots(chain)?;
    let mut erofs = false;
    if store.erofs_enabled() {
        for lower in &mut lowers {
            let snapshot = lower.parent().context("missing snapshot directory")?;
            let identity = format!(
                "sha256:{}",
                snapshot
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("invalid snapshot identity")?
            );
            if let Some(mount) = crate::layer_erofs::mounts::attach(snapshot, &identity)? {
                *lower = mount;
                erofs = true;
            }
        }
    }
    if lowers.len() == 1 && !erofs {
        return Ok(());
    }
    owned_directory(Path::new(DIRECTORY))?;
    let view = directory(chain)?;
    owned_directory(&view)?;
    let root = view.join("root");
    owned_directory(&root)?;
    let links = view.join("hardlinks.json");
    let source = store.snapshot(chain)?.join("hardlinks.json");
    match symlink(&source, &links) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            ensure!(
                fs::read_link(&links)? == source,
                "invalid view hardlink metadata"
            );
        }
        Err(e) => return Err(e.into()),
    }
    if mounted(&root)? {
        return Ok(());
    }
    if lowers.len() == 1 {
        // A read-only OverlayFS without an upper requires at least two lowers.
        // The single EROFS lower is already immutable: bind it into the same
        // view layout used by the private writable workload overlay.
        let source = CString::new(lowers[0].as_os_str().as_bytes())?;
        let target = CString::new(root.as_os_str().as_bytes())?;
        let profile = crate::startup_profile::Span::new("readonly_view_bind", chain, false);
        if unsafe {
            libc::mount(
                source.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                libc::MS_BIND,
                std::ptr::null(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error().into());
        }
        profile.success(0);
        File::open(&view)?.sync_all()?;
        return Ok(());
    }
    let mut lower = Vec::new();
    for path in lowers {
        let text = path.to_str().context("invalid lower path")?;
        ensure!(!text.contains([':', ',', '\\']), "unsupported lower path");
        lower.push(text.to_owned());
    }
    let options = format!("lowerdir={},userxattr", lower.join(":"));
    ensure!(
        options.len() < 4096,
        "overlay lower options exceed kernel page bound"
    );
    let options = CString::new(options)?;
    let target = CString::new(root.as_os_str().as_bytes())?;
    let profile = crate::startup_profile::Span::new("readonly_view_mount", chain, false);
    let result = unsafe {
        libc::mount(
            c"overlay".as_ptr(),
            target.as_ptr(),
            c"overlay".as_ptr(),
            libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV,
            options.as_ptr().cast(),
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error().into());
    }
    profile.success(0);
    File::open(&view)?.sync_all()?;
    Ok(())
}
pub(crate) fn remove(chain: &str) -> anyhow::Result<()> {
    let view = directory(chain)?;
    let root = view.join("root");
    if !root.try_exists()? {
        return Ok(());
    }
    if mounted(&root)? {
        let target = CString::new(root.as_os_str().as_bytes())?;
        // Never lazily detach an active view: caller has already excluded pins.
        if unsafe { libc::umount2(target.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    fs::remove_dir_all(view)?;
    Ok(())
}

/// PID 1 calls this only after the supervisor/workloads are gone. Boot-local
/// mounts must release their backing files before the durable disk is unmounted.
pub(crate) fn reset() -> anyhow::Result<()> {
    match Path::new(DIRECTORY).read_dir() {
        Ok(entries) => {
            owned_directory(Path::new(DIRECTORY))?;
            for entry in entries {
                let entry = entry?;
                owned_directory(&entry.path())?;
                let chain = format!(
                    "sha256:{}",
                    entry
                        .file_name()
                        .to_str()
                        .context("invalid layer view name")?
                );
                remove(&chain)?;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    crate::layer_erofs::mounts::reset()
}
