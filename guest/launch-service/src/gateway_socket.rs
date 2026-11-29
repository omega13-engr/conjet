use std::io;
use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use crate::gateway_redirect;
use crate::security::checked;
use crate::socket::wait;

const SO_ORIGINAL_DST: libc::c_int = 80;
const HEADER: usize = 16;

pub(crate) fn start() -> io::Result<TcpListener> {
    // The caller is inside the dedicated private bridge namespace. The
    // redirect only recognizes the two local names reserved by Conjet.
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    listener.set_nonblocking(true)?;
    install(listener.local_addr()?.port())?;
    Ok(listener)
}

pub(crate) fn target(stream: &TcpStream) -> io::Result<SocketAddr> {
    let mut value = std::mem::MaybeUninit::<libc::sockaddr_in>::uninit();
    let mut size = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    checked(unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::IPPROTO_IP,
            SO_ORIGINAL_DST,
            value.as_mut_ptr().cast(),
            &mut size,
        )
    })?;
    if size as usize != size_of::<libc::sockaddr_in>() {
        return Err(io::Error::other("invalid original gateway destination"));
    }
    let value = unsafe { value.assume_init() };
    if value.sin_family != libc::AF_INET as libc::sa_family_t {
        return Err(io::Error::other("invalid original gateway address family"));
    }
    let alias = Ipv4Addr::from(value.sin_addr.s_addr.to_ne_bytes());
    gateway_redirect::origin(alias, u16::from_be(value.sin_port)).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "gateway destination is not a reserved alias",
        )
    })
}

fn install(port: u16) -> io::Result<()> {
    let descriptor = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            libc::NETLINK_NETFILTER,
        )
    };
    if descriptor < 0 {
        return Err(io::Error::last_os_error());
    }
    let socket = unsafe { OwnedFd::from_raw_fd(descriptor) };
    let fd = socket.as_raw_fd();
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let length = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
    checked(unsafe { libc::bind(fd, (&address as *const libc::sockaddr_nl).cast(), length) })?;
    let request = gateway_redirect::transaction(port);
    let sent = unsafe {
        libc::sendto(
            fd,
            request.as_ptr().cast(),
            request.len(),
            0,
            (&address as *const libc::sockaddr_nl).cast(),
            length,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    if sent as usize != request.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    let deadline = Some(Instant::now() + Duration::from_secs(2));
    let mut confirmed = 0;
    let mut response = [0u8; 4096];
    while confirmed != 0b1111 {
        wait(fd, libc::POLLIN, None, deadline)?;
        let mut source: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let mut source_len = length;
        let received = unsafe {
            libc::recvfrom(
                fd,
                response.as_mut_ptr().cast(),
                response.len(),
                libc::MSG_TRUNC,
                (&mut source as *mut libc::sockaddr_nl).cast(),
                &mut source_len,
            )
        };
        if received < 0 {
            let failure = io::Error::last_os_error();
            if matches!(
                failure.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return Err(failure);
        }
        if source.nl_pid != 0
            || source.nl_family != libc::AF_NETLINK as libc::sa_family_t
            || source_len != length
            || received as usize > response.len()
        {
            return Err(io::Error::other(
                "unexpected gateway netlink acknowledgement sender",
            ));
        }
        let mut remaining = &response[..received as usize];
        while !remaining.is_empty() {
            if remaining.len() < HEADER + 4 {
                return Err(io::Error::other(
                    "truncated gateway netlink acknowledgement",
                ));
            }
            let size = u32::from_ne_bytes(remaining[..4].try_into().unwrap()) as usize;
            let aligned = size.checked_add(3).ok_or(io::ErrorKind::InvalidData)? & !3;
            if size < HEADER + 4 || aligned > remaining.len() {
                return Err(io::Error::other(
                    "invalid gateway netlink acknowledgement size",
                ));
            }
            let kind = u16::from_ne_bytes(remaining[4..6].try_into().unwrap());
            if kind != libc::NLMSG_ERROR as u16 {
                return Err(io::Error::other(
                    "unexpected gateway netlink acknowledgement type",
                ));
            }
            let code = i32::from_ne_bytes(remaining[HEADER..HEADER + 4].try_into().unwrap());
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code.saturating_neg()));
            }
            let sequence = u32::from_ne_bytes(remaining[8..12].try_into().unwrap());
            if (2..=5).contains(&sequence) {
                confirmed |= 1 << (sequence - 2);
            } else {
                return Err(io::Error::other(
                    "unexpected gateway netlink acknowledgement sequence",
                ));
            }
            remaining = &remaining[aligned..];
        }
    }
    Ok(())
}
