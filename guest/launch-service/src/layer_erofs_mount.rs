//! Boot-local EROFS mounts. Loop devices are read-only and autoclear; the
//! snapshot's existing leases exclude removal until every consumer is gone.
use anyhow::{Context, ensure};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const BASE: &str = "/run/conjet/erofs-lowers";
const MAGIC: u64 = 0xe0f5e1e2;

pub(crate) fn count() -> Option<usize> {
    use std::io::Read;
    let mut text = String::new();
    File::open("/proc/self/mountinfo")
        .ok()?
        .take(1024 * 1024 + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() > 1024 * 1024 {
        return None;
    }
    Some(
        text.lines()
            .filter(|line| {
                line.contains(" - erofs ")
                    && line.split_whitespace().nth(4).is_some_and(|p| {
                        p.starts_with(BASE) && p.as_bytes().get(BASE.len()) == Some(&b'/')
                    })
            })
            .count(),
    )
}

#[repr(C)]
struct LoopInfo {
    device: u64,
    inode: u64,
    rdevice: u64,
    offset: u64,
    size_limit: u64,
    number: u32,
    encryption: u32,
    key_size: u32,
    flags: u32,
    file_name: [u8; 64],
    crypt_name: [u8; 64],
    key: [u8; 32],
    init: [u64; 2],
}

impl Default for LoopInfo {
    fn default() -> Self {
        // Linux UAPI structure contains only integer fields and byte arrays.
        unsafe { std::mem::zeroed() }
    }
}

#[repr(C)]
struct LoopConfig {
    fd: u32,
    block_size: u32,
    info: LoopInfo,
    reserved: [u64; 8],
}

fn directory(path: &Path) -> anyhow::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o755))?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0,
        "invalid EROFS mount directory"
    );
    Ok(())
}

fn device(path: &Path, kind: u32, number: libc::dev_t, writable: bool) -> anyhow::Result<File> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    if unsafe { libc::mknod(name.as_ptr(), kind | 0o600, number) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(e.into());
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .write(writable)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.mode() & libc::S_IFMT == kind
            && m.rdev() == number
            && m.uid() == 0
            && m.mode() & 0o077 == 0,
        "invalid EROFS loop device"
    );
    Ok(file)
}

fn mounted(path: &Path) -> anyhow::Result<bool> {
    let name = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    ensure!(
        unsafe { libc::statfs(name.as_ptr(), stat.as_mut_ptr()) } == 0,
        "stat EROFS mount: {}",
        std::io::Error::last_os_error()
    );
    Ok(unsafe { stat.assume_init() }.f_type as u64 == MAGIC)
}

pub(crate) fn attach(snapshot: &Path, chain: &str) -> anyhow::Result<Option<PathBuf>> {
    let profile = crate::startup_profile::Span::new("erofs_attachment_verify", chain, true);
    let Some(image) = super::Artifact::verify(snapshot, chain, &|| Ok(()))? else {
        profile.success(0);
        return Ok(None);
    };
    directory(Path::new(BASE))?;
    let target = Path::new(BASE).join(
        chain
            .strip_prefix("sha256:")
            .context("invalid EROFS chain")?,
    );
    directory(&target)?;
    if mounted(&target)? {
        let dev = target.metadata()?.dev();
        ensure!(libc::major(dev) == 7, "EROFS mount is not loop backed");
        let loop_file = device(
            &PathBuf::from(format!("/dev/loop{}", libc::minor(dev))),
            libc::S_IFBLK,
            dev,
            false,
        )?;
        let mut info = LoopInfo::default();
        ensure!(
            unsafe { libc::ioctl(loop_file.as_raw_fd(), 0x4c05, &mut info) } == 0,
            "read EROFS backing identity: {}",
            std::io::Error::last_os_error()
        );
        let meta = image.metadata()?;
        ensure!(
            info.device == meta.dev()
                && info.inode == meta.ino()
                && info.offset == 0
                && info.flags & 5 == 5,
            "EROFS mount backing identity changed"
        );
        profile.success(image.metadata()?.len());
        return Ok(Some(target));
    }
    let control = device(
        Path::new("/dev/loop-control"),
        libc::S_IFCHR,
        libc::makedev(10, 237),
        true,
    )?;
    let mut last = None;
    for _ in 0..8 {
        let number = unsafe { libc::ioctl(control.as_raw_fd(), 0x4c82) };
        ensure!(
            number >= 0,
            "allocate EROFS loop: {}",
            std::io::Error::last_os_error()
        );
        let path = PathBuf::from(format!("/dev/loop{number}"));
        let loop_file = device(&path, libc::S_IFBLK, libc::makedev(7, number as u32), true)?;
        let config = LoopConfig {
            fd: image.as_raw_fd() as u32,
            block_size: 4096,
            info: LoopInfo {
                flags: 5,
                ..Default::default()
            },
            reserved: [0; 8],
        };
        if unsafe { libc::ioctl(loop_file.as_raw_fd(), 0x4c0a, &config) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EBUSY) {
                last = Some(error);
                continue;
            }
            return Err(error.into());
        }
        // The hardened kernel forbids a filesystem mount while a block-device
        // writer is open. Keep a read reference across the handoff so AUTOCLEAR
        // cannot detach the backing file between configure and mount.
        let _read_reference = device(&path, libc::S_IFBLK, libc::makedev(7, number as u32), false)?;
        drop(loop_file);
        let source = CString::new(path.as_os_str().as_bytes())?;
        let name = CString::new(target.as_os_str().as_bytes())?;
        if unsafe {
            libc::mount(
                source.as_ptr(),
                name.as_ptr(),
                c"erofs".as_ptr(),
                libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV,
                std::ptr::null(),
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        // Mount holds the loop reference. Closing this FD clears the association
        // only after the final unmount (including all overlay references).
        profile.success(image.metadata()?.len());
        return Ok(Some(target));
    }
    Err(last.context("EROFS loop allocation exhausted")?.into())
}

pub(crate) fn remove(chain: &str) -> anyhow::Result<()> {
    super::identity(chain)?;
    let path = Path::new(BASE).join(chain.strip_prefix("sha256:").unwrap());
    if !path.try_exists()? {
        return Ok(());
    }
    if mounted(&path)? {
        let name = CString::new(path.as_os_str().as_bytes())?;
        if unsafe { libc::umount2(name.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    fs::remove_dir(path)?;
    Ok(())
}

/// Only after all workload owners and union views have been drained.
pub(crate) fn reset() -> anyhow::Result<()> {
    let entries = match Path::new(BASE).read_dir() {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    directory(Path::new(BASE))?;
    for entry in entries {
        let entry = entry?;
        let chain = format!(
            "sha256:{}",
            entry
                .file_name()
                .to_str()
                .context("invalid EROFS mount name")?
        );
        directory(&entry.path())?;
        remove(&chain)?;
    }
    Ok(())
}
