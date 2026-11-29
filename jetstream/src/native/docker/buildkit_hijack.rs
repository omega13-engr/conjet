//! Bridge only Docker's bodyless BuildKit upgrades to the owned companion.

use std::io::{self, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{Rejected, STOP};

const SWITCHED: &[u8] =
    b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n";
const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

const SESSION_HEADERS: &[&str] = &[
    "x-docker-expose-session-uuid",
    "x-docker-expose-session-sharedkey",
    "x-docker-expose-session-sharedkey-encoded",
    "x-docker-expose-session-grpc-method",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Endpoint {
    Control,
    Session,
}

impl Endpoint {
    pub(super) fn parse(method: &str, path: &str) -> Option<Self> {
        if method != "POST" {
            return None;
        }
        match path.strip_prefix("/v1.44").unwrap_or(path) {
            "/grpc" => Some(Self::Control),
            "/session" => Some(Self::Session),
            _ => None,
        }
    }
}

pub(super) struct Upgrade {
    endpoint: Endpoint,
    headers: Vec<(&'static str, String)>,
    seen_protocol: bool,
}

impl Upgrade {
    pub(super) fn new(endpoint: Endpoint) -> Self {
        Self {
            endpoint,
            headers: Vec::new(),
            seen_protocol: false,
        }
    }

    pub(super) fn append(&mut self, key: &str, value: &str) -> Result<(), Rejected> {
        if key.eq_ignore_ascii_case("upgrade") {
            if self.seen_protocol || !value.eq_ignore_ascii_case("h2c") {
                return Err(Rejected::bad("expected one h2c BuildKit upgrade"));
            }
            self.seen_protocol = true;
        }
        if self.endpoint == Endpoint::Session {
            if let Some(&name) = SESSION_HEADERS
                .iter()
                .find(|name| key.eq_ignore_ascii_case(name))
            {
                self.headers.push((name, value.to_owned()));
            }
        }
        Ok(())
    }

    pub(super) fn validate(
        &self,
        connection_upgrade: bool,
        close: bool,
        length: Option<usize>,
        has_query: bool,
    ) -> Result<(), Rejected> {
        if !connection_upgrade
            || !self.seen_protocol
            || close
            || length.is_some_and(|value| value != 0)
            || has_query
        {
            return Err(Rejected::bad("expected a bodyless BuildKit h2c upgrade"));
        }
        Ok(())
    }

    pub(super) fn is_control(&self) -> bool {
        self.endpoint == Endpoint::Control
    }

    /// Buildx probes driver support by upgrading and immediately closing.
    /// Boot the worker only when a real HTTP/2 client sends its preface.
    pub(super) fn accept_control(
        input: &mut BufReader<UnixStream>,
        output: &mut UnixStream,
    ) -> io::Result<bool> {
        output.write_all(SWITCHED)?;
        input
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut bytes = [0; PREFACE.len()];
        match input.read_exact(&mut bytes) {
            Ok(()) if &bytes == PREFACE => Ok(true),
            Ok(()) => Err(io::Error::other("invalid BuildKit control preface")),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn relay(
        &self,
        mut companion: UnixStream,
        input: &mut BufReader<UnixStream>,
        output: &mut UnixStream,
    ) -> io::Result<()> {
        let path = match self.endpoint {
            Endpoint::Control => "/grpc",
            Endpoint::Session => "/session",
        };
        write!(
            companion,
            "POST {path} HTTP/1.1\r\nHost: conjet-buildkit\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n"
        )?;
        for (name, value) in &self.headers {
            write!(companion, "{name}: {value}\r\n")?;
        }
        companion.write_all(b"Content-Length: 0\r\n\r\n")?;

        if self.is_control() {
            // The paired gateway emits this exact HTTP/1 response. Consume
            // only its bytes so the first HTTP/2 frame stays in the relay.
            companion.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut response = [0; SWITCHED.len()];
            companion.read_exact(&mut response)?;
            if response != SWITCHED {
                return Err(io::Error::other("private BuildKit upgrade failed"));
            }
            companion.write_all(PREFACE)?;
        }
        let read_wakeup = Some(Duration::from_millis(250));
        let write_deadline = Some(Duration::from_secs(5));
        input.get_ref().set_read_timeout(read_wakeup)?;
        companion.set_read_timeout(read_wakeup)?;
        companion.set_write_timeout(write_deadline)?;
        output.set_write_timeout(write_deadline)?;
        let mut sender = companion.try_clone()?;
        std::thread::scope(|workers| {
            let send = workers.spawn(move || {
                let result = copy_with_shutdown(input, &mut sender);
                let shutdown = if result.is_ok() {
                    Shutdown::Write
                } else {
                    Shutdown::Both
                };
                let _ = sender.shutdown(shutdown);
                result
            });
            let receive = copy_with_shutdown(&mut companion, output);
            let _ = output.shutdown(Shutdown::Read);
            let _ = companion.shutdown(Shutdown::Both);
            let sent = send
                .join()
                .map_err(|_| io::Error::other("BuildKit relay input stopped"))?;
            receive.and(sent)
        })
    }
}

fn copy_with_shutdown(reader: &mut impl Read, writer: &mut impl Write) -> io::Result<()> {
    let mut bytes = [0; 32768];
    while !STOP.load(Ordering::Acquire) {
        match reader.read(&mut bytes) {
            Ok(0) => return Ok(()),
            Ok(count) => writer.write_all(&bytes[..count])?,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_probe_closes_without_requesting_a_worker() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut input = BufReader::new(server.try_clone().unwrap());
        assert!(!Upgrade::accept_control(&mut input, &mut server).unwrap());
        let mut response = [0; SWITCHED.len()];
        client.read_exact(&mut response).unwrap();
        assert_eq!(response, SWITCHED);
    }

    #[test]
    fn control_accept_keeps_frames_after_the_preface() {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client.write_all(PREFACE).unwrap();
        client.write_all(b"next").unwrap();
        let mut input = BufReader::new(server.try_clone().unwrap());
        assert!(Upgrade::accept_control(&mut input, &mut server).unwrap());
        let mut frame = [0; 4];
        input.read_exact(&mut frame).unwrap();
        assert_eq!(&frame, b"next");
    }
}
