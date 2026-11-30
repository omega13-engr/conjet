//! Route Docker Swarm operations to the packaged controller for this profile.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{ensure, Context};
use serde_json::{json, Value};

use super::{managed_companion::Companion, Rejected, STOP};

const MAX_RESPONSE: u64 = 1024 * 1024 + 8192;

pub(super) struct Gateway {
    program: PathBuf,
    native_socket: PathBuf,
    state: PathBuf,
    vcpu_count: u8,
    child: Mutex<Option<Companion>>,
}

impl Gateway {
    pub(super) fn new(program: PathBuf, socket: &Path, state: PathBuf, vcpu_count: u8) -> Self {
        Self {
            program,
            native_socket: socket.to_owned(),
            state,
            vcpu_count,
            child: Mutex::new(None),
        }
    }

    pub(super) fn request(
        &self,
        method: &str,
        route: &str,
        body: &[u8],
        memory_bytes: u64,
    ) -> Result<(u16, Value), Rejected> {
        let activate = method == "POST" && matches!(route, "/swarm/init" | "/swarm/join");
        let stream = self
            .connection(memory_bytes, activate)?
            .ok_or_else(|| Rejected(503, "this engine has no active Swarm controller".into()))?;
        exchange(stream, method, route, body)
            .map_err(|error| Rejected(503, format!("Swarm controller response: {error:#}")))
    }

    fn connection(
        &self,
        memory_bytes: u64,
        activate: bool,
    ) -> Result<Option<UnixStream>, Rejected> {
        let mut child = self.child.lock().unwrap();
        if STOP.load(Ordering::Acquire) {
            return Err(Rejected(503, "native Docker is stopping".into()));
        }
        let connected = if let Some(owned) = &*child {
            owned.connect().map_err(Into::into)
        } else if activate || self.state.join("state").exists() {
            self.start(memory_bytes).map(|(process, connection)| {
                *child = Some(process);
                connection
            })
        } else {
            return Ok(None);
        };
        connected.map(Some).map_err(|error: anyhow::Error| {
            Rejected(503, format!("Swarm controller is unavailable: {error:#}"))
        })
    }

    fn start(&self, memory_bytes: u64) -> anyhow::Result<(Companion, UnixStream)> {
        let parent = self
            .native_socket
            .parent()
            .context("missing native profile")?;
        let directory = tempfile::Builder::new().prefix("sw").tempdir_in(parent)?;
        let memory = (memory_bytes / (1024 * 1024)).to_string();
        let cpus = self.vcpu_count.to_string();
        Companion::start(&self.program, directory, |command, _scratch| {
            command
                .arg("--native")
                .arg(&self.native_socket)
                .arg("--state")
                .arg(&self.state)
                .arg("--cpus")
                .arg(&cpus)
                .arg("--memory-mib")
                .arg(&memory);
        })
    }

    pub(super) fn info(&self, memory_bytes: u64) -> Result<Value, Rejected> {
        let Some(stream) = self.connection(memory_bytes, false)? else {
            return Ok(json!({"LocalNodeState":"inactive","ControlAvailable":false}));
        };
        let (status, body) = exchange(stream, "GET", "/conjet/swarm-info", &[])
            .map_err(|error| Rejected(503, format!("Swarm controller status: {error:#}")))?;
        if status != 200 {
            return Err(Rejected(
                503,
                "Swarm controller returned invalid status".into(),
            ));
        }
        Ok(body)
    }

    pub(super) fn owns(&self, connection: &UnixStream) -> bool {
        self.child
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|child| child.owns(connection).unwrap_or(false))
    }

    pub(super) fn stop(&self) {
        let process = self.child.lock().unwrap().take();
        drop(process);
    }
}

pub(super) fn route(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        (
            "POST",
            "/swarm/init" | "/swarm/join" | "/swarm/leave" | "/services/create"
        ) | ("GET", "/swarm" | "/tasks" | "/nodes" | "/configs")
    ) || (matches!(method, "GET" | "POST" | "DELETE")
        && ["/services/", "/nodes/", "/secrets/", "/configs/"]
            .iter()
            .any(|prefix| path.starts_with(prefix)))
}

pub(super) fn task_files(path: &str) -> Option<&str> {
    path.strip_prefix("/v1.44")
        .unwrap_or(path)
        .strip_prefix("/conjet/swarm/tasks/")?
        .strip_suffix("/files")
        .filter(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn exchange(
    mut stream: UnixStream,
    method: &str,
    target: &str,
    body: &[u8],
) -> anyhow::Result<(u16, Value)> {
    ensure!(
        target
            .as_bytes()
            .iter()
            .all(|value| matches!(value, 0x21..=0x7e)),
        "invalid Swarm request target"
    );
    stream.set_read_timeout(Some(Duration::from_secs(45)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "{method} {target} HTTP/1.1\r\nHost: conjet-swarm\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    let mut response = Vec::new();
    stream.take(MAX_RESPONSE + 1).read_to_end(&mut response)?;
    ensure!(
        response.len() as u64 <= MAX_RESPONSE,
        "Swarm response exceeds its bound"
    );
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .context("malformed Swarm response")?;
    let head = std::str::from_utf8(&response[..split])?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1.1 "))
        .and_then(|line| line.split_whitespace().next())
        .context("missing Swarm response status")?
        .parse::<u16>()?;
    ensure!(
        (200..=599).contains(&status),
        "invalid Swarm response status"
    );
    let payload = &response[split + 4..];
    let value = if payload.is_empty() {
        Value::Null
    } else {
        let length = head.lines().skip(1).find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        });
        ensure!(
            length == Some(payload.len()),
            "invalid Swarm response length"
        );
        serde_json::from_slice(payload)
            .unwrap_or_else(|_| json!({"message":"unsupported Swarm operation"}))
    };
    Ok((status, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companion_exchange_preserves_http_request_and_response_framing() {
        let (client, mut server) = UnixStream::pair().unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let request = b"POST /swarm/init HTTP/1.1\r\nHost: conjet-swarm\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
        std::thread::scope(|workers| {
            let send = workers.spawn(|| {
                let mut observed = vec![0; request.len()];
                server.read_exact(&mut observed).unwrap();
                assert_eq!(observed, request);
                server.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 6\r\n\r\n\"node\"").unwrap();
                server.shutdown(std::net::Shutdown::Write).unwrap();
            });
            let (status, reply) = exchange(client, "POST", "/swarm/init", b"{}").unwrap();
            assert_eq!((status, reply), (200, json!("node")));
            send.join().unwrap();
        });
    }
}
