// Standalone Linux ARM64 probe: old file watch, explicit reattach, then write.
use std::{
    ffi::CString,
    fs, io,
    time::{Duration, Instant},
};
unsafe extern "C" {
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, path: *const std::ffi::c_char, mask: u32) -> i32;
    fn read(fd: i32, bytes: *mut u8, length: usize) -> isize;
    fn close(fd: i32) -> i32;
}
struct Watch(i32);
impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            close(self.0);
        }
    }
}
fn watch(fd: i32, path: &str) -> io::Result<i32> {
    let path = CString::new(path).unwrap();
    let wd = unsafe { inotify_add_watch(fd, path.as_ptr(), 0xfff) };
    if wd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(wd)
    }
}
fn observe(fd: i32, wd: i32, wanted: u32) -> io::Result<(u32, u32)> {
    let until = Instant::now() + Duration::from_secs(2);
    let (mut file, mut parent) = (0, 0);
    while Instant::now() < until {
        let mut bytes = [0u8; 4096];
        let n = unsafe { read(fd, bytes.as_mut_ptr(), bytes.len()) };
        if n < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::WouldBlock {
                return Err(error);
            }
        } else {
            let mut offset = 0;
            while offset + 16 <= n as usize {
                let word = |i| u32::from_ne_bytes(bytes[i..i + 4].try_into().unwrap());
                if word(offset) as i32 == wd {
                    file |= word(offset + 4);
                } else {
                    parent |= word(offset + 4);
                }
                offset += 16 + word(offset + 12) as usize;
            }
        }
        if file & wanted != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok((file, parent))
}
fn main() -> io::Result<()> {
    let fd = unsafe { inotify_init1(0x800 | 0x80000) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let _owner = Watch(fd);
    let old = watch(fd, "/owned/file")?;
    watch(fd, "/owned")?;
    fs::write("/owned/ready", b"ready")?;
    let (mask, parent) = observe(fd, old, 0x400 | 0x800 | 0x8000)?;
    fs::write("/owned/old-events", format!("{mask} {parent}"))?;
    if mask & (0x400 | 0x800 | 0x8000) == 0 {
        return Err(io::Error::other("old inode was not invalidated"));
    }
    let new = watch(fd, "/owned/file")?;
    fs::write("/owned/reattached", b"ready")?;
    let (mask, _) = observe(fd, new, 2)?;
    let content = fs::read("/owned/file")?;
    fs::write(
        "/owned/new-events",
        format!("{mask} {}", String::from_utf8_lossy(&content)),
    )?;
    if mask & 2 == 0 || content != b"third" {
        return Err(io::Error::other("new watch missed write or content"));
    }
    Ok(())
}
