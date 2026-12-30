//! Derive a mount from the local client's kernel-reported working directory.
//! Compose labels and Docker JSON are requests, never evidence of authority.
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::mem::{size_of, size_of_val};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::bind::{component, open_at, open_source, DIRECTORY};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Grant {
    pub source: PathBuf,
    pub read_only: bool,
    pub file: bool,
    device: u64,
    inode: u64,
}

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

// A case-insensitive volume can open a differently spelled explicit share.
// Compare against the pinned descriptor, without resolving the path again.
fn exact_name(file: &File, path: &Path) -> bool {
    let mut name = [0u8; libc::PATH_MAX as usize];
    // F_GETPATH requires a writable PATH_MAX-byte buffer.
    let status = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, name.as_mut_ptr()) };
    status == 0 && name.split(|&b| b == 0).next() == Some(path.as_os_str().as_bytes())
}

fn peer_directory(socket: &UnixStream) -> io::Result<(PathBuf, u64, u64)> {
    let mut uid = u32::MAX;
    let mut gid = u32::MAX;
    let mut pid = 0 as libc::pid_t;
    let mut len = size_of_val(&pid) as libc::socklen_t;
    // The kernel supplies both the credentials and PID of this Unix peer.
    unsafe {
        if libc::getpeereid(socket.as_raw_fd(), &mut uid, &mut gid) != 0
            || uid != libc::geteuid()
            || libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut len,
            ) != 0
            || len as usize != size_of_val(&pid)
            || pid <= 1
        {
            return Err(denied());
        }
    }
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = size_of::<libc::proc_vnodepathinfo>() as i32;
    // Only read a fully returned structure. The PID can disappear during create.
    let cwd = unsafe {
        if libc::proc_pidinfo(
            pid,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) != size
        {
            return Err(denied());
        }
        info.assume_init().pvi_cdir
    };
    let bytes = cwd.vip_path.iter().flatten();
    let end = bytes.clone().position(|&v| v == 0).ok_or_else(denied)?;
    let path = PathBuf::from(std::ffi::OsString::from_vec(
        bytes.take(end).map(|&c| c as u8).collect(),
    ));
    let stat = cwd.vip_vi.vi_stat;
    Ok((path, u64::from(stat.vst_dev), stat.vst_ino))
}

fn directory(path: &Path) -> io::Result<File> {
    let mut dir = File::open("/")?;
    for part in path.strip_prefix("/").map_err(|_| denied())?.components() {
        let Component::Normal(name) = part else {
            return Err(denied());
        };
        dir = open_at(&dir, &component(name)?, libc::O_RDONLY | DIRECTORY, 0)?;
    }
    let info = dir.metadata()?;
    if info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o022 != 0 {
        return Err(denied());
    }
    Ok(dir)
}

fn project(path: &Path, dir: &File) -> bool {
    // Never use a home directory, volume root, or a bare working directory as a share.
    if path.components().count() < 4
        || std::env::var_os("HOME").is_some_and(|home| path == Path::new(&home))
    {
        return false;
    }
    [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yaml",
        "docker-compose.yml",
        "Dockerfile",
        ".git",
    ]
    .into_iter()
    .any(|name| {
        let Ok(marker) = open_at(
            dir,
            &component(OsStr::new(name)).unwrap(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0,
        ) else {
            return false;
        };
        marker.metadata().is_ok_and(|m| {
            m.uid() == unsafe { libc::geteuid() } && (m.is_file() || (name == ".git" && m.is_dir()))
        })
    })
}

impl Grant {
    pub(super) fn matches(&self, file: &File) -> bool {
        file.metadata().is_ok_and(|m| {
            self.device == m.dev() && self.inode == m.ino() && self.file == m.is_file()
        })
    }

    pub(super) fn open(
        source: &Path,
        read_only: bool,
        removable: bool,
        peer: Option<&UnixStream>,
        saved: &[Self],
    ) -> io::Result<(File, Self)> {
        if !source.is_absolute()
            || (!removable && source.starts_with("/Volumes"))
            || source.components().any(|part| match part {
                Component::Normal(name) => {
                    [".ssh", ".gnupg", ".aws", ".docker", ".conjet", ".kube"]
                        .iter()
                        .any(|s| name.as_bytes().eq_ignore_ascii_case(s.as_bytes()))
                }
                Component::RootDir => false,
                _ => true,
            })
        {
            return Err(denied());
        }
        Self::resolve(
            source,
            read_only,
            peer.map(peer_directory).transpose()?,
            saved,
        )
    }

    fn resolve(
        source: &Path,
        read_only: bool,
        origin: Option<(PathBuf, u64, u64)>,
        saved: &[Grant],
    ) -> io::Result<(File, Self)> {
        let file = if let Some((cwd, device, inode)) = origin {
            let relative = source.strip_prefix(&cwd).map_err(|_| denied())?;
            let anchor = directory(&cwd)?;
            let meta = anchor.metadata()?;
            if meta.ino() != inode || meta.dev() != device || !project(&cwd, &anchor) {
                return Err(denied());
            }
            if relative.as_os_str().is_empty() {
                anchor
            } else {
                open_source(&anchor, relative, read_only)?
            }
        } else {
            // Restore only the exact file or directory from the private container record.
            let grant = saved
                .iter()
                .find(|g| g.source == source && g.read_only == read_only)
                .ok_or_else(denied)?;
            let file = if grant.file {
                let parent = source.parent().ok_or_else(denied)?;
                open_source(
                    &directory(parent)?,
                    Path::new(source.file_name().ok_or_else(denied)?),
                    read_only,
                )?
            } else {
                directory(source)?
            };
            if !grant.matches(&file) {
                return Err(denied());
            }
            file
        };
        let meta = file.metadata()?;
        if meta.mode() & 0o022 != 0 || !exact_name(&file, source) {
            return Err(denied());
        }
        Ok((
            file,
            Self {
                source: source.to_path_buf(),
                read_only,
                file: meta.is_file(),
                device: meta.dev(),
                inode: meta.ino(),
            },
        ))
    }
}

#[derive(Debug, clap::Args)]
pub(crate) struct ProjectOptions {
    #[arg(long)]
    source: PathBuf,
    #[arg(long)]
    read_only: bool,
    #[arg(long)]
    removable: bool,
    #[arg(long)]
    restore: Option<String>,
}

// The socket proxy passes the original local client as fd 4 and the
// connected private guest transport as fd 3.
pub(crate) fn serve_qemu(options: ProjectOptions) -> anyhow::Result<()> {
    use conjet_launch_service::socket::Stream;
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::sync::Mutex;
    use std::time::Duration;
    let saved: Option<Grant> = options
        .restore
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;
    fn inherited(fd: i32) -> io::Result<UnixStream> {
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
            return Err(io::Error::last_os_error());
        }
        // These file descriptors are exclusively transferred by the launcher.
        let stream = unsafe { UnixStream::from_raw_fd(fd) };
        stream.peer_addr()?;
        Ok(stream)
    }
    let mut socket = inherited(3)?;
    let peer = if saved.is_none() {
        Some(inherited(4)?)
    } else {
        None
    };
    let (source, grant) = Grant::open(
        &options.source,
        options.read_only,
        options.removable,
        peer.as_ref(),
        saved.as_slice(),
    )?;
    drop(peer);
    writeln!(io::stdout().lock(), "{}", serde_json::to_string(&grant)?)?;
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut ready = [0u8; 1];
    socket.read_exact(&mut ready)?;
    anyhow::ensure!(&ready == b"R", "guest mount not ready");
    socket.set_read_timeout(None)?;
    let writer = Mutex::new(Stream::unix(socket.try_clone()?, None)?);
    writeln!(io::stdout().lock(), "ready")?;
    super::bind_fuse::serve(
        Stream::unix(socket, None)?,
        &writer,
        source,
        !options.read_only,
        None,
        true,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn peer_is_the_local_socket_client() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("peer");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let _client = UnixStream::connect(&socket).unwrap();
        let (path, dev, inode) = peer_directory(&listener.accept().unwrap().0).unwrap();
        let dir = std::env::current_dir().unwrap().canonicalize().unwrap();
        let info = dir.metadata().unwrap();
        assert_eq!((path, dev, inode), (dir, info.dev(), info.ino()));
    }

    #[test]
    fn grants_require_a_project_and_pin_the_exact_source_and_mode() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().canonicalize().unwrap();
        let site = root.join("repo");
        let data = site.join("data");
        let sibling = root.join("repo-extra");
        for dir in [&site, &data, &sibling] {
            std::fs::create_dir(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let meta = site.metadata().unwrap();
        let cwd = || Some((site.clone(), meta.dev(), meta.ino()));
        assert!(Grant::resolve(&data, true, cwd(), &[]).is_err());
        std::fs::write(site.join("compose.yaml"), "services: {}").unwrap();
        let (_, grant) = Grant::resolve(&data, true, cwd(), &[]).unwrap();
        assert!(Grant::resolve(&site.join("DATA"), true, cwd(), &[]).is_err());
        assert!(Grant::resolve(&site, false, cwd(), &[]).is_ok());
        assert!(Grant::resolve(&sibling, true, cwd(), &[]).is_err());
        assert!(Grant::resolve(&site.join("../repo-extra"), true, cwd(), &[]).is_err());
        symlink(&sibling, site.join("link")).unwrap();
        assert!(Grant::resolve(&site.join("link"), true, cwd(), &[]).is_err());
        assert!(Grant::resolve(&data, true, Some((site.clone(), meta.dev(), 0)), &[]).is_err());
        let saved = [grant];
        assert!(Grant::open(&data, true, true, None, &saved).is_ok());
        assert!(Grant::open(&data, false, true, None, &saved).is_err());
        assert!(Grant::open(&sibling, true, true, None, &saved).is_err());
        if data.starts_with("/Volumes") {
            assert!(Grant::open(&data, true, false, None, &saved).is_err());
        }
        std::fs::rename(&data, site.join("old")).unwrap();
        std::fs::create_dir(&data).unwrap();
        assert!(Grant::open(&data, true, true, None, &saved).is_err());
    }
}
