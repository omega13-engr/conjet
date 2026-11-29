//! Bounded regular files copied into a container before its first process.

use std::fmt;

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::spec::{ID_MAP_WIDTH, mount_paths_overlap, valid_bind_target};

pub const MAX_FILES: usize = 8;
pub const MAX_BYTES: usize = (crate::wire::MAX_PAYLOAD / 4) * 3;

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InitialFile {
    pub target: String,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub data: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only_task_data: bool,
}

impl fmt::Debug for InitialFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitialFile")
            .field("target", &self.target)
            .field("mode", &self.mode)
            .field("uid", &self.uid)
            .field("gid", &self.gid)
            .finish_non_exhaustive()
    }
}

pub fn valid(files: &[InitialFile]) -> bool {
    if files.len() > MAX_FILES {
        return false;
    }
    let mut total = 0;
    for (index, file) in files.iter().enumerate() {
        if !valid_bind_target(&file.target)
            || file.target.len() > 1024
            || file.target.chars().any(char::is_control)
            || file.mode & !0o777 != 0
            || file.uid >= ID_MAP_WIDTH
            || file.gid >= ID_MAP_WIDTH
            || file.data.len() > MAX_BYTES.div_ceil(3) * 4
            || files[..index]
                .iter()
                .any(|other| mount_paths_overlap(&other.target, &file.target))
        {
            return false;
        }
        let Ok(data) = base64::engine::general_purpose::STANDARD.decode(&file.data) else {
            return false;
        };
        total += data.len();
        if total > MAX_BYTES {
            return false;
        }
    }
    true
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) mod guest {
    use std::fs::File;
    use std::io::{self, Read, Seek, Write};
    use std::os::fd::{AsRawFd, FromRawFd};

    use super::InitialFile;

    pub(crate) const FD_ENV: &str = "CONJET_INITIAL_FILES_FD";
    const SERIALIZED_LIMIT: u64 = 64 * 1024;
    const SEALS: i32 =
        libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;

    pub(crate) fn seal(files: &[InitialFile]) -> io::Result<Option<File>> {
        if files.is_empty() {
            return Ok(None);
        }
        let fd = unsafe {
            libc::memfd_create(
                c"conjet-initial-files".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut file = unsafe { File::from_raw_fd(fd) };
        file.write_all(&serde_json::to_vec(files)?)?;
        if file.metadata()?.len() > SERIALIZED_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        file.rewind()?;
        crate::security::checked(unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, SEALS) })?;
        Ok(Some(file))
    }

    pub(crate) fn inherited() -> io::Result<Vec<InitialFile>> {
        let Some(raw) = std::env::var_os(FD_ENV) else {
            return Ok(Vec::new());
        };
        let fd: i32 = raw
            .to_str()
            .and_then(|value| value.parse().ok())
            .filter(|fd| *fd >= 3)
            .ok_or(io::ErrorKind::InvalidData)?;
        let file = unsafe { File::from_raw_fd(fd) };
        let seals = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GET_SEALS) };
        if seals != SEALS || file.metadata()?.len() > SERIALIZED_LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(SERIALIZED_LIMIT + 1).read_to_end(&mut bytes)?;
        let files: Vec<InitialFile> = serde_json::from_slice(&bytes)?;
        if !super::valid(&files) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_files_own_bounded_disjoint_workload_paths_and_redact_bytes() {
        let file = InitialFile {
            target: "/run/secrets/owned".into(),
            mode: 0o400,
            uid: 1234,
            gid: 2345,
            data: "Zml4dHVyZQ==".into(),
            read_only_task_data: false,
        };
        assert!(valid(std::slice::from_ref(&file)));
        assert!(!format!("{file:?}").contains(&file.data));
        for target in [
            "/etc/../dev/canary",
            "/proc/1/stat",
            "/run/conjet/sock",
            "relative",
        ] {
            let invalid = InitialFile {
                target: target.into(),
                ..file.clone()
            };
            assert!(!valid(&[invalid]));
        }
        let child = InitialFile {
            target: format!("{}/nested", file.target),
            ..file.clone()
        };
        assert!(!valid(&[file.clone(), child]));
        let huge = InitialFile {
            data: base64::engine::general_purpose::STANDARD.encode(vec![0; MAX_BYTES + 1]),
            ..file
        };
        assert!(!valid(&[huge]));
    }
}
