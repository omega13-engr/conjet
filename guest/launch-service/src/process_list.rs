use crate::spec::{ID_MAP_WIDTH, LaunchSpec, UID_BASE};
use crate::wire::TopProcess;
use std::collections::BTreeSet;
use std::ffi::CStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const MAX_GROUPS: usize = 256;
const MAX_PROCESSES: usize = 4096;
const PAGE_SIZE: usize = 4;

pub(crate) fn page(
    workload: &str,
    spec: &LaunchSpec,
    after: u32,
    deadline: Instant,
) -> io::Result<(Vec<TopProcess>, Option<u32>)> {
    let worker = crate::kernel_fixture::build_cgroup_path(workload).join(workload);
    let (scope, mount) = if spec.buildkit_worker && worker.is_dir() {
        (
            worker,
            Path::new(crate::kernel_fixture::CORE_CGROUP_MOUNT).to_owned(),
        )
    } else {
        (
            crate::kernel_fixture::cgroup_scope(workload, false, true, spec.service_cgroup),
            crate::kernel_fixture::cgroup_paths(workload, true).0,
        )
    };
    let relative = scope.strip_prefix(mount).map_err(io::Error::other)?;
    let owned = Path::new("/").join(relative);
    let mut groups = vec![scope];
    let mut pids = BTreeSet::new();
    let mut visited = 0;
    while let Some(group) = groups.pop() {
        ensure_time(deadline)?;
        visited += 1;
        if visited + groups.len() > MAX_GROUPS {
            return Err(io::Error::other("owned process cgroups exceed their bound"));
        }
        let mut list = String::new();
        File::open(group.join("cgroup.procs"))?
            .take(65537)
            .read_to_string(&mut list)?;
        if list.len() > 65536 {
            return Err(io::Error::other(
                "owned process list exceeds its byte bound",
            ));
        }
        for pid in list.lines().filter_map(|line| line.parse::<u32>().ok()) {
            if pid > after {
                pids.insert(pid);
                if pids.len() > MAX_PROCESSES {
                    return Err(io::Error::other(
                        "owned process list exceeds its count bound",
                    ));
                }
            }
        }
        for entry in fs::read_dir(group)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                if visited + groups.len() == MAX_GROUPS {
                    return Err(io::Error::other("owned process cgroups exceed their bound"));
                }
                groups.push(entry.path());
            }
        }
    }

    let mut processes = Vec::with_capacity(PAGE_SIZE);
    let mut next = None;
    let clock = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if clock <= 0 {
        return Err(io::Error::other("invalid guest process clock"));
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    let uptime = fs::read_to_string("/proc/uptime")?
        .split(['.', ' '])
        .next()
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .ok_or_else(|| io::Error::other("invalid guest uptime"))?;
    for pid in pids {
        ensure_time(deadline)?;
        if processes.len() == PAGE_SIZE {
            next = processes.last().map(|process: &TopProcess| process.pid);
            break;
        }
        match process(pid, &owned, clock as u64, now, uptime) {
            Ok(Some(process)) => processes.push(process),
            Ok(None) => {}
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ESRCH) => {}
            Err(error) => return Err(error),
        }
    }
    Ok((processes, next))
}

fn ensure_time(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        Ok(())
    }
}

fn read(process: &File, file: &CStr, limit: u64) -> io::Result<Vec<u8>> {
    let fd = unsafe {
        libc::openat(
            process.as_raw_fd(),
            file.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn process(
    pid: u32,
    scope: &Path,
    clock: u64,
    now: u64,
    uptime: u64,
) -> io::Result<Option<TopProcess>> {
    let directory = File::open(format!("/proc/{pid}"))?;
    let cgroup = read(&directory, c"cgroup", 8192)?;
    let cgroup = String::from_utf8_lossy(&cgroup);
    if !cgroup.lines().any(|line| {
        line.strip_prefix("0::")
            .is_some_and(|path| Path::new(path).starts_with(scope))
    }) {
        return Ok(None);
    }

    let stat = read(&directory, c"stat", 4096)?;
    let stat = String::from_utf8_lossy(&stat);
    let invalid = || io::Error::other("invalid guest process stat");
    let (_, fields) = stat.split_once(" (").ok_or_else(invalid)?;
    let (name, tail) = fields.rsplit_once(") ").ok_or_else(invalid)?;
    let fields: Vec<_> = tail.split_ascii_whitespace().collect();
    let number = |index| {
        fields
            .get(index)
            .and_then(|value: &&str| value.parse::<u64>().ok())
            .ok_or_else(invalid)
    };
    let ppid = number(1)?.try_into().map_err(io::Error::other)?;
    let total = number(11)?.saturating_add(number(12)?);
    let start = number(19)? / clock;
    let age = uptime.saturating_sub(start);

    let status = read(&directory, c"status", 4096)?;
    let status = String::from_utf8_lossy(&status);
    let uid = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|uids| uids.split_ascii_whitespace().nth(1))
        .and_then(|id| id.parse::<u32>().ok())
        .ok_or_else(invalid)?;
    let uid = if (UID_BASE..UID_BASE + ID_MAP_WIDTH).contains(&uid) {
        uid - UID_BASE
    } else {
        uid
    };

    let argv = read(&directory, c"cmdline", 1024)?;
    let mut arguments = String::new();
    for word in argv
        .split(|byte| *byte == 0)
        .filter(|word| !word.is_empty())
    {
        if !arguments.is_empty() {
            arguments.push(' ');
        }
        arguments.push_str(&text(&String::from_utf8_lossy(word)));
    }
    let command = text(name);
    if arguments.is_empty() {
        arguments = format!("[{command}]");
    }

    Ok(Some(TopProcess {
        pid,
        ppid,
        uid,
        command,
        arguments,
        state: fields.first().ok_or_else(invalid)?.to_string(),
        cpu: (total / clock)
            .saturating_mul(100)
            .checked_div(age)
            .unwrap_or_default(),
        started: now.saturating_sub(age),
        cpu_seconds: total / clock,
        terminal: terminal(
            fields
                .get(4)
                .and_then(|value| value.parse::<i32>().ok())
                .unwrap_or(0),
        ),
    }))
}

fn text(raw: &str) -> String {
    raw.chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}

fn terminal(device: i32) -> String {
    let device = device as u32;
    let major = (device >> 8) & 0xfff;
    let minor = (device & 0xff) | ((device >> 12) & 0xfff00);
    if (136..=143).contains(&major) {
        format!("pts/{}", (major - 136) * 256 + minor)
    } else {
        "?".into()
    }
}
