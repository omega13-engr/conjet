use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::security::checked;

const FSOPEN_CLOEXEC: libc::c_uint = 1;
const FSCONFIG_SET_STRING: libc::c_uint = 1;
const FSCONFIG_CMD_CREATE: libc::c_uint = 6;
const FSMOUNT_CLOEXEC: libc::c_uint = 1;
const MOVE_MOUNT_F_EMPTY_PATH: libc::c_uint = 4;
const SAFE: u64 = libc::MOUNT_ATTR_NOSUID | libc::MOUNT_ATTR_NODEV | libc::MOUNT_ATTR_NOEXEC;
const RESOLVE_BENEATH: u64 = 0x08;
const RESOLVE_NO_SYMLINKS: u64 = 0x04;

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

fn setup<T>(name: &str, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| io::Error::new(error.kind(), format!("{name}: {error}")))
}

pub(crate) enum WorkloadMount {
    Process,
    SharedMemory,
}

fn open_result(descriptor: libc::c_long) -> io::Result<OwnedFd> {
    if descriptor < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(descriptor as i32) })
    }
}

/// Attach only a detached kernel mount to an existing, verified destination.
pub(crate) fn attach(mount: &OwnedFd, target: &Path) -> io::Result<()> {
    let target = CString::new(target.as_os_str().as_bytes())?;
    checked(unsafe {
        libc::syscall(
            libc::SYS_move_mount,
            mount.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_FDCWD,
            target.as_ptr(),
            MOVE_MOUNT_F_EMPTY_PATH,
        ) as i32
    })
}

pub(crate) fn from_owner(root: &File, kind: WorkloadMount) -> io::Result<OwnedFd> {
    let (relative, expected) = match kind {
        WorkloadMount::Process => (c"proc", libc::PROC_SUPER_MAGIC),
        WorkloadMount::SharedMemory => (c"dev/shm", libc::TMPFS_MAGIC),
    };
    let how = OpenHow {
        flags: (libc::O_DIRECTORY | libc::O_PATH | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS,
    };
    let source = open_result(unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            relative.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    })?;
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    checked(unsafe { libc::fstatfs(source.as_raw_fd(), fs.as_mut_ptr()) })?;
    if unsafe { fs.assume_init() }.f_type != expected as u64 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "owned namespace mount changed filesystem",
        ));
    }
    open_result(unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            source.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH | libc::OPEN_TREE_CLONE as i32 | libc::O_CLOEXEC,
        )
    })
}

fn borrow_from_workload(owner: &OwnedFd, kind: WorkloadMount) -> io::Result<OwnedFd> {
    let original = File::open("/proc/self/ns/mnt")?;
    let donor = crate::exec_fixture::target_mount_namespace(owner)?;
    let root = crate::exec_fixture::target_root(owner)?;
    // open_tree cannot clone a mount outside the caller's mount namespace.
    // This one-use helper enters the pinned donor only to clone the verified
    // mount, then restores its own view before resuming workload setup.
    setup(
        "enter donor mount namespace",
        checked(unsafe { libc::setns(donor.as_raw_fd(), libc::CLONE_NEWNS) }),
    )?;
    let copied = from_owner(&root, kind);
    setup(
        "restore launch helper mount namespace",
        checked(unsafe { libc::setns(original.as_raw_fd(), libc::CLONE_NEWNS) }),
    )?;
    copied
}

/// Create a narrow, read-only procfs view while still in the guest's user
/// namespace. A workload that opts into the guest PID namespace retains
/// its own UID map and only gets the process entries its mapped UID can read.
pub(crate) fn guest_proc() -> io::Result<OwnedFd> {
    create(
        c"proc",
        &[(c"subset", c"pid"), (c"hidepid", c"2")],
        SAFE | libc::MOUNT_ATTR_RDONLY,
    )
}

pub(crate) const REPORT_TRIGGER: &CStr = c"/sys/module/page_reporting/parameters/report_trigger";

/// Called only by native PID 1, before cgroup setup or any helpers. Both
/// launchd and reclaimd need this one control. Never expose the rest of
/// writable sysfs to a workload or leave it attached on a failed lookup.
pub(crate) fn install_report_trigger() -> io::Result<()> {
    let sysfs = create(c"sysfs", &[], SAFE)?;
    attach(&sysfs, Path::new("/sys"))?;
    drop(sysfs);
    // OPEN_TREE_CLONE requires an attached source in our mount namespace.
    let trigger = open_result(unsafe {
        libc::syscall(
            libc::SYS_open_tree,
            libc::AT_FDCWD,
            REPORT_TRIGGER.as_ptr(),
            libc::OPEN_TREE_CLONE as i32 | libc::O_CLOEXEC | libc::AT_SYMLINK_NOFOLLOW,
        )
    });
    checked(unsafe { libc::umount(c"/sys".as_ptr()) })?;
    let trigger = match trigger {
        Ok(file) => file,
        // Older kernels retain ordinary asynchronous free page reporting.
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    let target = Path::new(std::ffi::OsStr::from_bytes(REPORT_TRIGGER.to_bytes()));
    std::fs::create_dir_all(target.parent().expect("report control directory"))?;
    File::create_new(target)?;
    attach(&trigger, target)
}

fn create(name: &CStr, settings: &[(&CStr, &CStr)], flags: u64) -> io::Result<OwnedFd> {
    let context =
        open_result(unsafe { libc::syscall(libc::SYS_fsopen, name.as_ptr(), FSOPEN_CLOEXEC) })?;
    for (key, value) in settings {
        checked(unsafe {
            libc::syscall(
                libc::SYS_fsconfig,
                context.as_raw_fd(),
                FSCONFIG_SET_STRING,
                key.as_ptr(),
                value.as_ptr(),
                0,
            ) as i32
        })?;
    }
    checked(unsafe {
        libc::syscall(
            libc::SYS_fsconfig,
            context.as_raw_fd(),
            FSCONFIG_CMD_CREATE,
            std::ptr::null::<libc::c_char>(),
            std::ptr::null::<libc::c_char>(),
            0,
        ) as i32
    })?;
    open_result(unsafe {
        libc::syscall(
            libc::SYS_fsmount,
            context.as_raw_fd(),
            FSMOUNT_CLOEXEC,
            flags as u32,
        )
    })
}

#[derive(Default)]
pub(crate) struct PinnedTargets {
    pub pid: Option<OwnedFd>,
    pub ipc: Option<OwnedFd>,
}

impl PinnedTargets {
    pub(crate) fn send(&self, socket: i32) -> io::Result<()> {
        let descriptors: Vec<_> = [self.pid.as_ref(), self.ipc.as_ref()]
            .into_iter()
            .flatten()
            .map(AsRawFd::as_raw_fd)
            .collect();
        if descriptors.is_empty() {
            return Ok(());
        }
        crate::exec_fixture::send_descriptors(socket, b'J', &descriptors)
    }

    pub(crate) fn receive(spec: Option<&crate::spec::LaunchSpec>) -> io::Result<Self> {
        use crate::namespaces::{IpcNamespace, PidNamespace};
        let Some(spec) = spec else {
            return Ok(Self::default());
        };
        let pid = matches!(spec.namespaces.pid, PidNamespace::Workload(_));
        let ipc = matches!(
            spec.namespaces.ipc,
            IpcNamespace::Workload(_) | IpcNamespace::Guest
        );
        if !pid && !ipc {
            return Ok(Self::default());
        }
        let (b'J', descriptors) = crate::exec_fixture::receive_event(0)?
            .ok_or_else(|| io::Error::other("missing owned namespace descriptors"))?
        else {
            return Err(io::Error::other("invalid owned namespace event"));
        };
        if descriptors.len() != usize::from(pid) + usize::from(ipc) {
            return Err(io::Error::other(
                "unexpected owned namespace descriptor count",
            ));
        }
        let mut items = descriptors.into_iter();
        Ok(Self {
            pid: pid.then(|| items.next().expect("owned PID target")),
            ipc: ipc.then(|| items.next().expect("owned IPC target")),
        })
    }

    pub(crate) fn plan<'a>(
        &'a self,
        process: Option<&crate::spec::LaunchSpec>,
    ) -> io::Result<NamespacePlan<'a>> {
        use crate::namespaces::{IpcNamespace, PidNamespace};
        let mut plan = NamespacePlan {
            clone_flags: libc::CLONE_NEWPID | libc::CLONE_NEWIPC,
            mounts: NamespaceMounts::default(),
            guest_shm: None,
        };
        let Some(spec) = process else { return Ok(plan) };
        if let PidNamespace::Guest | PidNamespace::Workload(_) = &spec.namespaces.pid {
            plan.clone_flags &= !libc::CLONE_NEWPID;
            let proc = if let Some(target) = &self.pid {
                let proc = setup(
                    "clone PID owner procfs",
                    borrow_from_workload(target, WorkloadMount::Process),
                )?;
                setup(
                    "join owned PID namespace",
                    checked(unsafe { libc::setns(target.as_raw_fd(), libc::CLONE_NEWPID) }),
                )?;
                proc
            } else {
                setup("create the guest PID proc view", guest_proc())?
            };
            plan.mounts.proc = Some(proc);
        }
        match &spec.namespaces.ipc {
            IpcNamespace::Private | IpcNamespace::Shareable => {}
            IpcNamespace::WithoutSharedMemory => plan.mounts.no_shm = true,
            IpcNamespace::Guest => {
                plan.clone_flags &= !libc::CLONE_NEWIPC;
                plan.guest_shm = Some(self.ipc.as_ref().expect("guest shared memory mount"));
            }
            IpcNamespace::Workload(_) => {
                plan.clone_flags &= !libc::CLONE_NEWIPC;
                let target = self.ipc.as_ref().expect("owned IPC namespace");
                let shared = setup(
                    "clone IPC owner shared memory",
                    borrow_from_workload(target, WorkloadMount::SharedMemory),
                )?;
                plan.mounts.shm = Some(shared);
                setup(
                    "join owned IPC namespace",
                    checked(unsafe { libc::setns(target.as_raw_fd(), libc::CLONE_NEWIPC) }),
                )?;
            }
        }
        Ok(plan)
    }
}

pub(crate) struct NamespacePlan<'a> {
    pub clone_flags: libc::c_int,
    pub mounts: NamespaceMounts,
    guest_shm: Option<&'a OwnedFd>,
}

impl NamespacePlan<'_> {
    pub(crate) fn shared_memory(&self) -> Option<&OwnedFd> {
        self.guest_shm.or(self.mounts.shm.as_ref())
    }
}

#[derive(Default)]
pub(crate) struct NamespaceMounts {
    pub proc: Option<OwnedFd>,
    pub shm: Option<OwnedFd>,
    pub no_shm: bool,
}

pub(crate) fn guest_shm() -> io::Result<OwnedFd> {
    let shared = Path::new("/dev/shm");
    match std::fs::symlink_metadata(shared) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(io::Error::other("invalid guest /dev/shm target")),
        Err(error) if error.kind() == ErrorKind::NotFound => std::fs::create_dir(shared)?,
        Err(error) => return Err(error),
    }
    let root = File::open("/")?;
    if !same_mounts()? {
        return from_owner(&root, WorkloadMount::SharedMemory);
    }
    let mount = create(c"tmpfs", &[(c"mode", c"1777"), (c"size", c"65536k")], SAFE)?;
    attach(&mount, shared)?;
    from_owner(&root, WorkloadMount::SharedMemory)
}

fn same_mounts() -> io::Result<bool> {
    use std::os::unix::fs::OpenOptionsExt;

    let mount_id = |path: &str| -> io::Result<u64> {
        let directory = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(path)?;
        let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", directory.as_raw_fd()))?;
        info.lines()
            .find_map(|line| {
                line.strip_prefix("mnt_id:")
                    .and_then(|value| value.trim().parse().ok())
            })
            .ok_or_else(|| io::Error::other("missing guest mount identifier"))
    };
    Ok(mount_id("/dev")? == mount_id("/dev/shm")?)
}
