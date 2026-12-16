use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use conjet_launch_service::volume_disk::{filesystem_uuid, growth_blocks, VolumeIdentity};

const GIB: u64 = 1 << 30;

fn backing_capacity(file: &File) -> Result<u64> {
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::fstatfs(file.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error()).context("read native disk backing capacity");
    }
    let stats = unsafe { stats.assume_init() };
    stats
        .f_blocks
        .checked_mul(u64::from(stats.f_bsize))
        .context("native disk backing capacity overflow")
}

pub(super) struct VolumeDisk {
    pub path: PathBuf,
    pub file: Arc<File>,
    pub identity: VolumeIdentity,
}

impl VolumeDisk {
    pub fn lease(
        path: PathBuf,
        scratch: &Path,
        docker_root: Option<&Path>,
        disk_image_store: bool,
        build_workspace: bool,
        volume_disk_gib: Option<u64>,
    ) -> Result<Self> {
        ensure!(
            scratch == docker_root.unwrap_or_else(|| Path::new(super::docker::COMPARISON_SCRATCH))
                && path.starts_with(scratch)
                && path.canonicalize()? == path,
            "volume disk must be inside the canonical native Docker root"
        );
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error())
                .context("native volume disk is already owned");
        }
        // Check size only after acquiring the lease. A previous owner may have
        // expanded the same disk between our open and flock.
        let info = file.metadata()?;
        let combined = disk_image_store && build_workspace;
        let max_bytes = if combined {
            backing_capacity(&file)?
        } else if disk_image_store {
            4 * GIB
        } else {
            GIB / 2
        };
        ensure!(
            info.is_file()
                && info.nlink() == 1
                && info.uid() == unsafe { libc::geteuid() }
                && info.mode() & 0o077 == 0
                && info.dev() == scratch.metadata()?.dev()
                && (32 * 1024 * 1024..=max_bytes).contains(&info.len()),
            "invalid owner, permissions, size or backing device for native volume disk"
        );
        let uuid = filesystem_uuid(&file)?;
        let grow_bytes = if let Some(gib) = volume_disk_gib {
            ensure!(combined, "only the combined native volume disk can grow");
            let target = gib.checked_mul(GIB).context("native disk size overflow")?;
            ensure!(
                target >= info.len(),
                "cannot shrink the existing native volume disk ({} bytes)",
                info.len()
            );
            ensure!(
                target <= max_bytes,
                "requested native disk exceeds backing volume capacity ({} GiB)",
                max_bytes / GIB
            );
            // A previous boot may have extended the file before ext4 finished
            // growing. Retry from the actual superblock, even if lengths match.
            let pending = growth_blocks(&file, info.len(), target)?.is_some();
            if target > info.len() {
                file.set_len(target).context("extend sparse native disk")?;
                file.sync_all().context("persist native disk size")?;
            }
            pending.then_some(target)
        } else {
            None
        };
        let identity = VolumeIdentity {
            uuid,
            epoch_seconds: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
            grow_bytes,
        };
        Ok(Self {
            path,
            file: Arc::new(file),
            identity,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::FileExt;

    #[test]
    fn leased_growth_preserves_data_and_retries_interrupted_resize() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let path = root.join("volume.raw");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        file.set_len(16 * GIB)?;
        file.write_all_at(&(4_194_304u32).to_le_bytes(), 1024 + 4)?;
        file.write_all_at(&2u32.to_le_bytes(), 1024 + 24)?;
        file.write_all_at(&[0x53, 0xef], 1024 + 56)?;
        file.write_all_at(&[42; 16], 1024 + 104)?;
        file.write_all_at(b"CJ_NATIVE_VOL", 1024 + 120)?;
        file.write_all_at(b"user-data", 16 * GIB - 9)?;
        let lease = |gib| VolumeDisk::lease(path.clone(), &root, Some(&root), true, true, gib);
        assert!(lease(Some(u64::MAX)).is_err());
        assert!(lease(Some(backing_capacity(&file)? / GIB + 1)).is_err());
        assert_eq!(file.metadata()?.len(), 16 * GIB);
        assert_eq!(lease(None)?.identity.grow_bytes, None);
        let disk = lease(Some(17))?;
        assert_eq!(disk.identity.uuid, [42; 16]);
        assert_eq!(disk.identity.grow_bytes, Some(17 * GIB));
        let mut tail = [0; 9];
        disk.file.read_exact_at(&mut tail, 16 * GIB - 9)?;
        assert_eq!(&tail, b"user-data");
        assert!(lease(Some(18)).is_err());
        drop(disk);
        assert!(lease(Some(16)).is_err());
        assert_eq!(file.metadata()?.len(), 17 * GIB);
        assert_eq!(lease(Some(17))?.identity.grow_bytes, Some(17 * GIB));
        file.write_all_at(&((17 * GIB / 4096) as u32).to_le_bytes(), 1024 + 4)?;
        assert_eq!(lease(Some(17))?.identity.grow_bytes, None);
        Ok(())
    }
}
