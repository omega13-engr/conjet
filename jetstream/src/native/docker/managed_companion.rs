//! Own the package's BuildKit companion and its private listening socket.

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use tempfile::TempDir;

pub(super) struct Companion {
    child: Child,
    address: PathBuf,
    _directory: TempDir,
}

impl Companion {
    pub(super) fn start(
        program: &Path,
        docker: &Path,
        config: &Path,
        native_socket: &Path,
        worker: &str,
        directory: TempDir,
    ) -> anyhow::Result<(Self, UnixStream)> {
        let address = directory.path().join("s");
        ensure!(
            address.as_os_str().as_encoded_bytes().len() < 104,
            "native BuildKit socket name exceeds the host limit"
        );
        let original = fs::symlink_metadata(program)?;
        ensure!(
            program.is_absolute()
                && original.is_file()
                && original.mode() & 0o111 != 0
                && original.mode() & 0o022 == 0
                && (original.uid() == 0 || original.uid() == unsafe { libc::geteuid() }),
            "invalid packaged default BuildKit companion"
        );
        let child = Command::new(program)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", config)
            .env("TMPDIR", directory.path())
            .arg("--listen")
            .arg(&address)
            .arg("--native")
            .arg(native_socket)
            .arg("--docker")
            .arg(docker)
            .arg("--docker-config")
            .arg(config)
            .arg("--worker")
            .arg(worker)
            .arg("--archive-root")
            .arg(directory.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .process_group(0)
            .spawn()
            .context("start the packaged default BuildKit companion")?;
        let mut companion = Self {
            child,
            address,
            _directory: directory,
        };
        let ready = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = companion.child.try_wait()? {
                anyhow::bail!("default BuildKit companion exited before readiness: {status}");
            }
            match companion.connect() {
                Ok(connection) => return Ok((companion, connection)),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                    ) && Instant::now() < ready => {}
                Err(error) => return Err(error).context("open the default BuildKit companion"),
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    pub(super) fn connect(&self) -> io::Result<UnixStream> {
        let metadata = fs::symlink_metadata(&self.address)?;
        if !metadata.file_type().is_socket()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let stream = UnixStream::connect(&self.address)?;
        let mut id: libc::pid_t = 0;
        let mut length = std::mem::size_of_val(&id) as libc::socklen_t;
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut id as *mut libc::pid_t).cast(),
                &mut length,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        if length as usize != std::mem::size_of_val(&id) || id != self.child.id() as libc::pid_t {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(stream)
    }
}

impl Drop for Companion {
    fn drop(&mut self) {
        let group = -(self.child.id() as libc::pid_t);
        if self.child.try_wait().is_ok_and(|status| status.is_some()) {
            return;
        }
        // The companion and its owned CLI share a process group. Closing the
        // session is graceful, with a bounded fallback when the child stalls.
        unsafe { libc::kill(group, libc::SIGTERM) };
        let deadline = Instant::now() + Duration::from_secs(4);
        while !self.child.try_wait().is_ok_and(|status| status.is_some())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(25));
        }
        if Instant::now() >= deadline {
            unsafe { libc::kill(group, libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}
