use std::io;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

use crate::datagram::{MAX_DATAGRAM, receive, send};
use crate::socket::Stream;

const FRAME_BUDGET: Duration = Duration::from_millis(500);
const IDLE_LIMIT: Duration = Duration::from_secs(30);

/// Relay one connected guest UDP association. The socket was connected in
/// the workload's private bridge, with an address from its own live lease.
pub(crate) fn pump(
    stream: &mut Stream,
    target: &UdpSocket,
    cancelled: impl Fn() -> bool,
) -> io::Result<()> {
    target.set_nonblocking(true)?;
    let mut buffer = vec![0u8; MAX_DATAGRAM];
    let mut idle_by = Instant::now() + IDLE_LIMIT;
    loop {
        if cancelled() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if Instant::now() >= idle_by {
            return Ok(());
        }
        let mut items = [stream.as_raw_fd(), target.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        if unsafe { libc::poll(items.as_mut_ptr(), items.len() as _, 25) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if items[0].revents != 0 {
            stream.deadline(Some(Instant::now() + FRAME_BUDGET));
            let Some(size) = receive(stream, &mut buffer)? else {
                return Ok(());
            };
            match target.send(&buffer[..size]) {
                Ok(sent) if sent == size => {}
                Ok(_) => return Err(io::ErrorKind::WriteZero.into()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
            idle_by = Instant::now() + IDLE_LIMIT;
        }
        if items[1].revents != 0 {
            let size = match target.recv(&mut buffer) {
                Ok(size) => size,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Err(error),
            };
            stream.deadline(Some(Instant::now() + FRAME_BUDGET));
            send(stream, &buffer[..size])?;
            idle_by = Instant::now() + IDLE_LIMIT;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn connected_udp_socket_returns_distinct_packets_and_empty_payloads() {
        let listener = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        listener
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let target = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        target.connect(listener.local_addr().unwrap()).unwrap();
        let (left, right) = UnixStream::pair().unwrap();
        let mut client = Stream::unix(left, None).unwrap();
        client.deadline(Some(Instant::now() + Duration::from_secs(3)));
        let mut guest = Stream::unix(right, None).unwrap();
        std::thread::scope(|scope| {
            let relay = scope.spawn(|| pump(&mut guest, &target, || false));
            for request in [b"two\0distinct".as_slice(), b"", b"final"] {
                send(&mut client, request).unwrap();
                let mut packet = [0; 64];
                let (size, sender) = listener.recv_from(&mut packet).unwrap();
                assert_eq!(&packet[..size], request);
                listener.send_to(request, sender).unwrap();
                let size = receive(&mut client, &mut packet).unwrap().unwrap();
                assert_eq!(&packet[..size], request);
            }
            drop(client);
            relay.join().unwrap().unwrap();
        });
    }
}
