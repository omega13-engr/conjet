//! Versioned envelope for immutable EROFS layer artifacts. An artifact is bound
//! to the exact verified snapshot receipt, not merely its filesystem pathname.
//! The enclosing snapshot transaction owns publication and quota reservations.
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::Read;
#[cfg(any(test, target_os = "linux"))]
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::handshake::{hex, unhex};

#[cfg(target_os = "linux")]
#[path = "layer_erofs_mount.rs"]
pub(crate) mod mounts;

pub(crate) const IMAGE: &str = "layer.erofs";
pub(crate) const RECEIPT: &str = "erofs.json";
pub(crate) const TOOL_VERSION: &str = "1.8.10";
const LIMIT: u64 = 4 * 1024 * 1024 * 1024;

/// Tools are supplied only by the explicit experimental boot configuration.
/// No tool is discovered from an inherited PATH or downloaded by the guest.
#[cfg(target_os = "linux")]
pub(crate) struct Tools {
    pub mkfs: std::path::PathBuf,
    pub fsck: std::path::PathBuf,
}

#[cfg(target_os = "linux")]
impl Tools {
    pub(crate) fn from_boot() -> anyhow::Result<Option<Self>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Manifest {
            version: u32,
            tool_version: String,
            source_commit: String,
            mkfs_sha256: String,
            fsck_sha256: String,
        }
        let marker = Path::new("/etc/conjet/erofs-snapshot.json");
        match marker.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        let manifest: Manifest = serde_json::from_reader(regular(marker, 4096)?)?;
        ensure!(
            manifest.version == 1
                && manifest.tool_version == TOOL_VERSION
                && manifest.source_commit == "51b5939b5f783221310d25146e6a2019ba8129b6",
            "unsupported EROFS boot tools"
        );
        let tools = Self {
            mkfs: "/etc/conjet/mkfs.erofs".into(),
            fsck: "/etc/conjet/fsck.erofs".into(),
        };
        for (path, expected) in [
            (&tools.mkfs, manifest.mkfs_sha256),
            (&tools.fsck, manifest.fsck_sha256),
        ] {
            unhex::<32>(&expected)?;
            ensure!(
                digest(&mut regular(path, 32 * 1024 * 1024)?, &|| Ok(()))? == expected,
                "EROFS boot helper digest mismatch"
            );
        }
        if !std::fs::read_to_string("/proc/filesystems")?
            .lines()
            .any(|line| line.split_whitespace().last() == Some("erofs"))
            || !std::fs::read_to_string("/proc/devices")?
                .lines()
                .any(|line| line.split_whitespace().collect::<Vec<_>>() == ["7", "loop"])
        {
            eprintln!("conjet: EROFS or loop support unavailable; using raw snapshot backend");
            return Ok(None);
        }
        Ok(Some(tools))
    }

    fn run(
        &self,
        program: &Path,
        args: &[&std::ffi::OsStr],
        limit: u64,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        check()?;
        // Only direct, owned, immutable static helpers supplied at boot.
        regular(program, 32 * 1024 * 1024)?;
        let mut command = Command::new(program);
        let parent = std::process::id() as libc::pid_t;
        command
            .args(args)
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(std::io::Error::other("EROFS helper parent exited"));
                }
                let bound = libc::rlimit {
                    rlim_cur: limit,
                    rlim_max: limit,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &bound) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().context("start EROFS helper")?;
        let mut reaped = false;
        let start = Instant::now();
        let result = (|| {
            loop {
                check()?;
                ensure!(
                    start.elapsed() < Duration::from_secs(60),
                    "EROFS helper deadline exceeded"
                );
                if let Some(status) = child.try_wait()? {
                    reaped = true;
                    ensure!(
                        status.success(),
                        "EROFS helper {} failed: {status}",
                        program.display()
                    );
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })();
        if result.is_err() && !reaped {
            // The helper has not been reaped on the cancellation/deadline path;
            // its process group still belongs to this operation.
            if unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    // Reap the direct child even if group cleanup fails.
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error).context("terminate EROFS helper group");
                }
            }
            child.wait().context("reap cancelled EROFS helper")?;
        }
        result
    }

    /// The caller must reserve `limit + 4096` bytes before entering. Files remain
    /// private in the existing snapshot transaction until its durable rename.
    pub(crate) fn construct(
        &self,
        directory: &Path,
        chain: &str,
        limit: u64,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<u64> {
        ensure!(
            (4096..=LIMIT).contains(&limit),
            "invalid EROFS construction bound"
        );
        identity(chain)?;
        let image = directory.join(IMAGE);
        ensure!(!image.try_exists()?, "EROFS output already exists");
        let source = directory.join("root");
        let construction = crate::startup_profile::Span::new("erofs_construct", chain, true);
        self.run(
            &self.mkfs,
            &[
                "--quiet".as_ref(),
                "-b4096".as_ref(),
                "-Uclear".as_ref(),
                "-T0".as_ref(),
                "--mkfs-time".as_ref(),
                image.as_os_str(),
                source.as_os_str(),
            ],
            limit,
            check,
        )?;
        construction.success(image.metadata()?.len());
        let verification = crate::startup_profile::Span::new("erofs_verify", chain, true);
        self.run(
            &self.fsck,
            &["--extract".as_ref(), image.as_os_str()],
            limit,
            check,
        )?;
        let bytes = Artifact::seal(directory, chain, check)?;
        ensure!(bytes <= limit + 4096, "EROFS artifact exceeded reservation");
        verification.success(bytes);
        Ok(bytes)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Artifact {
    version: u32,
    chain: String,
    snapshot_receipt_sha256: String,
    image_sha256: String,
    image_bytes: u64,
    tool_version: String,
}

fn regular(path: &Path, limit: u64) -> anyhow::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o022 == 0
            && meta.len() <= limit,
        "invalid EROFS artifact file"
    );
    Ok(file)
}

fn digest(file: &mut File, check: &impl Fn() -> anyhow::Result<()>) -> anyhow::Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        check()?;
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok(hex(&hash.finalize()));
        }
        hash.update(&buffer[..n]);
    }
}

fn identity(chain: &str) -> anyhow::Result<()> {
    unhex::<32>(
        chain
            .strip_prefix("sha256:")
            .context("invalid EROFS chain")?,
    )?;
    Ok(())
}

impl Artifact {
    /// Called only after the builder and filesystem checker have succeeded.
    /// The caller reserves the artifact bytes before construction and syncs the
    /// whole transaction before rename. This method never publishes a snapshot.
    #[cfg(any(test, target_os = "linux"))]
    pub(crate) fn seal(
        directory: &Path,
        chain: &str,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<u64> {
        identity(chain)?;
        let mut image = regular(&directory.join(IMAGE), LIMIT)?;
        let image_bytes = image.metadata()?.len();
        ensure!(
            image_bytes >= 4096 && image_bytes % 4096 == 0,
            "invalid EROFS image length"
        );
        let artifact = Self {
            version: 1,
            chain: chain.to_owned(),
            snapshot_receipt_sha256: digest(
                &mut regular(&directory.join("receipt.json"), 64 * 1024 * 1024)?,
                check,
            )?,
            image_sha256: digest(&mut image, check)?,
            image_bytes,
            tool_version: TOOL_VERSION.to_owned(),
        };
        check()?;
        image.sync_all()?;
        let bytes = serde_json::to_vec(&artifact)?;
        let mut receipt = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(directory.join(RECEIPT))?;
        receipt.write_all(&bytes)?;
        receipt.sync_all()?;
        Ok(image_bytes + bytes.len() as u64)
    }

    /// Absence is allowed only when both files are absent. A partial, changed,
    /// unknown or corrupt artifact is an error even when raw fallback exists.
    /// Return the verified open image so mounting need not reopen a pathname.
    pub(crate) fn verify(
        directory: &Path,
        chain: &str,
        check: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<File>> {
        identity(chain)?;
        let present = |name| -> anyhow::Result<bool> {
            match directory.join(name).symlink_metadata() {
                Ok(_) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e.into()),
            }
        };
        let has_receipt = present(RECEIPT)?;
        let has_image = present(IMAGE)?;
        ensure!(has_receipt == has_image, "incomplete EROFS artifact");
        if !has_receipt {
            return Ok(None);
        }
        check()?;
        let artifact: Self = serde_json::from_reader(regular(&directory.join(RECEIPT), 4096)?)?;
        ensure!(
            artifact.version == 1
                && artifact.chain == chain
                && artifact.tool_version == TOOL_VERSION,
            "EROFS artifact identity mismatch"
        );
        unhex::<32>(&artifact.image_sha256)?;
        unhex::<32>(&artifact.snapshot_receipt_sha256)?;
        ensure!(
            digest(
                &mut regular(&directory.join("receipt.json"), 64 * 1024 * 1024)?,
                check
            )? == artifact.snapshot_receipt_sha256,
            "EROFS snapshot receipt changed"
        );
        let mut image = regular(&directory.join(IMAGE), LIMIT)?;
        ensure!(
            image.metadata()?.len() == artifact.image_bytes
                && artifact.image_bytes >= 4096
                && artifact.image_bytes % 4096 == 0,
            "EROFS artifact length mismatch"
        );
        ensure!(
            digest(&mut image, check)? == artifact.image_sha256,
            "EROFS artifact digest mismatch"
        );
        Ok(Some(image))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    const CHAIN: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    // Envelope tests deliberately do not claim a valid/mountable EROFS image.
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("receipt.json"),
            b"verified snapshot receipt",
        )
        .unwrap();
        fs::write(dir.path().join(IMAGE), [37; 4096]).unwrap();
        Artifact::seal(dir.path(), CHAIN, &|| Ok(())).unwrap();
        dir
    }

    #[test]
    fn envelope_accepts_absence_and_verifies_exact_binding() {
        let empty = tempfile::tempdir().unwrap();
        assert!(
            Artifact::verify(empty.path(), CHAIN, &|| Ok(()))
                .unwrap()
                .is_none()
        );
        let dir = fixture();
        assert!(
            Artifact::verify(dir.path(), CHAIN, &|| Ok(()))
                .unwrap()
                .is_some()
        );
        let other = format!("sha256:{}", "b".repeat(64));
        assert!(Artifact::verify(dir.path(), &other, &|| Ok(())).is_err());
        fs::write(dir.path().join("receipt.json"), b"changed").unwrap();
        assert!(Artifact::verify(dir.path(), CHAIN, &|| Ok(())).is_err());
    }

    #[test]
    fn corruption_partial_publication_and_symlinks_fail_closed() {
        for mutation in 0..4 {
            let dir = fixture();
            match mutation {
                0 => fs::write(dir.path().join(IMAGE), [38; 4096]).unwrap(),
                1 => fs::remove_file(dir.path().join(IMAGE)).unwrap(),
                2 => fs::remove_file(dir.path().join(RECEIPT)).unwrap(),
                _ => {
                    fs::remove_file(dir.path().join(IMAGE)).unwrap();
                    symlink("receipt.json", dir.path().join(IMAGE)).unwrap();
                }
            }
            assert!(Artifact::verify(dir.path(), CHAIN, &|| Ok(())).is_err());
        }
    }

    #[test]
    fn verification_honors_cancellation() {
        let dir = fixture();
        assert!(Artifact::verify(dir.path(), CHAIN, &|| anyhow::bail!("cancelled")).is_err());
    }
}
