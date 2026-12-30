#[path = "bind_fuse_watch.rs"]
mod watch;

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, OsStr};
use std::fs::{File, Metadata};
use std::io::{self, BufReader, Read, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use conjet_launch_service::socket::Stream;
use conjet_launch_service::spec::{
    BIND_FILE_ENTRY, BIND_FILE_LIMIT, GID_BASE, ID_MAP_WIDTH, UID_BASE,
};

use super::bind::{component, open_at};

const ROOT: u64 = 1;
const REQUEST_HEADER: usize = 40;
const TRANSFER: usize = 64 * 1024;
const REQUEST_LIMIT: usize = TRANSFER + 4096;
const NODE_LIMIT: usize = 512;
const DIRECTORY_DEPTH: usize = 32;
const HANDLE_LIMIT: usize = 32;
const IDENTITY_XATTR: &CStr = c"com.conjet.bind.identity";
const HOST_FLAGS: libc::c_int = libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;

fn word(bytes: &[u8], offset: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(
        bytes
            .get(offset..offset + 4)
            .ok_or(io::ErrorKind::InvalidData)?
            .try_into()
            .expect("four-byte FUSE field"),
    ))
}

fn wide(bytes: &[u8], offset: usize) -> io::Result<u64> {
    Ok(u64::from_le_bytes(
        bytes
            .get(offset..offset + 8)
            .ok_or(io::ErrorKind::InvalidData)?
            .try_into()
            .expect("eight-byte FUSE field"),
    ))
}

fn put_word(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_wide(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn name(bytes: &[u8]) -> io::Result<CString> {
    let name = CStr::from_bytes_with_nul(bytes).map_err(|_| io::ErrorKind::InvalidInput)?;
    component(OsStr::from_bytes(name.to_bytes()))
}

fn linux_errno(error: &io::Error) -> i32 {
    match error.raw_os_error() {
        Some(libc::EFBIG) => 27,
        Some(libc::ENOTDIR) => 20,
        Some(libc::EISDIR) => 21,
        Some(libc::EROFS) => 30,
        Some(libc::EINVAL) => 22,
        Some(libc::ENOTSUP | libc::EOPNOTSUPP) => 95,
        Some(libc::ESTALE) => 116,
        Some(libc::ENOSYS) => 38,
        Some(libc::ENOSPC) => 28,
        Some(libc::EMFILE) => 24,
        _ => match error.kind() {
            io::ErrorKind::NotFound => 2,
            io::ErrorKind::PermissionDenied => 13,
            io::ErrorKind::AlreadyExists => 17,
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => 22,
            io::ErrorKind::Unsupported => 38,
            _ => 5,
        },
    }
}

#[derive(Clone, Copy)]
struct Identity {
    uid: u32,
    gid: u32,
}

impl Identity {
    const ROOT: Self = Self {
        uid: UID_BASE,
        gid: GID_BASE,
    };

    fn mapped(uid: u32, gid: u32) -> io::Result<Self> {
        if !(UID_BASE..UID_BASE + ID_MAP_WIDTH).contains(&uid)
            || !(GID_BASE..GID_BASE + ID_MAP_WIDTH).contains(&gid)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self { uid, gid })
    }

    fn for_host(workload_uid: Option<u64>) -> Self {
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        if workload_uid == Some(u64::from(uid))
            && uid != 0
            && uid < ID_MAP_WIDTH
            && gid < ID_MAP_WIDTH
        {
            Self {
                uid: UID_BASE + uid,
                gid: GID_BASE + gid,
            }
        } else {
            Self::ROOT
        }
    }

    fn read(file: &File, default: Self) -> io::Result<Self> {
        let mut bytes = [0u8; 8];
        let length = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                IDENTITY_XATTR.as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                0,
                0,
            )
        };
        if length < 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(libc::ENOATTR | libc::ENOTSUP | libc::EOPNOTSUPP) => Ok(default),
                _ => Err(error),
            };
        }
        if length as usize != bytes.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Self::mapped(word(&bytes, 0)?, word(&bytes, 4)?)
    }

    fn write(self, file: &File, default: Self) -> io::Result<()> {
        if self.uid == UID_BASE && self.gid == GID_BASE && default.uid == UID_BASE {
            return Ok(());
        }
        let mut bytes = [0u8; 8];
        put_word(&mut bytes, 0, self.uid);
        put_word(&mut bytes, 4, self.gid);
        let result = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                IDENTITY_XATTR.as_ptr(),
                bytes.as_ptr().cast(),
                bytes.len(),
                0,
                libc::XATTR_CREATE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

struct Node {
    inode: u64,
    parent: u64,
    name: CString,
}

struct OpenFile {
    file: File,
    node: u64,
    write: bool,
}

#[derive(PartialEq)]
struct ReadVersion {
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&Metadata> for ReadVersion {
    fn from(info: &Metadata) -> Self {
        Self {
            size: info.len(),
            modified: (info.mtime(), info.mtime_nsec()),
            changed: (info.ctime(), info.ctime_nsec()),
        }
    }
}

struct Files {
    root: File,
    single_file: bool,
    device: u64,
    writable: bool,
    host_identity: Identity,
    nodes: BTreeMap<u64, Node>,
    handles: BTreeMap<u64, OpenFile>,
    directories: BTreeMap<u64, Vec<(u64, CString, u32)>>,
    next: u64,
    events: Option<watch::Queue>,
    read_versions: Option<BTreeMap<u64, ReadVersion>>,
}

impl Files {
    fn new(root: File, writable: bool, host_identity: Identity) -> io::Result<Self> {
        let metadata = root.metadata()?;
        let single_file = metadata.is_file();
        if (single_file && writable) || !(single_file || metadata.is_dir()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            root,
            single_file,
            device: metadata.dev(),
            writable,
            host_identity,
            nodes: BTreeMap::new(),
            handles: BTreeMap::new(),
            directories: BTreeMap::new(),
            next: ROOT + 1,
            events: None,
            // Both relays revalidate a regular file on each OPEN. Never
            // retain pages across opens of mutable or single-file mounts.
            read_versions: (!writable && !single_file).then(BTreeMap::new),
        })
    }

    fn id(&mut self) -> u64 {
        let id = self.next;
        self.next += 1;
        id
    }

    fn regular(&self, file: &File) -> io::Result<Metadata> {
        self.check_regular(file.metadata()?)
    }

    fn check_regular(&self, info: Metadata) -> io::Result<Metadata> {
        if !info.is_file()
            || info.dev() != self.device
            || info.nlink() > 1
            || (!self.single_file && info.nlink() != 1)
            || (self.single_file && info.len() > BIND_FILE_LIMIT)
            || info.uid() != unsafe { libc::geteuid() }
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(info)
    }

    fn entry_info(&self, file: &File) -> io::Result<Metadata> {
        let info = file.metadata()?;
        if !info.is_dir() {
            return self.check_regular(info);
        }
        if self.single_file || info.dev() != self.device || info.uid() != unsafe { libc::geteuid() }
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(info)
    }

    fn directory(&self, mut id: u64) -> io::Result<File> {
        if self.single_file {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        let mut chain = Vec::new();
        while id != ROOT {
            if chain.len() == DIRECTORY_DEPTH {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let node = self.nodes.get(&id).ok_or(io::ErrorKind::NotFound)?;
            chain.push(node);
            id = node.parent;
        }
        let mut directory = self.root.try_clone()?;
        for node in chain.into_iter().rev() {
            directory = open_at(&directory, &node.name, HOST_FLAGS | libc::O_DIRECTORY, 0)?;
            if self.entry_info(&directory)?.ino() != node.inode {
                return Err(io::Error::from_raw_os_error(libc::ESTALE));
            }
        }
        Ok(directory)
    }

    // Reuse attributes for the burst of fstat calls around a read.
    // Leave entry_valid at zero so every path lookup still reaches the host.
    fn attr_valid_nsec(&self, info: &Metadata) -> u32 {
        if self.read_versions.is_some() && info.is_file() {
            1_000_000
        } else {
            0
        }
    }

    fn entry(
        &mut self,
        parent: u64,
        name: CString,
        info: &Metadata,
        identity: Identity,
    ) -> io::Result<(u64, Vec<u8>)> {
        let existing = self.nodes.iter().find_map(|(&id, node)| {
            (node.parent == parent && node.inode == info.ino() && node.name == name).then_some(id)
        });
        let id = if let Some(id) = existing {
            id
        } else {
            if self.nodes.len() >= NODE_LIMIT {
                return Err(io::Error::from_raw_os_error(libc::ENOSPC));
            }
            let id = self.id();
            self.nodes.insert(
                id,
                Node {
                    inode: info.ino(),
                    parent,
                    name,
                },
            );
            id
        };
        if info.is_file()
            && self
                .events
                .as_ref()
                .is_some_and(|events| !events.contains(id))
        {
            let file = self.reopen(id, libc::O_RDONLY)?;
            self.events.as_mut().unwrap().add(id, file)?;
        }
        let mut out = vec![0; 128];
        put_wide(&mut out, 0, id);
        put_wide(&mut out, 8, id);
        put_word(&mut out, 36, self.attr_valid_nsec(info));
        attr(&mut out[40..], id, info, identity);
        Ok((id, out))
    }

    fn open_source(&self, parent: u64, name: &CStr, flags: libc::c_int) -> io::Result<File> {
        if self.single_file {
            if parent != ROOT || name.to_bytes() != BIND_FILE_ENTRY.as_bytes() {
                return Err(io::ErrorKind::NotFound.into());
            }
            if flags != libc::O_RDONLY {
                return Err(io::Error::from_raw_os_error(libc::EROFS));
            }
            self.root.try_clone()
        } else if parent == ROOT {
            // openat borrows the pinned root. No need to duplicate its
            // descriptor for every lookup and open of a direct child.
            open_at(&self.root, name, HOST_FLAGS | flags, 0)
        } else {
            open_at(&self.directory(parent)?, name, HOST_FLAGS | flags, 0)
        }
    }

    fn reopen(&self, node: u64, flags: libc::c_int) -> io::Result<File> {
        let node = self.nodes.get(&node).ok_or(io::ErrorKind::NotFound)?;
        // Open without truncation until the inode check is complete.
        let file = self.open_source(node.parent, &node.name, flags & !libc::O_TRUNC)?;
        if self.entry_info(&file)?.ino() != node.inode {
            return Err(io::Error::from_raw_os_error(libc::ESTALE));
        }
        if flags & libc::O_TRUNC != 0 {
            self.regular(&file)?;
            file.set_len(0)?;
        }
        Ok(file)
    }

    fn require_write(&self) -> io::Result<()> {
        if self.writable {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(libc::EROFS))
        }
    }

    fn flags(&self, flags: u32) -> io::Result<(libc::c_int, bool)> {
        let access = match flags & 3 {
            0 => libc::O_RDONLY,
            1 => libc::O_WRONLY,
            2 => libc::O_RDWR,
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let write = access != libc::O_RDONLY;
        let truncate = flags & 0o1000 != 0;
        if write || truncate {
            self.require_write()?;
        }
        if truncate && !write {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let native = access | if truncate { libc::O_TRUNC } else { 0 };
        Ok((native, write))
    }

    fn handle(&mut self, file: File, node: u64, write: bool) -> io::Result<Vec<u8>> {
        if self.handles.len() + self.directories.len() >= HANDLE_LIMIT {
            return Err(io::Error::from_raw_os_error(libc::EMFILE));
        }
        let id = self.id();
        self.handles.insert(id, OpenFile { file, node, write });
        let mut out = vec![0; 16];
        put_wide(&mut out, 0, id);
        if self.single_file {
            // FOPEN_DIRECT_IO keeps reads on this file tied to the live
            // host descriptor instead of a stale guest page-cache entry.
            put_word(&mut out, 8, 1);
        }
        Ok(out)
    }

    fn opened(&self, node: u64, body: &[u8]) -> io::Result<&OpenFile> {
        self.handles
            .get(&wide(body, 0)?)
            .filter(|handle| handle.node == node)
            .ok_or_else(|| io::ErrorKind::NotFound.into())
    }

    fn rename(
        &mut self,
        parent: u64,
        destination: u64,
        before: CString,
        after: CString,
        exclusive: bool,
    ) -> io::Result<()> {
        self.require_write()?;
        let source = self.open_source(parent, &before, libc::O_RDONLY)?;
        let inode = self.regular(&source)?.ino();
        match self.open_source(destination, &after, libc::O_RDONLY) {
            Ok(target) => {
                self.regular(&target)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let from = self.directory(parent)?;
        let to = self.directory(destination)?;
        let rename = unsafe {
            if exclusive {
                libc::renameatx_np(
                    from.as_raw_fd(),
                    before.as_ptr(),
                    to.as_raw_fd(),
                    after.as_ptr(),
                    libc::RENAME_EXCL,
                )
            } else {
                libc::renameat(
                    from.as_raw_fd(),
                    before.as_ptr(),
                    to.as_raw_fd(),
                    after.as_ptr(),
                )
            }
        };
        if rename != 0 {
            return Err(io::Error::last_os_error());
        }
        for node in self.nodes.values_mut() {
            if node.parent == parent && node.inode == inode && node.name == before {
                node.parent = destination;
                node.name.clone_from(&after);
            }
        }
        Ok(())
    }

    fn open_directory(&mut self, node: u64) -> io::Result<Vec<u8>> {
        if self.handles.len() + self.directories.len() >= HANDLE_LIMIT {
            return Err(io::Error::from_raw_os_error(libc::EMFILE));
        }
        let parent = self.nodes.get(&node).map_or(ROOT, |entry| entry.parent);
        let mut entries = vec![(node, c".".to_owned(), 4), (parent, c"..".to_owned(), 4)];
        let mut names = Vec::new();
        if self.single_file {
            if node != ROOT {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            names.push(CString::new(BIND_FILE_ENTRY).expect("fixed bind file name"));
        } else {
            // Opening "." gives each listing an independent directory offset.
            let directory = open_at(
                &self.directory(node)?,
                c".",
                HOST_FLAGS | libc::O_DIRECTORY,
                0,
            )?;
            let stream = unsafe { libc::fdopendir(directory.as_raw_fd()) };
            if stream.is_null() {
                return Err(io::Error::last_os_error());
            }
            let _owned_by_stream = directory.into_raw_fd();
            struct Directory(*mut libc::DIR);
            impl Drop for Directory {
                fn drop(&mut self) {
                    unsafe {
                        libc::closedir(self.0);
                    }
                }
            }
            let stream = Directory(stream);
            loop {
                unsafe { *libc::__error() = 0 };
                let entry = unsafe { libc::readdir(stream.0) };
                if entry.is_null() {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(0) {
                        return Err(error);
                    }
                    break;
                }
                let entry = unsafe { &*entry };
                let name = unsafe { CStr::from_ptr(entry.d_name.as_ptr()) };
                if !matches!(entry.d_type, libc::DT_REG | libc::DT_DIR)
                    || matches!(name.to_bytes(), b"." | b"..")
                {
                    continue;
                }
                if names.len() >= NODE_LIMIT {
                    return Err(io::Error::from_raw_os_error(libc::ENOSPC));
                }
                names.push(name.to_owned());
            }
        }
        names.sort();
        for name in names {
            let file = match self.open_source(node, &name, libc::O_RDONLY) {
                Ok(file) => file,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let Ok(info) = self.entry_info(&file) else {
                continue;
            };
            let identity = Identity::read(&file, self.host_identity)?;
            let (child, _) = self.entry(node, name.clone(), &info, identity)?;
            entries.push((child, name, if info.is_dir() { 4 } else { 8 }));
        }
        let id = self.id();
        self.directories.insert(id, entries);
        let mut reply = vec![0; 16];
        put_wide(&mut reply, 0, id);
        Ok(reply)
    }

    fn read_directory(&self, body: &[u8]) -> io::Result<Vec<u8>> {
        let entries = self
            .directories
            .get(&wide(body, 0)?)
            .ok_or(io::ErrorKind::NotFound)?;
        let offset = usize::try_from(wide(body, 8)?).map_err(|_| io::ErrorKind::InvalidInput)?;
        let limit = (word(body, 16)? as usize).min(TRANSFER);
        let mut reply = Vec::new();
        for (index, (node, name, kind)) in entries.iter().enumerate().skip(offset) {
            let bytes = name.as_bytes();
            let size = (24 + bytes.len()).next_multiple_of(8);
            if reply.len() + size > limit {
                break;
            }
            let start = reply.len();
            reply.resize(start + size, 0);
            let record = &mut reply[start..];
            put_wide(record, 0, *node);
            put_wide(record, 8, index as u64 + 1);
            put_word(record, 16, bytes.len() as u32);
            put_word(record, 20, *kind);
            record[24..24 + bytes.len()].copy_from_slice(bytes);
        }
        Ok(reply)
    }

    fn create_directory(
        &mut self,
        parent: u64,
        name: CString,
        mode: libc::mode_t,
        identity: Identity,
    ) -> io::Result<Vec<u8>> {
        self.require_write()?;
        if self.nodes.len() >= NODE_LIMIT {
            return Err(io::Error::from_raw_os_error(libc::ENOSPC));
        }
        let directory = self.directory(parent)?;
        if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let child = open_at(&directory, &name, HOST_FLAGS | libc::O_DIRECTORY, 0)?;
        let info = self.entry_info(&child)?;
        let result = (|| {
            if unsafe { libc::fchmod(child.as_raw_fd(), mode) } != 0 {
                return Err(io::Error::last_os_error());
            }
            identity.write(&child, self.host_identity)?;
            self.entry(parent, name.clone(), &child.metadata()?, identity)
                .map(|(_, entry)| entry)
        })();
        if result.is_err()
            && open_at(&directory, &name, HOST_FLAGS | libc::O_DIRECTORY, 0)
                .and_then(|entry| entry.metadata())
                .is_ok_and(|entry| entry.ino() == info.ino())
        {
            unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), libc::AT_REMOVEDIR) };
        }
        result
    }

    fn dispatch(
        &mut self,
        opcode: u32,
        node: u64,
        body: &[u8],
        request_owner: Identity,
    ) -> io::Result<Vec<u8>> {
        match opcode {
            1 => {
                // FUSE_LOOKUP
                let name = name(body)?;
                let file = self.open_source(node, &name, libc::O_RDONLY)?;
                let info = self.entry_info(&file)?;
                let identity = if self.single_file {
                    Identity::ROOT
                } else {
                    Identity::read(&file, self.host_identity)?
                };
                self.entry(node, name, &info, identity)
                    .map(|(_, entry)| entry)
            }
            3 => {
                // FUSE_GETATTR
                let reopened;
                let file = if node == ROOT {
                    &self.root
                } else if word(body, 0).is_ok_and(|flags| flags & 1 != 0) {
                    &self
                        .opened(node, body.get(8..).ok_or(io::ErrorKind::InvalidData)?)?
                        .file
                } else {
                    reopened = self.reopen(node, libc::O_RDONLY)?;
                    &reopened
                };
                let info = file.metadata()?;
                let identity = if self.single_file {
                    Identity::ROOT
                } else if node == ROOT {
                    self.host_identity
                } else {
                    Identity::read(file, self.host_identity)?
                };
                let mut out = vec![0; 104];
                put_word(&mut out, 8, self.attr_valid_nsec(&info));
                let attributes = &mut out[16..];
                attr(attributes, node, &info, identity);
                if self.single_file && node == ROOT {
                    put_wide(attributes, 8, 0);
                    put_wide(attributes, 16, 0);
                    put_word(attributes, 60, libc::S_IFDIR as u32 | 0o555);
                    put_word(attributes, 64, 2);
                }
                Ok(out)
            }
            9 => {
                // FUSE_MKDIR
                let mode = (word(body, 0)? & 0o777) as libc::mode_t;
                let name = name(body.get(8..).ok_or(io::ErrorKind::InvalidData)?)?;
                let identity = Identity::mapped(request_owner.uid, request_owner.gid)?;
                self.create_directory(node, name, mode, identity)
            }
            10 | 11 => {
                // FUSE_UNLINK and FUSE_RMDIR
                self.require_write()?;
                let name = name(body)?;
                let flags = if opcode == 11 { libc::AT_REMOVEDIR } else { 0 };
                let directory = self.directory(node)?;
                let file = self.open_source(node, &name, libc::O_RDONLY)?;
                if self.entry_info(&file)?.is_dir() != (opcode == 11) {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(Vec::new())
            }
            12 | 45 => {
                // FUSE_RENAME and FUSE_RENAME2 within this leased tree.
                let destination = wide(body, 0)?;
                let (offset, exclusive) = if opcode == 45 {
                    let flags = word(body, 8)?;
                    if flags & !1 != 0 {
                        return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
                    }
                    (16, flags == 1)
                } else {
                    (8, false)
                };
                let names = body.get(offset..).ok_or(io::ErrorKind::InvalidData)?;
                let boundary = names
                    .iter()
                    .position(|byte| *byte == 0)
                    .ok_or(io::ErrorKind::InvalidInput)?
                    + 1;
                self.rename(
                    node,
                    destination,
                    name(&names[..boundary])?,
                    name(&names[boundary..])?,
                    exclusive,
                )?;
                Ok(Vec::new())
            }
            14 => {
                // FUSE_OPEN
                let (flags, write) = self.flags(word(body, 0)?)?;
                let file = self.reopen(node, flags)?;
                let info = self.regular(&file)?;
                let mut out = self.handle(file, node, write)?;
                if let Some(versions) = &mut self.read_versions {
                    // The node and inode were revalidated on this open. Reuse
                    // guest pages only for unchanged, high-resolution files.
                    // A read-only handle never has writes to flush on close.
                    let version = ReadVersion::from(&info);
                    let unchanged = info.ctime_nsec() != 0 && versions.get(&node) == Some(&version);
                    versions.insert(node, version);
                    const KEEP_CACHE: u32 = 1 << 1;
                    const NOFLUSH: u32 = 1 << 5;
                    put_word(
                        &mut out,
                        8,
                        NOFLUSH | if unchanged { KEEP_CACHE } else { 0 },
                    );
                }
                Ok(out)
            }
            15 => {
                // FUSE_READ
                let file = self.opened(node, body)?;
                let mut out = vec![0; (word(body, 16)? as usize).min(TRANSFER)];
                let count = file.file.read_at(&mut out, wide(body, 8)?)?;
                out.truncate(count);
                Ok(out)
            }
            16 => {
                // FUSE_WRITE
                let file = self.opened(node, body)?;
                if !file.write {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
                let offset = wide(body, 8)?;
                let size = word(body, 16)? as usize;
                if size > TRANSFER || offset.saturating_add(size as u64) > BIND_FILE_LIMIT {
                    return Err(io::Error::from_raw_os_error(libc::EFBIG));
                }
                let data = body.get(40..40 + size).ok_or(io::ErrorKind::InvalidData)?;
                let count = file.file.write_at(data, offset)?;
                let mut out = vec![0; 8];
                put_word(&mut out, 0, count as u32);
                Ok(out)
            }
            17 => {
                // FUSE_STATFS
                let mut out = vec![0; 80];
                let mut raw = std::mem::MaybeUninit::<libc::statfs>::uninit();
                if unsafe { libc::fstatfs(self.root.as_raw_fd(), raw.as_mut_ptr()) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                let raw = unsafe { raw.assume_init() };
                put_wide(&mut out, 0, raw.f_blocks);
                put_wide(&mut out, 8, raw.f_bfree);
                put_wide(&mut out, 16, raw.f_bavail);
                put_wide(&mut out, 24, raw.f_files);
                put_wide(&mut out, 32, raw.f_ffree);
                put_word(&mut out, 40, raw.f_bsize);
                put_word(&mut out, 44, 255);
                put_word(&mut out, 48, raw.f_bsize);
                Ok(out)
            }
            18 => {
                // FUSE_RELEASE
                self.opened(node, body)?;
                self.handles.remove(&wide(body, 0)?);
                Ok(Vec::new())
            }
            20 => {
                // FUSE_FSYNC
                self.opened(node, body)?.file.sync_all()?;
                Ok(Vec::new())
            }
            25 => {
                // FUSE_FLUSH
                self.opened(node, body)?;
                Ok(Vec::new())
            }
            26 => init(body),
            27 => self.open_directory(node), // FUSE_OPENDIR
            28 => self.read_directory(body), // FUSE_READDIR
            29 => {
                // FUSE_RELEASEDIR
                self.directories
                    .remove(&wide(body, 0)?)
                    .ok_or(io::ErrorKind::NotFound)?;
                Ok(Vec::new())
            }
            34 => Ok(Vec::new()), // FUSE_ACCESS, checked by the kernel using our attributes.
            35 => {
                // FUSE_CREATE
                self.require_write()?;
                if self.handles.len() + self.directories.len() >= HANDLE_LIMIT
                    || self.nodes.len() >= NODE_LIMIT
                {
                    return Err(io::Error::from_raw_os_error(libc::ENOSPC));
                }
                let (flags, write) = self.flags(word(body, 0)?)?;
                let mode = (word(body, 4)? & 0o777) as libc::mode_t;
                let name = name(body.get(16..).ok_or(io::ErrorKind::InvalidData)?)?;
                let identity = Identity::mapped(request_owner.uid, request_owner.gid)?;
                let directory = self.directory(node)?;
                let file = open_at(
                    &directory,
                    &name,
                    HOST_FLAGS | flags | libc::O_CREAT | libc::O_EXCL,
                    mode,
                )?;
                // The kernel has already applied the guest umask.
                let result = (|| {
                    if unsafe { libc::fchmod(file.as_raw_fd(), mode) } != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    identity.write(&file, self.host_identity)?;
                    let info = self.regular(&file)?;
                    self.entry(node, name.clone(), &info, identity)
                })();
                let (node, mut entry) = match result {
                    Ok(entry) => entry,
                    Err(error) => {
                        if self
                            .open_source(node, &name, libc::O_RDONLY)
                            .ok()
                            .and_then(|current| current.metadata().ok())
                            .zip(file.metadata().ok())
                            .is_some_and(|(current, created)| current.ino() == created.ino())
                        {
                            unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) };
                        }
                        return Err(error);
                    }
                };
                entry.extend(self.handle(file, node, write)?);
                Ok(entry)
            }
            38 => Ok(Vec::new()), // FUSE_DESTROY
            _ => Err(io::Error::from_raw_os_error(libc::ENOSYS)),
        }
    }
}

fn attr(out: &mut [u8], id: u64, info: &Metadata, identity: Identity) {
    put_wide(out, 0, id);
    put_wide(out, 8, info.size());
    put_wide(out, 16, info.blocks());
    put_wide(out, 24, info.atime().max(0) as u64);
    put_wide(out, 32, info.mtime().max(0) as u64);
    put_wide(out, 40, info.ctime().max(0) as u64);
    put_word(out, 48, info.atime_nsec() as u32);
    put_word(out, 52, info.mtime_nsec() as u32);
    put_word(out, 56, info.ctime_nsec() as u32);
    put_word(out, 60, info.mode() & 0o170777);
    put_word(out, 64, info.nlink().min(u32::MAX as u64) as u32);
    put_word(out, 68, identity.uid);
    put_word(out, 72, identity.gid);
    put_word(out, 80, 4096);
}

fn init(body: &[u8]) -> io::Result<Vec<u8>> {
    if word(body, 0)? != 7 || word(body, 4)? < 31 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let flags = word(body, 12)?;
    let mut out = vec![0; 64];
    put_word(&mut out, 0, 7);
    put_word(&mut out, 4, 31);
    put_word(&mut out, 12, flags & (1 << 3 | 1 << 5 | 1 << 22)); // ATOMIC_O_TRUNC | BIG_WRITES | MAX_PAGES
    put_word(&mut out, 20, TRANSFER as u32);
    put_word(&mut out, 24, 1);
    out[28..30].copy_from_slice(&16u16.to_le_bytes());
    Ok(out)
}

fn deliver_events(files: &mut Files, writer: &Mutex<Stream>) -> io::Result<()> {
    if let Some(events) = &mut files.events {
        let pending = events.pending()?;
        if !pending.is_empty() {
            let mut writer = writer.lock().unwrap();
            writer.deadline(Some(Instant::now() + Duration::from_secs(5)));
            for (node, kind) in pending {
                writer.write_all(&conjet_launch_service::bind_events::frame(node, kind))?;
            }
        }
    }
    Ok(())
}

pub(super) fn serve(
    stream: Stream,
    writer: &Mutex<Stream>,
    source: File,
    writable: bool,
    workload_uid: Option<u64>,
    guest_port: bool,
) -> io::Result<()> {
    let mut files = Files::new(source, writable, Identity::for_host(workload_uid))?;
    // Most requests fit in one read. Keep any bytes from the next frame
    // (including flow-control acknowledgements) in the same reader.
    let mut stream = BufReader::with_capacity(4096, stream);
    let mut buffer = vec![0; REQUEST_LIMIT];
    loop {
        // Stream::read already polls. Only an idle event watcher needs
        // a timed wakeup when there is no buffered request to service.
        if files.events.is_some() && stream.buffer().is_empty() {
            deliver_events(&mut files, writer)?;
            let deadline = Some(Instant::now() + Duration::from_millis(50));
            match stream.get_ref().readable(deadline) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::TimedOut => continue,
                Err(error) => return Err(error),
            }
        }
        // Drain old-node events before a replacement lookup can return its new ID.
        deliver_events(&mut files, writer)?;
        let received = stream.read(&mut buffer[..REQUEST_HEADER])?;
        if guest_port && received == 0 {
            // QEMU closes the virtio channel at VM shutdown.
            return Ok(());
        }
        stream.read_exact(&mut buffer[received..REQUEST_HEADER])?;
        let length = word(&buffer, 0)? as usize;
        if !(REQUEST_HEADER..=REQUEST_LIMIT).contains(&length) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        stream.read_exact(&mut buffer[REQUEST_HEADER..length])?;
        let opcode = word(&buffer, 4)?;
        if opcode == 0 {
            return if length == REQUEST_HEADER && buffer[4..REQUEST_HEADER] == [0; 36] {
                Ok(())
            } else {
                Err(io::ErrorKind::InvalidData.into())
            };
        }
        if matches!(opcode, 2 | 42) {
            continue;
        } // FORGET, BATCH_FORGET
        if !guest_port
            && opcode == 26
            && word(&buffer, 36)? == conjet_launch_service::bind_events::INIT_MARKER
        {
            files.events = Some(watch::Queue::new()?);
        }
        let unique = wide(&buffer, 8)?;
        let node = wide(&buffer, 16)?;
        let request_owner = Identity {
            uid: word(&buffer, 24)?,
            gid: word(&buffer, 28)?,
        };
        let result = files.dispatch(opcode, node, &buffer[REQUEST_HEADER..length], request_owner);
        if guest_port && !writable && matches!(opcode, 18 | 29) {
            // The guest already acknowledged this read-only handle release.
            // Apply it in stream order and fail closed on an invalid handle.
            result?;
            continue;
        }
        if result.is_ok() && matches!(opcode, 4 | 16) {
            if let Some(events) = &mut files.events {
                events.written(node)?;
            }
        }
        // A rename may race the lookup itself. Drain again before returning
        // the replacement ID, so the old inode receives its terminal event.
        deliver_events(&mut files, writer)?;
        let (payload, error) = match result {
            Ok(payload) => (payload, 0),
            Err(error) => (Vec::new(), -linux_errno(&error)),
        };
        // Reuse the consumed request frame. Deliver a single response to the
        // transport rather than waking the guest separately for the header.
        let size = 16 + payload.len();
        let reply = buffer.get_mut(..size).ok_or(io::ErrorKind::InvalidData)?;
        put_word(reply, 0, size as u32);
        put_word(reply, 4, error as u32);
        put_wide(reply, 8, unique);
        reply[16..].copy_from_slice(&payload);
        let mut writer = writer.lock().unwrap();
        writer.deadline(Some(Instant::now() + Duration::from_secs(5)));
        if guest_port {
            // Never queue a second page before the guest consumed the first.
            // Only QEMU's synchronous relay uses this flow-control byte.
            for (index, part) in reply.chunks(4096).enumerate() {
                if index > 0 {
                    let mut ack = [0];
                    stream
                        .get_mut()
                        .deadline(Some(Instant::now() + Duration::from_secs(5)));
                    stream.read_exact(&mut ack)?;
                    stream.get_mut().deadline(None);
                    if ack != [b'+'] {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                }
                writer.write_all(part)?;
            }
        } else {
            writer.write_all(reply)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn read_only_attr_timeout_never_caches_names_or_directories() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("value"), b"hello").unwrap();
        fs::create_dir(root.path().join("child")).unwrap();
        let mut files =
            Files::new(File::open(root.path()).unwrap(), false, Identity::ROOT).unwrap();
        let mut writable =
            Files::new(File::open(root.path()).unwrap(), true, Identity::ROOT).unwrap();
        let entry = writable
            .dispatch(1, ROOT, b"value\0", Identity::ROOT)
            .unwrap();
        assert_eq!(&entry[16..40], &[0; 24]);
        assert!(writable.read_versions.is_none());
        let single = Files::new(
            File::open(root.path().join("value")).unwrap(),
            false,
            Identity::ROOT,
        )
        .unwrap();
        assert!(single.read_versions.is_none());
        for (name, expected) in [(b"value\0", 1_000_000), (b"child\0", 0)] {
            let entry = files.dispatch(1, ROOT, name, Identity::ROOT).unwrap();
            assert_eq!(&entry[16..36], &[0; 20]);
            assert_eq!(word(&entry, 36).unwrap(), expected);
            let node = wide(&entry, 0).unwrap();
            let stat = files.dispatch(3, node, &[0; 16], Identity::ROOT).unwrap();
            assert_eq!(word(&stat, 8).unwrap(), expected);
        }
    }

    #[test]
    fn read_only_pages_require_a_fresh_open_and_unchanged_host_version() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("value");
        fs::write(&path, b"first").unwrap();
        let mut files =
            Files::new(File::open(root.path()).unwrap(), false, Identity::ROOT).unwrap();
        let entry = files.dispatch(1, ROOT, b"value\0", Identity::ROOT).unwrap();
        let node = wide(&entry, 0).unwrap();
        let mut open = || {
            files
                .dispatch(14, node, &[0; 4], Identity::ROOT)
                .map(|out| word(&out, 8).unwrap())
        };
        assert_eq!(open().unwrap(), 1 << 5);
        let cached = open().unwrap() & (1 << 1) != 0;
        assert_eq!(cached, path.metadata().unwrap().ctime_nsec() != 0);
        fs::write(&path, b"other").unwrap();
        File::open(&path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        assert_eq!(open().unwrap(), 1 << 5);
        fs::rename(&path, root.path().join("old")).unwrap();
        fs::write(&path, b"third").unwrap();
        assert!(open().is_err());
    }

    #[test]
    fn truncate_is_negotiated_and_only_applied_to_the_pinned_writable_inode() {
        let mut hello = [0; 16];
        put_word(&mut hello, 0, 7);
        put_word(&mut hello, 4, 31);
        put_word(&mut hello, 12, 1 << 3);
        assert_eq!(word(&init(&hello).unwrap(), 12).unwrap(), 1 << 3);
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("value");
        fs::write(&path, b"before").unwrap();
        let mut files = Files::new(File::open(root.path()).unwrap(), true, Identity::ROOT).unwrap();
        let entry = files.dispatch(1, ROOT, b"value\0", Identity::ROOT).unwrap();
        let node = wide(&entry, 0).unwrap();
        let flags = 0o1001u32.to_le_bytes();
        files.dispatch(14, node, &flags, Identity::ROOT).unwrap();
        assert!(fs::read(&path).unwrap().is_empty());
        fs::rename(&path, root.path().join("previous")).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(files.dispatch(14, node, &flags, Identity::ROOT).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
    }

    #[test]
    fn host_replacement_notifies_old_node_and_reattached_node_gets_write() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file"), b"first").unwrap();
        let mut files = Files::new(File::open(root.path()).unwrap(), true, Identity::ROOT).unwrap();
        files.events = Some(watch::Queue::new().unwrap());
        let old = files.dispatch(1, ROOT, b"file\0", Identity::ROOT).unwrap();
        let old = wide(&old, 0).unwrap();
        fs::write(root.path().join("replacement"), b"second").unwrap();
        fs::rename(root.path().join("replacement"), root.path().join("file")).unwrap();
        let pending = files.events.as_mut().unwrap().pending().unwrap();
        assert_eq!(pending, [(old, conjet_launch_service::bind_events::DELETE)]);
        let new = files.dispatch(1, ROOT, b"file\0", Identity::ROOT).unwrap();
        let new = wide(&new, 0).unwrap();
        assert_ne!(old, new);
        fs::write(root.path().join("file"), b"third").unwrap();
        assert_eq!(
            files.events.as_mut().unwrap().pending().unwrap(),
            [(new, conjet_launch_service::bind_events::MODIFY)]
        );
        assert_eq!(fs::read(root.path().join("file")).unwrap(), b"third");
        assert!(files.events.as_mut().unwrap().pending().unwrap().is_empty());
    }

    #[test]
    fn coalesced_events_drain_more_than_one_batch_without_loss() {
        let root = tempfile::tempdir().unwrap();
        let mut queue = watch::Queue::new().unwrap();
        for id in 2..=66 {
            let path = root.path().join(id.to_string());
            fs::write(&path, b"first").unwrap();
            queue.add(id, File::open(&path).unwrap()).unwrap();
        }
        for id in 2..=66 {
            fs::write(root.path().join(id.to_string()), b"changed").unwrap();
        }
        let actual = queue.pending().unwrap();
        let expected: Vec<_> = (2..=66)
            .map(|id| (id, conjet_launch_service::bind_events::MODIFY))
            .collect();
        assert_eq!(actual, expected);
        assert!(queue.pending().unwrap().is_empty());
    }

    #[test]
    fn guest_write_baseline_suppresses_duplicate_host_event() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        fs::write(&path, b"first").unwrap();
        let mut queue = watch::Queue::new().unwrap();
        queue.add(2, File::open(&path).unwrap()).unwrap();
        fs::write(&path, b"guest write").unwrap();
        queue.written(2).unwrap();
        assert!(queue.pending().unwrap().is_empty());
        fs::write(&path, b"later host write").unwrap();
        assert_eq!(
            queue.pending().unwrap(),
            [(2, conjet_launch_service::bind_events::MODIFY)]
        );
    }

    #[test]
    fn directory_listing_pages_regular_files_and_releases_the_snapshot() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("a.sql"), b"select 1").unwrap();
        fs::write(root.path().join("b.sql"), b"select 2").unwrap();
        std::os::unix::fs::symlink("a.sql", root.path().join("link")).unwrap();
        let mut files =
            Files::new(File::open(root.path()).unwrap(), false, Identity::ROOT).unwrap();
        let opened = files.dispatch(27, ROOT, &[], Identity::ROOT).unwrap();
        let mut body = vec![0u8; 40];
        put_wide(&mut body, 0, wide(&opened, 0).unwrap());
        put_word(&mut body, 16, 32);
        for expected in [b".".as_slice(), b"..", b"a.sql", b"b.sql"] {
            let record = files.dispatch(28, ROOT, &body, Identity::ROOT).unwrap();
            assert_eq!(
                &record[24..24 + word(&record, 16).unwrap() as usize],
                expected
            );
            put_wide(&mut body, 8, wide(&record, 8).unwrap());
        }
        assert!(files
            .dispatch(28, ROOT, &body, Identity::ROOT)
            .unwrap()
            .is_empty());
        files.dispatch(29, ROOT, &body, Identity::ROOT).unwrap();
        assert!(files.dispatch(28, ROOT, &body, Identity::ROOT).is_err());
    }

    #[test]
    fn nested_directories_keep_their_mode_and_remain_below_the_lease() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("mount");
        fs::create_dir(&root).unwrap();
        let user = Identity::mapped(UID_BASE + 1234, GID_BASE + 2345).unwrap();
        let mut files = Files::new(File::open(&root).unwrap(), true, user).unwrap();
        let attr = files.dispatch(3, ROOT, &[], user).unwrap();
        assert_eq!(word(&attr, 16 + 68).unwrap(), user.uid);

        let mut mkdir = vec![0; 8];
        put_word(&mut mkdir, 0, 0o750);
        mkdir.extend_from_slice(b"nested\0");
        let nested = files.dispatch(9, ROOT, &mkdir, user).unwrap();
        assert_eq!(word(&nested, 40 + 60).unwrap() & 0o777, 0o750);
        let id = wide(&nested, 0).unwrap();
        fs::write(root.join("nested").join("model.yaml"), b"kind: Service").unwrap();
        let file = files.dispatch(1, id, b"model.yaml\0", user).unwrap();
        assert_eq!(word(&file, 40 + 68).unwrap(), user.uid);

        let moved = scratch.path().join("moved");
        fs::rename(root.join("nested"), &moved).unwrap();
        std::os::unix::fs::symlink(&moved, root.join("nested")).unwrap();
        assert!(files.dispatch(1, id, b"model.yaml\0", user).is_err());
        assert!(files.dispatch(9, id, &mkdir, user).is_err());
        assert!(!moved.join("nested").exists());
    }

    #[test]
    fn directory_create_and_rename_preserve_guest_identity_and_host_mode() {
        let scratch = tempfile::tempdir().unwrap();
        fs::write(scratch.path().join("untouched"), b"host").unwrap();
        let root = File::open(scratch.path()).unwrap();
        let mut files = Files::new(root.try_clone().unwrap(), true, Identity::ROOT).unwrap();
        let user = Identity::mapped(UID_BASE + 1234, GID_BASE + 2345).unwrap();
        let mut create = vec![0; 16];
        put_word(&mut create, 0, 2);
        put_word(&mut create, 4, 0o640);
        create.extend_from_slice(b"draft\0");
        let created = files.dispatch(35, ROOT, &create, user).unwrap();
        assert_eq!(word(&created, 40 + 68).unwrap(), user.uid);
        assert_eq!(word(&created, 40 + 72).unwrap(), user.gid);
        assert_eq!(word(&created, 40 + 60).unwrap() & 0o777, 0o640);

        let node = wide(&created, 0).unwrap();
        let mut rename = vec![0; 16];
        put_wide(&mut rename, 0, ROOT);
        put_word(&mut rename, 8, 1);
        rename.extend_from_slice(b"draft\0final\0");
        files.dispatch(45, ROOT, &rename, user).unwrap();
        let attr = files.dispatch(3, node, &[], user).unwrap();
        assert_eq!(word(&attr, 16 + 68).unwrap(), user.uid);
        assert!(!scratch.path().join("draft").exists());

        let mut other = Files::new(root, false, Identity::ROOT).unwrap();
        let renamed = other.dispatch(1, ROOT, b"final\0", Identity::ROOT).unwrap();
        assert_eq!(word(&renamed, 40 + 68).unwrap(), user.uid);
        assert_eq!(word(&renamed, 40 + 72).unwrap(), user.gid);
        assert_eq!(fs::read(scratch.path().join("untouched")).unwrap(), b"host");
        assert_eq!(
            other
                .dispatch(10, ROOT, b"final\0", Identity::ROOT)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
    }

    #[test]
    fn a_read_only_file_exports_one_leaf_and_follows_the_owned_inode() {
        let scratch = tempfile::tempdir().unwrap();
        let path = scratch.path().join("owned");
        fs::write(&path, b"first").unwrap();
        let source = File::open(&path).unwrap();
        assert!(Files::new(source.try_clone().unwrap(), true, Identity::ROOT).is_err());
        let mut files = Files::new(source, false, Identity::ROOT).unwrap();
        let root = files.dispatch(3, ROOT, &[], Identity::ROOT).unwrap();
        assert_eq!(word(&root, 16 + 60).unwrap() & 0o170000, 0o040000);
        assert!(files.dispatch(1, ROOT, b"other\0", Identity::ROOT).is_err());

        let entry = files
            .dispatch(1, ROOT, b"source\0", Identity::ROOT)
            .unwrap();
        let node = wide(&entry, 0).unwrap();
        assert_eq!(word(&entry, 40 + 60).unwrap() & 0o170000, 0o100000);
        assert_eq!(
            files
                .dispatch(14, node, &1u32.to_le_bytes(), Identity::ROOT)
                .unwrap_err()
                .raw_os_error(),
            Some(libc::EROFS)
        );
        let opened = files
            .dispatch(14, node, &0u32.to_le_bytes(), Identity::ROOT)
            .unwrap();
        assert_eq!(word(&opened, 8).unwrap(), 1);
        let mut read = [0; 40];
        put_wide(&mut read, 0, wide(&opened, 0).unwrap());
        put_word(&mut read, 16, 64);
        assert_eq!(
            files.dispatch(15, node, &read, Identity::ROOT).unwrap(),
            b"first"
        );
        fs::write(&path, b"updated").unwrap();
        assert_eq!(
            files.dispatch(15, node, &read, Identity::ROOT).unwrap(),
            b"updated"
        );
        let replacement = scratch.path().join("replacement");
        fs::write(&replacement, b"new inode").unwrap();
        fs::rename(replacement, path).unwrap();
        assert_eq!(
            files.dispatch(15, node, &read, Identity::ROOT).unwrap(),
            b"updated"
        );
    }
}
