//! x86-64 process translation belongs to the guest kernel. It does not
//! require a daemon, a workload mount, or host-side process emulation.
use std::fs;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

const INTERPRETER: &str = "/etc/conjet/qemu-x86_64";
const ENTRY: &str = "/run/conjet/binfmt/qemu-x86_64";
// ELF64, little endian, SYSV or Linux ABI, ET_EXEC or ET_DYN, EM_X86_64.
// Preserve argv[0], pass the open executable, and pin the interpreter in
// the original mount namespace. Do not enable credential substitution.
const RULE: &str = concat!(
    r":qemu-x86_64:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00:",
    r"\xff\xff\xff\xff\xff\xff\xff\xfc\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:",
    "/etc/conjet/qemu-x86_64:POF"
);

/// Called once by PID 1 before spawning the restartable supervisor. The
/// private mount stays outside the roots and proc mounts of all workloads.
pub(crate) fn register() -> io::Result<()> {
    if !Path::new(INTERPRETER).try_exists()? {
        return Ok(());
    }
    fs::create_dir("/run/conjet/binfmt")?;
    crate::security::checked(unsafe {
        libc::mount(
            c"binfmt_misc".as_ptr(),
            c"/run/conjet/binfmt".as_ptr(),
            c"binfmt_misc".as_ptr(),
            libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC,
            std::ptr::null(),
        )
    })?;
    fs::write("/run/conjet/binfmt/register", RULE)?;
    if !available() {
        return Err(io::Error::other("QEMU x86-64 registration failed"));
    }
    Ok(())
}

pub(crate) fn available() -> bool {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    *REGISTERED.get_or_init(|| {
        fs::read_to_string(ENTRY).is_ok_and(|entry| {
            entry.lines().next() == Some("enabled")
                && entry
                    .lines()
                    .any(|line| line.strip_prefix("interpreter ") == Some(INTERPRETER))
                && entry.lines().any(|line| line == "flags: POF")
        })
    })
}
