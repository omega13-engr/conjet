//! Nonblocking Ethernet transport to the VPN-compatible host network helper.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub const MAX_FRAME: usize = 1514;
pub const MAX_PENDING: usize = 256;
const READY: &[u8; 7] = b"CJNET1\n";
const START_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub struct HostNetworkSession {
    io: FrameStream,
    child: Child,
}

impl HostNetworkSession {
    pub fn start() -> io::Result<Self> {
        let mut session = Self::spawn()?;
        let stream = &mut session.io.stream;
        stream.set_read_timeout(Some(START_TIMEOUT))?;
        let mut ready = [0u8; READY.len()];
        stream.read_exact(&mut ready)?;
        verify_ready(&ready)?;
        stream.set_read_timeout(None)?;
        stream.set_nonblocking(true)?;
        Ok(session)
    }

    fn spawn() -> io::Result<Self> {
        let executable = match std::env::var_os("CONJET_NETWORK_HELPER_PATH") {
            Some(path) => PathBuf::from(path),
            None => std::env::current_exe()?.with_file_name("conjet-network"),
        };
        let (stream, child_stream) = UnixStream::pair()?;
        let child = Command::new(&executable)
            .process_group(0) // The VMM owns shutdown via the socketpair and Drop.
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(child_stream)))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            // Use macOS system resolution, including VPN-scoped DNS.
            .env("GODEBUG", "netdns=cgo")
            .spawn()
            .map_err(|error| io::Error::new(error.kind(), format!(
                "cannot start network helper {}: {error}; build/bundle conjet-network or explicitly select CONJET_NETWORK_EGRESS=vmnet",
                executable.display()
            )))?;
        Ok(Self {
            io: FrameStream::new(stream),
            child,
        })
    }

    pub fn transmit_capacity(&mut self) -> io::Result<usize> {
        self.io.flush()?;
        Ok(MAX_PENDING - self.io.outbound.len())
    }

    pub fn write_packets(&mut self, packets: &[Vec<u8>]) -> io::Result<usize> {
        let count = self.io.enqueue(packets)?;
        self.io.flush()?;
        Ok(count)
    }

    pub fn read_packets(&mut self, max_packets: usize) -> io::Result<Vec<Vec<u8>>> {
        self.io.flush()?;
        self.io.receive(max_packets)
    }
}

impl Drop for HostNetworkSession {
    fn drop(&mut self) {
        let _ = self.io.stream.shutdown(std::net::Shutdown::Both);
        // Reap exactly our child; do not leave a networking process behind
        // when the VM exits, including initialization/runtime errors.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn verify_ready(prefix: &[u8]) -> io::Result<()> {
    if !READY.starts_with(prefix) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "network helper protocol mismatch",
        ));
    }
    Ok(())
}

// Native build traffic starts the helper lazily inside virtio dispatch. Never
// wait for the child's greeting while the vCPUs share the VM state lock.
#[derive(Debug, Default)]
pub(super) enum BuildUplink {
    #[default]
    Dormant,
    Starting {
        session: HostNetworkSession,
        greeting: [u8; READY.len()],
        received: usize,
        deadline: Instant,
    },
    Connected(HostNetworkSession),
    RetryAt(Instant),
}

impl BuildUplink {
    fn starting(session: HostNetworkSession) -> io::Result<Self> {
        session.io.stream.set_nonblocking(true)?;
        Ok(Self::Starting {
            session,
            greeting: [0; READY.len()],
            received: 0,
            deadline: Instant::now() + START_TIMEOUT,
        })
    }

    fn retry(&mut self, error: io::Error) {
        // Drop reaps the exact child. Only a pending TX descriptor can start
        // another attempt, and a broken installation must not cause a spin.
        eprintln!("native network helper failed: {error}; retrying in 2s");
        *self = Self::RetryAt(Instant::now() + Duration::from_secs(2));
    }

    // A broken helper socket means link loss. Never replay frames from the
    // previous connection. Leave retransmission to the guest network stack.
    fn connected<T: Default>(
        &mut self,
        operation: impl FnOnce(&mut HostNetworkSession) -> io::Result<T>,
    ) -> io::Result<T> {
        let Self::Connected(session) = self else {
            return Ok(T::default());
        };
        match operation(session) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::NotConnected
                        | io::ErrorKind::WriteZero
                ) =>
            {
                self.retry(error);
                Ok(T::default())
            }
            result => result,
        }
    }

    fn check_ready(&mut self) -> io::Result<()> {
        let Self::Starting {
            session,
            greeting,
            received,
            deadline,
        } = self
        else {
            return Ok(());
        };
        match session.io.stream.read(&mut greeting[*received..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "network helper closed before ready",
                ))
            }
            Ok(n) => {
                *received += n;
                verify_ready(&greeting[..*received])?;
                if *received == READY.len() {
                    if let Self::Starting { session, .. } = std::mem::take(self) {
                        *self = Self::Connected(session);
                    }
                    return Ok(());
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
        if Instant::now() >= *deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "network helper readiness timed out",
            ));
        }
        Ok(())
    }

    pub(super) fn transmit_capacity(&mut self) -> io::Result<usize> {
        if let Err(error) = self.check_ready() {
            self.retry(error);
        }
        match self {
            Self::Connected(_) => self.connected(HostNetworkSession::transmit_capacity),
            Self::RetryAt(at) if Instant::now() >= *at => {
                *self = Self::Dormant;
                Ok(MAX_PENDING)
            }
            Self::Dormant => Ok(MAX_PENDING),
            _ => Ok(0),
        }
    }

    pub(super) fn submit(&mut self, packets: &[Vec<u8>]) -> io::Result<usize> {
        let mut consumed = 0;
        for packet in packets {
            if super::build_egress::permitted(packet) {
                if matches!(self, Self::Dormant) {
                    match HostNetworkSession::spawn().and_then(Self::starting) {
                        Ok(starting) => *self = starting,
                        Err(error) => self.retry(error),
                    }
                }
                // Leave this descriptor pending. The existing host tick
                // retries TX even if the guest sends no further notification.
                let Self::Connected(session) = self else {
                    break;
                };
                if session.io.enqueue(std::slice::from_ref(packet))? == 0 {
                    break;
                }
            }
            consumed += 1;
        }
        self.connected(|session| session.io.flush())?;
        Ok(consumed)
    }

    pub(super) fn receive(&mut self, capacity: usize) -> io::Result<Vec<Vec<u8>>> {
        self.connected(|session| session.read_packets(capacity))
    }
}

#[derive(Debug)]
struct FrameStream {
    stream: UnixStream,
    outbound: VecDeque<Vec<u8>>,
    written: usize,
    header: [u8; 4],
    header_read: usize,
    payload: Vec<u8>,
    payload_read: usize,
}

impl FrameStream {
    fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            outbound: VecDeque::new(),
            written: 0,
            header: [0; 4],
            header_read: 0,
            payload: Vec::new(),
            payload_read: 0,
        }
    }

    fn enqueue(&mut self, packets: &[Vec<u8>]) -> io::Result<usize> {
        // Validate the entire batch before accepting any descriptor.
        if packets
            .iter()
            .any(|packet| !(14..=MAX_FRAME).contains(&packet.len()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid Ethernet frame size",
            ));
        }
        let count = packets.len().min(MAX_PENDING - self.outbound.len());
        for packet in packets.iter().take(count) {
            let mut frame = Vec::with_capacity(packet.len() + 4);
            frame.extend_from_slice(&(packet.len() as u32).to_be_bytes());
            frame.extend_from_slice(packet);
            self.outbound.push_back(frame);
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        // Bound host work per VM dispatch. Preserve partial writes and let
        // socket backpressure hold descriptors instead of dropping packets.
        for _ in 0..64 {
            let Some(frame) = self.outbound.front() else {
                break;
            };
            match self.stream.write(&frame[self.written..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "network helper closed",
                    ))
                }
                Ok(count) => {
                    self.written += count;
                    if self.written == frame.len() {
                        self.outbound.pop_front();
                        self.written = 0;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn receive(&mut self, max_packets: usize) -> io::Result<Vec<Vec<u8>>> {
        let mut packets = Vec::new();
        while packets.len() < max_packets {
            if self.header_read < 4 {
                match self.stream.read(&mut self.header[self.header_read..]) {
                    Ok(0) => {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "network helper closed during frame header",
                        ))
                    }
                    Ok(count) => self.header_read += count,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
                if self.header_read != 4 {
                    continue;
                }
                let len = u32::from_be_bytes(self.header) as usize;
                if !(14..=MAX_FRAME).contains(&len) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "network helper frame exceeds MTU or is truncated",
                    ));
                }
                self.payload.resize(len, 0);
            }
            match self.stream.read(&mut self.payload[self.payload_read..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "network helper closed during frame payload",
                    ))
                }
                Ok(count) => self.payload_read += count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            if self.payload_read == self.payload.len() {
                packets.push(std::mem::take(&mut self.payload));
                self.header_read = 0;
                self.payload_read = 0;
            }
        }
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (FrameStream, UnixStream) {
        let (local, remote) = UnixStream::pair().unwrap();
        local.set_nonblocking(true).unwrap();
        (FrameStream::new(local), remote)
    }

    fn starting() -> (BuildUplink, UnixStream) {
        let (io, peer) = pair();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        // Drive the other socket end directly. The session owns child cleanup.
        let child = Command::new("/bin/sleep").arg("10").spawn().unwrap();
        let link = BuildUplink::starting(HostNetworkSession { io, child }).unwrap();
        (link, peer)
    }

    fn gateway_arp() -> Vec<u8> {
        let mut arp = vec![0; 42];
        arp[12..14].copy_from_slice(&[8, 6]);
        arp[38..42].copy_from_slice(&[172, 31, 64, 1]);
        arp
    }

    #[test]
    fn build_uplink_holds_tx_until_complete_greeting_and_preserves_first_frame() {
        let (mut link, mut peer) = starting();
        let packets = [vec![0; 42], gateway_arp()];
        // Only the filtered descriptor can be completed before readiness.
        assert_eq!(link.submit(&packets).unwrap(), 1);
        assert_eq!(link.transmit_capacity().unwrap(), 0);
        peer.write_all(&READY[..2]).unwrap();
        assert!(link.receive(1).unwrap().is_empty());
        assert_eq!(link.transmit_capacity().unwrap(), 0);
        assert_eq!(link.submit(&packets[1..]).unwrap(), 0);
        peer.write_all(&READY[2..]).unwrap();
        peer.write_all(&14u32.to_be_bytes()).unwrap();
        peer.write_all(&[7; 14]).unwrap();
        assert_eq!(link.transmit_capacity().unwrap(), MAX_PENDING);
        assert_eq!(link.receive(1).unwrap(), vec![vec![7; 14]]);
        assert_eq!(link.submit(&packets[1..]).unwrap(), 1);
        let mut frame = [0; 46];
        peer.read_exact(&mut frame).unwrap();
        assert_eq!(&frame[..4], &42u32.to_be_bytes());
        assert_eq!(&frame[4..], packets[1].as_slice());
        peer.set_nonblocking(true).unwrap();
        assert_eq!(
            peer.read(&mut frame).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn build_uplink_rejects_invalid_frames() {
        let (mut link, mut peer) = starting();
        peer.write_all(READY).unwrap();
        assert_eq!(link.transmit_capacity().unwrap(), MAX_PENDING);
        peer.write_all(&13u32.to_be_bytes()).unwrap();
        assert_eq!(
            link.receive(1).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn build_uplink_recovers_read_and_write_disconnects_without_replaying_tx() {
        let (mut link, mut peer) = starting();
        peer.write_all(READY).unwrap();
        assert_eq!(link.transmit_capacity().unwrap(), MAX_PENDING);
        peer.shutdown(std::net::Shutdown::Both).unwrap();
        drop(peer);
        assert!(link.receive(1).unwrap().is_empty());
        assert!(matches!(link, BuildUplink::RetryAt(_)));
        assert_eq!(link.transmit_capacity().unwrap(), 0);

        let (mut link, mut peer) = starting();
        peer.write_all(READY).unwrap();
        assert_eq!(link.transmit_capacity().unwrap(), MAX_PENDING);
        // A peer close can race with a successful buffered write. Shut down
        // the local write half to force EPIPE on this exact submission.
        let BuildUplink::Connected(session) = &link else {
            panic!("expected a connected helper");
        };
        session
            .io
            .stream
            .shutdown(std::net::Shutdown::Write)
            .unwrap();
        assert_eq!(link.submit(&[gateway_arp()]).unwrap(), 1);
        assert!(matches!(link, BuildUplink::RetryAt(_)));
        assert_eq!(link.transmit_capacity().unwrap(), 0);
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn build_uplink_backs_off_after_timeout_eof_or_invalid_greeting() {
        for fault in ["timeout", "eof", "mismatch"] {
            let (mut link, mut peer) = starting();
            match fault {
                "timeout" => {
                    let BuildUplink::Starting { deadline, .. } = &mut link else {
                        unreachable!()
                    };
                    *deadline = Instant::now();
                }
                "eof" => peer.shutdown(std::net::Shutdown::Write).unwrap(),
                _ => peer.write_all(b"CJNET0\n").unwrap(),
            }
            assert_eq!(link.transmit_capacity().unwrap(), 0);
            assert!(link.receive(1).unwrap().is_empty());
            assert_eq!(link.transmit_capacity().unwrap(), 0);
            let BuildUplink::RetryAt(at) = &mut link else {
                panic!("missing backoff after {fault}")
            };
            *at = Instant::now();
            assert_eq!(link.transmit_capacity().unwrap(), MAX_PENDING);
            assert_eq!(link.submit(&[vec![0; 42]]).unwrap(), 1);
            assert!(matches!(link, BuildUplink::Dormant));
        }
    }

    #[test]
    fn fragmented_header_and_payload_survive_would_block() {
        let (mut framed, mut peer) = pair();
        peer.write_all(&[0, 0]).unwrap();
        assert!(framed.receive(1).unwrap().is_empty());
        peer.write_all(&[0, 14, 1, 2]).unwrap();
        assert!(framed.receive(1).unwrap().is_empty());
        peer.write_all(&[3; 12]).unwrap();
        assert_eq!(
            framed.receive(1).unwrap(),
            vec![[vec![1, 2], vec![3; 12]].concat()]
        );
    }

    #[test]
    fn invalid_length_is_rejected_before_allocating_payload() {
        for len in [0u32, 13, 1515, u32::MAX] {
            let (mut framed, mut peer) = pair();
            peer.write_all(&len.to_be_bytes()).unwrap();
            assert_eq!(
                framed.receive(1).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(framed.payload.capacity(), 0);
        }
    }

    #[test]
    fn queue_is_bounded_and_preserves_stream_order() {
        let (mut framed, mut peer) = pair();
        let packets: Vec<_> = (0..MAX_PENDING).map(|i| vec![i as u8; 14]).collect();
        assert_eq!(framed.enqueue(&packets).unwrap(), MAX_PENDING);
        assert_eq!(framed.enqueue(&[vec![0; 14]]).unwrap(), 0);
        for _ in 0..4 {
            framed.flush().unwrap();
        }
        let mut actual = vec![0; MAX_PENDING * 18];
        peer.read_exact(&mut actual).unwrap();
        for (i, frame) in actual.chunks_exact(18).enumerate() {
            assert_eq!(&frame[..4], &14u32.to_be_bytes());
            assert!(frame[4..].iter().all(|byte| *byte == i as u8));
        }
        assert!(framed.outbound.is_empty());
    }

    #[test]
    fn peer_disconnect_is_reported() {
        let (mut framed, peer) = pair();
        drop(peer);
        assert_eq!(
            framed.receive(1).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn socket_backpressure_preserves_every_frame() {
        use std::os::fd::AsRawFd;
        let (mut framed, mut peer) = pair();
        let small_buffer: libc::c_int = 1024;
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    framed.stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    &small_buffer as *const _ as *const libc::c_void,
                    std::mem::size_of_val(&small_buffer) as libc::socklen_t,
                )
            },
            0
        );
        peer.set_nonblocking(true).unwrap();
        let packets: Vec<_> = (0..MAX_PENDING).map(|i| vec![i as u8; MAX_FRAME]).collect();
        framed.enqueue(&packets).unwrap();
        framed.flush().unwrap();
        assert!(
            !framed.outbound.is_empty(),
            "test must encounter backpressure"
        );
        let expected: Vec<_> = packets
            .iter()
            .flat_map(|p| [(p.len() as u32).to_be_bytes().to_vec(), p.clone()].concat())
            .collect();
        let mut actual = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while actual.len() < expected.len() {
            assert!(std::time::Instant::now() < deadline, "transport stalled");
            framed.flush().unwrap();
            let mut chunk = [0u8; 333];
            match peer.read(&mut chunk) {
                Ok(0) => panic!("unexpected EOF"),
                Ok(n) => actual.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::yield_now(),
                Err(e) => panic!("{e}"),
            }
        }
        assert_eq!(actual, expected);
        assert!(framed.outbound.is_empty());
        assert_eq!(framed.written, 0);
    }
}
