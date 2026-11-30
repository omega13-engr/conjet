use super::open_beneath;
use crate::spec::{GID_BASE, ID_MAP_WIDTH, UID_BASE};
use crate::wire::{EXEC_STREAM_CHUNK, write_exec_stream};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsString};
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

const MAX_MEMBERS: usize = 65_536;
const MAX_DEPTH: usize = 64;
const MAX_BYTES: u64 = 256 * 1024 * 1024;

pub(crate) fn stream(
    root: &File,
    output: &mut impl Write,
    deadline: Instant,
    delta: bool,
) -> io::Result<()> {
    let mut export = Export {
        root,
        archive: tar::Builder::new(Chunks {
            output,
            bytes: 0,
            deadline,
        }),
        links: BTreeMap::new(),
        members: 0,
        deadline,
        delta,
    };
    export.directory(root, Path::new(""), 0)?;
    export.archive.finish()
}

struct Chunks<'a, W> {
    output: &'a mut W,
    bytes: u64,
    deadline: Instant,
}

impl<W: Write> Write for Chunks<'_, W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if Instant::now() >= self.deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let count = buffer.len().min(EXEC_STREAM_CHUNK);
        self.bytes = self.bytes.saturating_add(count as u64);
        if self.bytes > MAX_BYTES {
            return Err(io::Error::other("native export exceeds its byte limit"));
        }
        write_exec_stream(&mut *self.output, 1, &buffer[..count])?;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

struct Export<'a, W: Write> {
    root: &'a File,
    archive: tar::Builder<Chunks<'a, W>>,
    links: BTreeMap<(u64, u64), PathBuf>,
    members: usize,
    deadline: Instant,
    delta: bool,
}

impl<W: Write> Export<'_, W> {
    fn directory(&mut self, directory: &File, parent: &Path, depth: usize) -> io::Result<()> {
        if depth > MAX_DEPTH {
            return Err(io::Error::other("native export exceeds its depth limit"));
        }
        if self.delta && overlay_xattr(directory, c"user.overlay.opaque")? == Some(b'y') {
            self.whiteout(&parent.join(".wh..wh..opq"))?;
        }
        let local = format!("/proc/self/fd/{}", directory.as_raw_fd());
        for entry in fs::read_dir(local)? {
            if Instant::now() >= self.deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.members += 1;
            if self.members > MAX_MEMBERS {
                return Err(io::Error::other("native export exceeds its member limit"));
            }
            let path = parent.join(entry?.file_name());
            let absolute = Path::new("/").join(&path);
            let requested = absolute
                .to_str()
                .ok_or_else(|| io::Error::other("native export member path is not UTF-8"))?;
            let metadata_handle = match open_beneath(self.root, requested, libc::O_PATH, true) {
                Ok(handle) => handle,
                // A mounted subtree belongs to a volume or another filesystem.
                Err(error) if error.raw_os_error() == Some(libc::EXDEV) => continue,
                Err(error) => return Err(error),
            };
            let metadata = metadata_handle.metadata()?;
            let mut header = header(&metadata);
            let whiteout = self.delta
                && (metadata.mode() & libc::S_IFMT == libc::S_IFCHR && metadata.rdev() == 0
                    || metadata.is_file()
                        && metadata.len() == 0
                        && overlay_xattr(&metadata_handle, c"user.overlay.whiteout")?.is_some());
            if whiteout {
                let mut name = OsString::from(".wh.");
                name.push(path.file_name().expect("directory entry"));
                self.whiteout(&parent.join(name))?;
            } else if metadata.is_dir() {
                header.set_entry_type(tar::EntryType::Directory);
                self.archive.append_data(&mut header, &path, io::empty())?;
                self.directory(&metadata_handle, &path, depth + 1)?;
            } else if metadata.file_type().is_symlink() {
                header.set_entry_type(tar::EntryType::Symlink);
                self.archive
                    .append_link(&mut header, &path, readlink(&metadata_handle)?)?;
            } else if metadata.is_file() {
                self.regular(&path, requested, &metadata, &mut header)?;
            }
        }
        Ok(())
    }

    fn whiteout(&mut self, path: &Path) -> io::Result<()> {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(0);
        self.archive.append_data(&mut header, path, io::empty())
    }

    fn regular(
        &mut self,
        path: &Path,
        requested: &str,
        metadata: &Metadata,
        header: &mut tar::Header,
    ) -> io::Result<()> {
        let identity = (metadata.dev(), metadata.ino());
        if metadata.nlink() > 1 {
            if let Some(previous) = self.links.get(&identity) {
                header.set_entry_type(tar::EntryType::Link);
                return self.archive.append_link(header, path, previous);
            }
            self.links.insert(identity, path.to_owned());
        }

        // The descriptor used for data must identify the inode described in the header.
        let file = open_beneath(
            self.root,
            requested,
            libc::O_RDONLY | libc::O_NONBLOCK,
            true,
        )?;
        let current = file.metadata()?;
        if !current.is_file() || (current.dev(), current.ino()) != identity {
            return Err(io::Error::other(
                "native export source changed while opening",
            ));
        }
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(metadata.size());
        let mut content = file.take(metadata.size());
        self.archive.append_data(header, path, &mut content)?;
        if content.limit() != 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "native export source shrank",
            ));
        }
        Ok(())
    }
}

fn header(metadata: &Metadata) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_mode(metadata.mode() & 0o7777);
    header.set_uid(u64::from(mapped(metadata.uid(), UID_BASE)));
    header.set_gid(u64::from(mapped(metadata.gid(), GID_BASE)));
    header.set_mtime(metadata.mtime().max(0) as u64);
    header.set_size(0);
    header
}

fn mapped(id: u32, base: u32) -> u32 {
    if (base..base + ID_MAP_WIDTH).contains(&id) {
        id - base
    } else {
        id
    }
}

fn readlink(link: &File) -> io::Result<OsString> {
    let mut contents = vec![0; 4096];
    let size = unsafe {
        libc::readlinkat(
            link.as_raw_fd(),
            c"".as_ptr(),
            contents.as_mut_ptr().cast(),
            contents.len(),
        )
    };
    if size < 0 {
        return Err(io::Error::last_os_error());
    }
    if size as usize == contents.len() {
        return Err(io::Error::other(
            "native export symlink target exceeds its bound",
        ));
    }
    contents.truncate(size as usize);
    Ok(OsString::from_vec(contents))
}

fn overlay_xattr(file: &File, name: &CStr) -> io::Result<Option<u8>> {
    let path = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    let mut value = [0_u8; 8];
    let size = unsafe {
        libc::getxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    if size >= 0 {
        return Ok(Some(value[0]));
    }
    let error = io::Error::last_os_error();
    if matches!(error.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) {
        Ok(None)
    } else {
        Err(error)
    }
}
