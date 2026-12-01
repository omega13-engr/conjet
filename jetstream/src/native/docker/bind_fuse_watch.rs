//! One coalescing kqueue registration per admitted regular FUSE node.
use super::*;
use std::os::fd::FromRawFd;

#[derive(PartialEq)]
struct Stamp(u64, i64, i64);
fn stamp(info: &Metadata) -> Stamp {
    Stamp(info.len(), info.mtime(), info.mtime_nsec())
}
struct Watched {
    file: File,
    stamp: Stamp,
}
pub(super) struct Queue {
    queue: File,
    files: BTreeMap<u64, Watched>,
}

impl Queue {
    pub(super) fn new() -> io::Result<Self> {
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let queue = unsafe { File::from_raw_fd(fd) };
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            queue,
            files: BTreeMap::new(),
        })
    }
    pub(super) fn contains(&self, node: u64) -> bool {
        self.files.contains_key(&node)
    }
    pub(super) fn add(&mut self, node: u64, file: File) -> io::Result<()> {
        if self.files.len() >= NODE_LIMIT {
            return Err(io::Error::from_raw_os_error(libc::ENOSPC));
        }
        let state = stamp(&file.metadata()?);
        let event = libc::kevent {
            ident: file.as_raw_fd() as usize,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_DELETE | libc::NOTE_RENAME,
            data: 0,
            udata: node as usize as *mut libc::c_void,
        };
        if unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &event,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
        {
            return Err(io::Error::last_os_error());
        }
        self.files.insert(node, Watched { file, stamp: state });
        Ok(())
    }
    pub(super) fn written(&mut self, node: u64) -> io::Result<()> {
        if let Some(file) = self.files.get_mut(&node) {
            file.stamp = stamp(&file.file.metadata()?);
        }
        Ok(())
    }
    pub(super) fn pending(&mut self) -> io::Result<Vec<(u64, u32)>> {
        let mut result = BTreeMap::new();
        let timeout = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // kqueue coalesces flags per descriptor instead of allocating a log.
        // Bound each turn, even if a writer continually dirties the same node.
        for _ in 0..NODE_LIMIT.div_ceil(64) {
            let mut events: [libc::kevent; 64] = unsafe { std::mem::zeroed() };
            let count = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    64,
                    &timeout,
                )
            };
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            for event in &events[..count as usize] {
                if event.flags & libc::EV_ERROR != 0 {
                    return Err(io::Error::from_raw_os_error(event.data as i32));
                }
                let node = event.udata as usize as u64;
                let Some(watched) = self.files.get_mut(&node) else {
                    continue;
                };
                let info = watched.file.metadata()?;
                let kind = if info.nlink() == 0 {
                    Some(conjet_launch_service::bind_events::DELETE)
                } else if event.fflags & libc::NOTE_RENAME != 0 {
                    Some(conjet_launch_service::bind_events::MOVE)
                } else if watched.stamp != stamp(&info) {
                    Some(conjet_launch_service::bind_events::MODIFY)
                } else {
                    None
                };
                watched.stamp = stamp(&info);
                if let Some(kind) = kind {
                    // A terminal event wins over a preceding modify in this turn.
                    if result
                        .get(&node)
                        .is_none_or(|prior| *prior == conjet_launch_service::bind_events::MODIFY)
                    {
                        result.insert(node, kind);
                    }
                    if kind != conjet_launch_service::bind_events::MODIFY {
                        self.files.remove(&node);
                    }
                }
            }
            if count < 64 {
                break;
            }
        }
        Ok(result.into_iter().collect())
    }
}
