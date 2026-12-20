use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream, UdpSocket};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::ensure;
use conjet_launch_service::{handshake::Key, relay};
use serde_json::{json, Value};

use super::{client, request, session, Rejected};

mod datagram;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Protocol {
    Tcp,
    Udp,
}

impl Protocol {
    fn name(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Udp => "udp",
        }
    }
}

enum Listener {
    Tcp(TcpListener),
    Udp(UdpSocket),
}

impl Listener {
    fn bind(address: SocketAddrV4, protocol: Protocol) -> io::Result<Self> {
        match protocol {
            Protocol::Tcp => TcpListener::bind(address).map(Self::Tcp),
            Protocol::Udp => UdpSocket::bind(address).map(Self::Udp),
        }
    }

    fn local_address(&self) -> io::Result<std::net::SocketAddr> {
        match self {
            Self::Tcp(listener) => listener.local_addr(),
            Self::Udp(listener) => listener.local_addr(),
        }
    }

    fn enable_nonblocking(&self) -> io::Result<()> {
        match self {
            Self::Tcp(listener) => listener.set_nonblocking(true),
            Self::Udp(listener) => listener.set_nonblocking(true),
        }
    }
}

// Allow a burst of keep-alive requests without queuing behind idle peers.
// One listener must never consume more than the non-build relay budget.
const MAX_PEERS: usize = conjet_launch_service::handshake::MAX_RELAY_CONNECTIONS
    - conjet_launch_service::handshake::BUILD_RELAY_CONNECTIONS;

struct RequestedMapping {
    guest: u16,
    host: SocketAddrV4,
    protocol: Protocol,
}

fn port(value: &str) -> Option<u16> {
    value
        .parse::<u16>()
        .ok()
        .filter(|number| number.to_string() == value)
}

impl RequestedMapping {
    fn parse(config: &Value, explicit_lan: bool) -> Result<Option<Self>, Rejected> {
        let exposed = request::object(&config["ExposedPorts"], "exposed ports")?;
        let bindings = request::object(&config["HostConfig"]["PortBindings"], "port bindings")?;
        let Some(bindings) = bindings.filter(|bindings| !bindings.is_empty()) else {
            if exposed.is_some_and(|exposed| !exposed.is_empty()) {
                return Err(Rejected::bad("exposing ports requires a loopback binding"));
            }
            return Ok(None);
        };
        if bindings.len() != 1 {
            return Err(Rejected::bad("expected one native port mapping"));
        }
        let (container_port, bindings) = bindings.iter().next().expect("one port binding");
        if exposed.is_some_and(|exposed| {
            exposed.len() != 1
                || !exposed
                    .get(container_port)
                    .is_some_and(|marker| marker.as_object().is_some_and(serde_json::Map::is_empty))
        }) {
            return Err(Rejected::bad(
                "exposed port differs from the published port",
            ));
        }
        let (guest, protocol) = match container_port.split_once('/') {
            Some((guest, "tcp")) => (guest, Protocol::Tcp),
            Some((guest, "udp")) => (guest, Protocol::Udp),
            _ => return Err(Rejected::bad("native port publication requires TCP or UDP")),
        };
        let guest = port(guest)
            .filter(|port| *port != 0)
            .ok_or_else(|| Rejected::bad("invalid native container port"))?;
        let [binding] = bindings.as_array().map(Vec::as_slice).unwrap_or_default() else {
            return Err(Rejected::bad("only one host address and port is supported"));
        };
        let fields = request::object(binding, "native port binding")?
            .ok_or_else(|| Rejected::bad("expected a native port binding"))?;
        request::options(fields, &["HostIp", "HostPort"], "port binding ")?;
        let address = match binding.get("HostIp") {
            None => Some(Ipv4Addr::LOCALHOST),
            Some(value) if value.as_str() == Some("") => Some(Ipv4Addr::LOCALHOST),
            Some(value) => value.as_str().and_then(|ip| ip.parse::<Ipv4Addr>().ok()),
        }
        .filter(|address| address == &Ipv4Addr::LOCALHOST || (explicit_lan && address.is_private()))
        .ok_or_else(|| {
            Rejected::bad(
                "native publication requires localhost or an approved private IPv4 address",
            )
        })?;
        let host = match binding["HostPort"].as_str() {
            Some("") => 0,
            Some(value) => port(value).ok_or_else(|| Rejected::bad("invalid loopback port"))?,
            None => return Err(Rejected::bad("missing loopback port")),
        };
        Ok(Some(Self {
            guest,
            host: SocketAddrV4::new(address, host),
            protocol,
        }))
    }
}

/// A bounded collection owns every listener, so partial setup rolls back all ports.
pub(super) struct RequestedPort(Vec<RequestedMapping>);

impl RequestedPort {
    pub(super) fn parse(config: &Value, explicit_lan: bool) -> Result<Option<Self>, Rejected> {
        let Some(bindings) =
            request::object(&config["HostConfig"]["PortBindings"], "port bindings")?
                .filter(|b| !b.is_empty())
        else {
            return RequestedMapping::parse(config, explicit_lan).map(|p| p.map(|p| Self(vec![p])));
        };
        if bindings.len() > 8 {
            return Err(Rejected::bad(
                "native publication supports at most eight ports",
            ));
        }
        if let Some(exposed) = request::object(&config["ExposedPorts"], "exposed ports")? {
            if exposed.keys().any(|key| !bindings.contains_key(key)) {
                return Err(Rejected::bad(
                    "exposed port differs from the published ports",
                ));
            }
        }
        let mut ports = Vec::with_capacity(bindings.len());
        for (key, value) in bindings {
            let mut entry = config.clone();
            entry["HostConfig"]["PortBindings"] = json!({(key):value});
            entry["ExposedPorts"] = match config["ExposedPorts"].get(key) {
                Some(value) => json!({(key):value}),
                None => Value::Null,
            };
            ports.push(RequestedMapping::parse(&entry, explicit_lan)?.expect("nonempty binding"));
        }
        Ok(Some(Self(ports)))
    }
}

pub(super) struct PublishedPort(Vec<PublishedMapping>);

impl PublishedPort {
    pub(super) fn bind(request: RequestedPort, endpoint: Endpoint) -> Result<Self, Rejected> {
        request
            .0
            .into_iter()
            .map(|p| PublishedMapping::bind(p, endpoint.clone()))
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }
    pub(super) fn live_address(&self, guest: u16) -> Option<std::net::SocketAddr> {
        self.0.iter().find_map(|port| port.live_address(guest))
    }
    pub(super) fn set_target(&self, handle: Option<Value>) {
        for port in &self.0 {
            port.set_target(handle.clone());
        }
    }
    pub(super) fn inspect(&self, active: bool) -> Value {
        let mut result = serde_json::Map::new();
        for port in &self.0 {
            result.extend(port.inspect(active).as_object().unwrap().clone());
        }
        Value::Object(result)
    }
    pub(super) fn summary(&self) -> Vec<Value> {
        self.0.iter().map(PublishedMapping::summary).collect()
    }
}

#[derive(Clone)]
pub(super) struct Endpoint {
    pub directory: PathBuf,
    pub identity: session::Identity,
    pub key: Key,
    pub boot: String,
}

#[derive(Clone)]
struct Target {
    handle: Value,
    cancelled: Arc<AtomicBool>,
}

struct PublishedMapping {
    address: std::net::SocketAddr,
    guest: u16,
    protocol: Protocol,
    target: Arc<Mutex<Option<Target>>>,
    stopped: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl PublishedMapping {
    pub(super) fn live_address(&self, guest: u16) -> Option<std::net::SocketAddr> {
        (self.protocol == Protocol::Tcp
            && self.guest == guest
            && self.target.lock().unwrap().is_some())
        .then_some(self.address)
    }

    pub(super) fn bind(request: RequestedMapping, endpoint: Endpoint) -> Result<Self, Rejected> {
        let listener = Listener::bind(request.host, request.protocol).map_err(|error| {
            if error.kind() == io::ErrorKind::AddrInUse {
                Rejected(409, "requested host port is already in use".into())
            } else {
                Rejected::internal(format!("cannot bind host port: {error}"))
            }
        })?;
        let address = listener
            .local_address()
            .map_err(|error| Rejected::internal(error.to_string()))?;
        listener
            .enable_nonblocking()
            .map_err(|error| Rejected::internal(error.to_string()))?;
        let stopped = Arc::new(AtomicBool::new(false));
        let target = Arc::new(Mutex::new(None));
        let accept_stop = Arc::clone(&stopped);
        let accept_target = Arc::clone(&target);
        let guest = request.guest;
        let task = thread::Builder::new()
            .name("native-loopback".into())
            .spawn(move || {
                let endpoint = Arc::new(endpoint);
                match listener {
                    Listener::Tcp(listener) => {
                        serve_tcp(listener, endpoint, guest, &accept_target, &accept_stop)
                    }
                    Listener::Udp(listener) => {
                        datagram::serve(listener, endpoint, guest, &accept_target, &accept_stop)
                    }
                };
            })
            .map_err(|error| Rejected::internal(error.to_string()))?;
        Ok(Self {
            address,
            guest,
            protocol: request.protocol,
            target,
            stopped,
            task: Some(task),
        })
    }

    pub(super) fn set_target(&self, handle: Option<Value>) {
        let mut current = self.target.lock().unwrap();
        if current.as_ref().map(|target| &target.handle) == handle.as_ref() {
            return;
        }
        if let Some(old) = current.take() {
            old.cancelled.store(true, Ordering::Release);
        }
        *current = handle.map(|handle| Target {
            handle,
            cancelled: Arc::new(AtomicBool::new(false)),
        });
    }

    pub(super) fn inspect(&self, active: bool) -> Value {
        let endpoint = if active {
            json!([{"HostIp":self.address.ip(), "HostPort":self.address.port().to_string()}])
        } else {
            Value::Null
        };
        json!({(format!("{}/{}", self.guest, self.protocol.name())):endpoint})
    }

    pub(super) fn summary(&self) -> Value {
        json!({"IP":self.address.ip(),"PrivatePort":self.guest,"PublicPort":self.address.port(),"Type":self.protocol.name()})
    }
}

impl Drop for PublishedMapping {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.set_target(None);
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

fn serve_tcp(
    listener: TcpListener,
    endpoint: Arc<Endpoint>,
    guest: u16,
    target: &Mutex<Option<Target>>,
    stopped: &AtomicBool,
) {
    serve_tcp_streams(listener, stopped, |stream| {
        let target = target.lock().unwrap().clone()?;
        let endpoint = Arc::clone(&endpoint);
        thread::Builder::new()
            .name("native-port-relay".into())
            .spawn(move || {
                let _ = connect(&endpoint, stream, guest, &target);
            })
            .ok()
    });
}

fn serve_tcp_streams(
    listener: TcpListener,
    stopped: &AtomicBool,
    mut spawn: impl FnMut(TcpStream) -> Option<JoinHandle<()>>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::with_capacity(MAX_PEERS);
    while !stopped.load(Ordering::Acquire) {
        for index in (0..workers.len()).rev() {
            if workers[index].is_finished() {
                let _ = workers.swap_remove(index).join();
            }
        }
        if workers.len() == MAX_PEERS {
            // Leave new connections in the kernel's bounded backlog until
            // a relay finishes. Accepting here would discard a valid stream.
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(worker) = spawn(stream) {
                    workers.push(worker);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_listener(&listener);
            }
            Err(_) => break,
        }
    }
    drop(listener);
    for worker in workers {
        let _ = worker.join();
    }
}

fn wait_listener(listener: &impl AsRawFd) {
    let mut item = libc::pollfd {
        fd: listener.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut item, 1, 25) };
}

fn endpoint_peer(endpoint: &Endpoint) -> anyhow::Result<client::Connection> {
    let peer = client::Connection::open(&endpoint.directory, &endpoint.identity, &endpoint.key)?;
    ensure!(
        peer.oci && peer.boot == endpoint.boot,
        "native port relay guest generation changed"
    );
    Ok(peer)
}

fn connect(
    endpoint: &Endpoint,
    stream: TcpStream,
    port: u16,
    target: &Target,
) -> anyhow::Result<()> {
    let cancelled = || target.cancelled.load(Ordering::Acquire);
    if cancelled() {
        return Ok(());
    }
    let guest = endpoint_peer(endpoint)?.dial(&target.handle, port)?;
    relay::pump_until_closed(&stream, &guest, cancelled)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initializes_waiting_tcp_connection_when_a_relay_slot_opens() {
        use std::io::{Read, Write};
        use std::sync::mpsc;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let stopped = Arc::new(AtomicBool::new(false));
        let inside = Arc::clone(&stopped);
        let (accepted, ready) = mpsc::channel();
        let relay = thread::spawn(move || {
            serve_tcp_streams(listener, &inside, |mut stream| {
                accepted.send(()).unwrap();
                Some(thread::spawn(move || {
                    stream.set_nonblocking(false).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut byte = [0; 1];
                    if stream.read_exact(&mut byte).is_ok() {
                        let _ = stream.write_all(&byte);
                    }
                }))
            });
        });
        let exercise = || -> io::Result<[u8; 1]> {
            let slots = (0..MAX_PEERS)
                .map(|_| TcpStream::connect_timeout(&address, Duration::from_secs(1)))
                .collect::<io::Result<Vec<_>>>()?;
            for _ in &slots {
                ready
                    .recv_timeout(Duration::from_secs(1))
                    .map_err(io::Error::other)?;
            }
            let mut pending = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
            pending.set_read_timeout(Some(Duration::from_secs(1)))?;
            pending.write_all(b"x")?;
            // Let the accept loop observe the full set before releasing it.
            thread::sleep(Duration::from_millis(50));
            if ready.try_recv().is_ok() {
                return Err(io::Error::other(
                    "relay accepted more than its bounded slots",
                ));
            }
            drop(slots);
            let mut reply = [0; 1];
            pending.read_exact(&mut reply)?;
            Ok(reply)
        };
        let result = exercise();
        stopped.store(true, Ordering::Release);
        relay.join().unwrap();
        assert_eq!(result.unwrap(), *b"x");
    }

    #[test]
    fn accepts_ephemeral_and_explicit_loopback_ports() {
        for (host, expected) in [("", 0), ("0", 0), ("8190", 8190)] {
            let config = json!({
                "ExposedPorts":{"8080/tcp":{}},
                "HostConfig":{"PortBindings":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":host}]}}
            });
            let port = RequestedPort::parse(&config, false).unwrap().unwrap();
            assert_eq!((port.0[0].guest, port.0[0].host.port()), (8080, expected));
        }
    }

    #[test]
    fn omitted_compose_bind_address_publishes_on_loopback() {
        for binding in [
            json!({"HostPort":"63001"}),
            json!({"HostIp":"","HostPort":"63001"}),
        ] {
            let config = json!({"ExposedPorts":{"63001/tcp":{}},
                "HostConfig":{"PortBindings":{"63001/tcp":[binding]}}});
            let port = RequestedPort::parse(&config, false).unwrap().unwrap();
            assert_eq!(
                port.0[0].host,
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, 63001)
            );
        }
    }

    #[test]
    fn failed_second_listener_releases_the_first() {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let temporary = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let first = temporary.local_addr().unwrap().port();
        drop(temporary);
        let endpoint = Endpoint {
            directory: PathBuf::from("/unused"),
            identity: session::Identity {
                vcpu_count: 2,
                pid: 1,
                image_digest: "test".into(),
                memory_mib: 2048,
            },
            key: [0; 32],
            boot: "test".into(),
        };
        let request = RequestedPort(vec![
            RequestedMapping {
                guest: 8787,
                host: SocketAddrV4::new(Ipv4Addr::LOCALHOST, first),
                protocol: Protocol::Tcp,
            },
            RequestedMapping {
                guest: 8788,
                host: SocketAddrV4::new(Ipv4Addr::LOCALHOST, occupied.local_addr().unwrap().port()),
                protocol: Protocol::Tcp,
            },
        ]);
        assert!(PublishedPort::bind(request, endpoint).is_err());
        assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, first)).is_ok());
    }

    #[test]
    fn accepts_multiple_loopback_mappings_and_preserves_each_target() {
        let config = json!({"ExposedPorts":{"8787/tcp":{},"8788/tcp":{}},
            "HostConfig":{"PortBindings":{
                "8787/tcp":[{"HostIp":"127.0.0.1","HostPort":"18787"}],
                "8788/tcp":[{"HostIp":"127.0.0.1","HostPort":"18788"}]}}});
        let parsed = RequestedPort::parse(&config, false).unwrap().unwrap();
        assert_eq!(
            parsed
                .0
                .iter()
                .map(|p| (p.guest, p.host.port()))
                .collect::<Vec<_>>(),
            [(8787, 18787), (8788, 18788)]
        );
        let mut invalid = config.clone();
        invalid["HostConfig"]["PortBindings"]["8788/tcp"][0]["HostIp"] = json!("0.0.0.0");
        assert!(RequestedPort::parse(&invalid, false).is_err());
    }

    #[test]
    fn accepts_udp_only_at_an_address_authorized_by_the_profile() {
        let request = |host| {
            json!({
                "ExposedPorts":{"8080/udp":{}},
                "HostConfig":{"PortBindings":{"8080/udp":[{"HostIp":host,"HostPort":"0"}]}}
            })
        };
        let loopback = RequestedPort::parse(&request("127.0.0.1"), false)
            .unwrap()
            .unwrap();
        assert_eq!(loopback.0[0].protocol, Protocol::Udp);
        assert!(RequestedPort::parse(&request("192.168.0.5"), false).is_err());
        assert!(RequestedPort::parse(&request("192.168.0.5"), true).is_ok());
        assert!(RequestedPort::parse(&request("192.0.2.5"), true).is_err());
    }

    #[test]
    fn rejects_wildcards_and_contradictory_exposure() {
        for (ip, mapping, exposed) in [
            ("0.0.0.0", "8080/tcp", "8080/tcp"),
            ("127.0.0.1", "8080/tcp", "8081/tcp"),
        ] {
            let config = json!({
                "ExposedPorts":{(exposed):{}},
                "HostConfig":{"PortBindings":{(mapping):[{"HostIp":ip,"HostPort":"0"}]}}
            });
            assert!(RequestedPort::parse(&config, true).is_err());
        }
    }
}
