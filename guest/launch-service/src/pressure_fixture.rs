use std::io;
use std::path::Path;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use crate::cgroups::write_control;
use crate::core_admission::PRESSURE_MARKER;

const LEAF: &str = "/sys/fs/cgroup/conjet.slice/conjet-services.slice/conjet-pressure-canary";

pub(crate) struct Canary {
    child: Child,
}

impl Canary {
    pub(crate) fn start() -> io::Result<Self> {
        let scope = Path::new(LEAF);
        std::fs::create_dir(scope)?;
        let result = (|| {
            write_control(scope, "memory.max", "100663296")?;
            write_control(scope, "memory.high", "16777216")?;
            Command::new("/init")
                .arg("--verify-core-pressure-fixture")
                .spawn()
        })();
        match result {
            Ok(child) => Ok(Self { child }),
            Err(error) => {
                std::fs::remove_dir(scope)?;
                Err(error)
            }
        }
    }

    pub(crate) fn running(&mut self) -> io::Result<bool> {
        Ok(self.child.try_wait()?.is_none())
    }

    pub(crate) fn close(&mut self) -> io::Result<()> {
        if self.running()? {
            if let Err(error) = self.child.kill()
                && self.running()?
            {
                return Err(error);
            }
            self.child.wait()?;
        }
        std::fs::remove_dir(LEAF)
    }
}

pub fn run() -> io::Result<()> {
    if !Path::new(PRESSURE_MARKER).try_exists()? {
        return Err(io::Error::other(
            "Core pressure fixture requires a dedicated guest boot",
        ));
    }
    write_control(
        Path::new(LEAF),
        "cgroup.procs",
        &std::process::id().to_string(),
    )?;
    let end = Instant::now() + Duration::from_secs(30);
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let page_size = usize::try_from(page_size)
        .ok()
        .filter(|size| size.is_power_of_two() && *size <= 65536)
        .ok_or_else(|| io::Error::other("invalid guest page size"))?;
    while Instant::now() < end {
        let mut memory = vec![0u8; 32 * 1024 * 1024];
        for byte in memory.iter_mut().step_by(page_size) {
            // Touch each page so the kernel charges this service cgroup.
            unsafe { std::ptr::write_volatile(byte, 0x6d) };
        }
        std::thread::sleep(Duration::from_millis(75));
    }
    Ok(())
}
