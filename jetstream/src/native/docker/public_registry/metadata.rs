//! Anonymous Docker Hub reads for builds and pulls. Preserve DNS, TCP and TLS state between
//! requests without pooling request headers or changing the account pull path.
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use curl::easy::{Easy, List};

use super::super::registry::remaining;
use super::{transient_transfer, AnonymousPull, Token};

// Bound in-memory registry responses. The build mirror can also stream
// larger layers through the pool directly to its private verified file.
pub(in super::super) const BUFFERED_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Default)]
enum State {
    #[default]
    Empty,
    Acquiring,
    Ready(Arc<AnonymousPull>),
    Failed(String),
}

#[derive(Default)]
struct Scope {
    state: Mutex<State>,
    changed: Condvar,
}

impl Scope {
    fn acquire(
        &self,
        repo: &str,
        deadline: Instant,
        fetch: impl FnOnce() -> anyhow::Result<AnonymousPull>,
    ) -> anyhow::Result<Arc<AnonymousPull>> {
        let mut state = self.state.lock().unwrap();
        loop {
            let wait = remaining(deadline)?;
            match &*state {
                State::Ready(pull) if pull.reusable_for(repo) => return Ok(pull.clone()),
                State::Failed(error) => return Err(anyhow::Error::msg(error.clone())),
                State::Acquiring => {
                    state = self.changed.wait_timeout(state, wait).unwrap().0;
                }
                State::Empty | State::Ready(_) => break,
            }
        }
        *state = State::Acquiring;
        drop(state);
        // Network I/O never holds the lock. Each waiter keeps its own deadline.
        let result = fetch().map(Arc::new);
        *self.state.lock().unwrap() = match &result {
            Ok(pull) => State::Ready(pull.clone()),
            Err(error) => State::Failed(format!("{error:#}")),
        };
        self.changed.notify_all();
        result
    }
}

#[derive(Default)]
pub(in super::super) struct Client {
    connections: OnceLock<Connections>,
    connect_on_first_scope: AtomicBool,
    scopes: Mutex<BTreeMap<String, Arc<Scope>>>,
}

impl Client {
    pub(in super::super) fn for_builds() -> Self {
        Self {
            connect_on_first_scope: AtomicBool::new(true),
            ..Self::default()
        }
    }

    fn scope(&self, repo: &str) -> Arc<Scope> {
        let mut scopes = self.scopes.lock().unwrap();
        if let Some(scope) = scopes.get_mut(repo) {
            // Existing waiters see the same failure. A later request retries.
            if matches!(*scope.state.lock().unwrap(), State::Failed(_)) {
                *scope = Arc::default();
            }
            return scope.clone();
        }
        // Only idle scopes can be evicted. The relay bounds concurrent readers.
        if scopes.len() >= conjet_launch_service::handshake::BUILD_RELAY_CONNECTIONS {
            scopes.retain(|name, scope| {
                Arc::strong_count(scope) > 1
                    || matches!(&*scope.state.lock().unwrap(), State::Ready(pull) if pull.reusable_for(name))
            });
            if scopes.len() >= conjet_launch_service::handshake::BUILD_RELAY_CONNECTIONS {
                if let Some(key) = scopes
                    .iter()
                    .find(|(_, scope)| Arc::strong_count(scope) == 1)
                    .map(|(name, _)| name.clone())
                {
                    scopes.remove(&key);
                }
            }
        }
        scopes.entry(repo.to_owned()).or_default().clone()
    }

    fn with_scope<T>(
        &self,
        repo: &str,
        deadline: Instant,
        transfer: impl FnOnce(&Connections, &Token) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let connections = self.connections.get_or_init(Connections::default);
        let scope = self.scope(repo);
        let pull = scope.acquire(repo, deadline, || {
            let body = connections
                .token_body(
                    &Token::anonymous_url(repo),
                    "https://registry-1.docker.io/v2/",
                    self.connect_on_first_scope.swap(false, Ordering::Relaxed),
                    deadline,
                )
                .context("request Docker Hub mirror scope")?;
            Ok(AnonymousPull {
                repository: repo.to_owned(),
                acquired: Instant::now(),
                token: Token::decode_token(&body)?,
            })
        })?;
        transfer(connections, &pull.token).inspect_err(|_| {
            let mut slot = scope.state.lock().unwrap();
            if matches!(&*slot, State::Ready(current) if Arc::ptr_eq(current, &pull)) {
                *slot = State::Empty;
            }
        })
    }

    // Callers parsing metadata can consume the bounded transfer buffer directly.
    pub(in super::super) fn read(
        &self,
        repo: &str,
        kind: &str,
        reference: &str,
        bound: usize,
        deadline: Instant,
    ) -> anyhow::Result<Vec<u8>> {
        ensure!(
            (1..=BUFFERED_LIMIT).contains(&bound),
            "invalid buffered registry bound"
        );
        self.with_scope(repo, deadline, |connections, token| {
            connections.download(token, repo, kind, reference, bound, deadline)
        })
    }

    // Keep large BuildKit layers off the heap. The mirror reserves one
    // file-transfer slot, leaving the other pooled handles for metadata.
    pub(in super::super) fn stream_layer(
        &self,
        repo: &str,
        reference: &str,
        bound: usize,
        deadline: Instant,
        writer: &mut impl Write,
    ) -> anyhow::Result<u64> {
        self.with_scope(repo, deadline, |connections, token| {
            let url = format!("https://registry-1.docker.io/v2/{repo}/blobs/{reference}");
            connections.with_handle(deadline, |handle| {
                fetch_into(
                    handle,
                    &url,
                    Some(token),
                    bound,
                    deadline,
                    Destination::Layer(writer),
                )
            })
        })
    }

    pub(in super::super) fn download(
        &self,
        repo: &str,
        kind: &str,
        reference: &str,
        bound: usize,
        deadline: Instant,
        writer: &mut impl Write,
    ) -> anyhow::Result<u64> {
        if bound <= BUFFERED_LIMIT {
            let body = self.read(repo, kind, reference, bound, deadline)?;
            writer.write_all(&body)?;
            Ok(body.len() as u64)
        } else {
            self.with_scope(repo, deadline, |_, token| {
                token.download(repo, kind, reference, bound, deadline, writer)
            })
        }
    }
}

struct Connections {
    idle: Mutex<Vec<Easy>>,
    available: Condvar,
}

impl Default for Connections {
    fn default() -> Self {
        Self {
            idle: Mutex::new((0..4).map(|_| Easy::new()).collect()),
            available: Condvar::new(),
        }
    }
}

impl Connections {
    fn token_body(
        &self,
        url: &str,
        registry: &str,
        connect: bool,
        deadline: Instant,
    ) -> anyhow::Result<Vec<u8>> {
        let token = || self.get(url, None, 65_536, deadline);
        // On the first cold BuildKit miss, overlap the public v2 handshake
        // with the independent anonymous scope lookup. Never queue a probe
        // behind metadata or take the last handle needed by the token.
        let handle = if connect {
            let mut idle = self.idle.lock().unwrap();
            (idle.len() >= 2).then(|| idle.pop().unwrap())
        } else {
            None
        };
        let Some(mut spare) = handle else {
            return token();
        };
        let result = std::thread::scope(|scope| {
            // This is only a connection hint. A rejected HEAD or thread
            // allocation failure leaves the normal authenticated GET intact.
            let _probe = std::thread::Builder::new()
                .name("hub-connect".into())
                .spawn_scoped(scope, || preconnect(&mut spare, registry, deadline));
            token()
        });
        self.recycle(spare);
        result
    }

    fn download(
        &self,
        token: &Token,
        repository: &str,
        kind: &str,
        reference: &str,
        bound: usize,
        deadline: Instant,
    ) -> anyhow::Result<Vec<u8>> {
        let url = format!("https://registry-1.docker.io/v2/{repository}/{kind}/{reference}");
        self.get(&url, Some(token), bound, deadline)
            .with_context(|| format!("fetch Docker Hub {repository}/{kind}/{reference}"))
    }

    fn get(
        &self,
        url: &str,
        token: Option<&Token>,
        bound: usize,
        deadline: Instant,
    ) -> anyhow::Result<Vec<u8>> {
        self.with_handle(deadline, |handle| {
            fetch(handle, url, token, bound, deadline)
        })
    }

    fn with_handle<T>(
        &self,
        deadline: Instant,
        run: impl FnOnce(&mut Easy) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        let mut idle = self.idle.lock().unwrap();
        let mut handle = loop {
            if let Some(handle) = idle.pop() {
                break handle;
            }
            idle = self
                .available
                .wait_timeout(idle, remaining(deadline)?)
                .unwrap()
                .0;
        };
        drop(idle);
        let result = run(&mut handle);
        self.recycle(handle);
        result
    }

    fn recycle(&self, mut handle: Easy) {
        handle.reset();
        self.idle.lock().unwrap().push(handle);
        self.available.notify_one();
    }
}

// This is always a bare HEAD to the registry origin. Never forward headers,
// follow a redirect, or use the status or body to authorize a transfer.
fn preconnect(handle: &mut Easy, registry: &str, deadline: Instant) -> anyhow::Result<()> {
    handle.reset();
    handle.proxy("")?;
    handle.url(registry)?;
    handle.nobody(true)?;
    handle.timeout(
        remaining(deadline)?.clamp(Duration::from_millis(1), Duration::from_millis(800)),
    )?;
    handle.progress(true)?;
    let mut transfer = handle.transfer();
    transfer.progress_function(|_, _, _, _| remaining(deadline).is_ok())?;
    transfer.perform()?;
    Ok(())
}

fn fetch(
    handle: &mut Easy,
    origin: &str,
    token: Option<&Token>,
    bound: usize,
    deadline: Instant,
) -> anyhow::Result<Vec<u8>> {
    let mut body = Vec::new();
    fetch_into(
        handle,
        origin,
        token,
        bound,
        deadline,
        Destination::Buffered(&mut body),
    )?;
    Ok(body)
}

enum Destination<'a> {
    Buffered(&'a mut Vec<u8>),
    Layer(&'a mut dyn Write),
}

fn fetch_into(
    handle: &mut Easy,
    origin: &str,
    token: Option<&Token>,
    bound: usize,
    deadline: Instant,
    mut destination: Destination<'_>,
) -> anyhow::Result<u64> {
    let limit = if bound > crate::native::oci_stage::LAYER_BUDGET {
        Duration::from_secs(90)
    } else {
        Duration::from_secs(20)
    };
    let mut url = origin.to_owned();
    let mut retries = 0;
    let mut redirects = 0;
    loop {
        handle.reset();
        handle.proxy("")?;
        handle.url(&url)?;
        handle.connect_timeout(Duration::from_secs(5))?;
        // The registry helper caps individual local socket waits at four
        // seconds. A remote transfer needs its own bounded attempt window.
        remaining(deadline)?;
        handle.timeout(
            deadline
                .saturating_duration_since(Instant::now())
                .min(limit)
                .max(Duration::from_millis(1)),
        )?;
        // A redirect response can be larger than a tiny config blob.
        let response_limit = bound.max(8192);
        handle.max_filesize(response_limit as u64)?;
        handle.fail_on_error(true)?;
        handle.progress(true)?;
        let mut headers = List::new();
        headers.append(super::ACCEPT)?;
        // Do not forward the repository scope to the blob CDN.
        if let Some(token) = token.filter(|_| redirects == 0) {
            headers.append(&format!("Authorization: Bearer {}", token.0))?;
        }
        handle.http_headers(headers)?;
        let mut received = 0;
        let mut written = 0;
        let mut write_error = None;
        let result = {
            // Consume redirect bodies without committing their bytes to the
            // verified destination. The final status is checked again below.
            let successful = std::cell::Cell::new(false);
            let mut transfer = handle.transfer();
            transfer.progress_function(|_, _, _, _| remaining(deadline).is_ok())?;
            transfer.header_function(|line| {
                if line.starts_with(b"HTTP/") {
                    successful.set(
                        line.split(|byte| byte.is_ascii_whitespace())
                            .filter(|s| !s.is_empty())
                            .nth(1)
                            == Some(b"200".as_slice()),
                    );
                }
                true
            })?;
            transfer.write_function(|chunk| {
                if chunk.len() > response_limit - received {
                    return Ok(0);
                }
                received += chunk.len();
                if !successful.get() {
                    return Ok(chunk.len());
                }
                match &mut destination {
                    Destination::Buffered(body) => body.extend_from_slice(chunk),
                    Destination::Layer(writer) => {
                        if let Err(error) = writer.write_all(chunk) {
                            write_error = Some(error);
                            return Ok(0);
                        }
                    }
                }
                written += chunk.len();
                Ok(chunk.len())
            })?;
            transfer.perform()
        };
        if let Some(error) = write_error {
            return Err(error.into());
        }
        if let Err(error) = result {
            // Only a private buffer can be reset after a partial response.
            // Never append a second response to the verified file stream.
            if retries == 2 || !transient_transfer(Some(error.code() as i32)) {
                return Err(error.into());
            }
            match &mut destination {
                Destination::Buffered(body) => body.clear(),
                Destination::Layer(_) if written != 0 => return Err(error.into()),
                Destination::Layer(_) => {}
            }
            retries += 1;
            std::thread::sleep(remaining(deadline)?.min(Duration::from_millis(150 * retries)));
            continue;
        }
        match handle.response_code()? {
            200 => {
                ensure!(
                    received == written,
                    "inconsistent Docker Hub response status"
                );
                ensure!(written <= bound, "mirror body exceeds descriptor bound");
                return Ok(written as u64);
            }
            301 | 302 | 303 | 307 | 308 if redirects < 4 => {
                ensure!(written == 0, "registry redirect included committed bytes");
                let next = handle
                    .redirect_url()?
                    .context("missing registry redirect")?;
                ensure!(
                    next.starts_with("https://"),
                    "expected HTTPS registry redirect"
                );
                url = next.to_owned();
                redirects += 1;
            }
            status => anyhow::bail!("unexpected Docker Hub response status {status}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn scope_waiter_times_out_without_cancelling_the_active_request() {
        let scope = Scope::default();
        let repo = "library/test";
        let deadline = Instant::now() + Duration::from_secs(2);
        let pull = std::thread::scope(|threads| {
            let (started, wait) = std::sync::mpsc::channel();
            let (release, ready) = std::sync::mpsc::channel();
            let owner = &scope;
            let active = threads.spawn(move || {
                owner.acquire(repo, deadline, || {
                    started.send(()).unwrap();
                    ready.recv_timeout(remaining(deadline)?)?;
                    Ok(AnonymousPull {
                        repository: repo.to_owned(),
                        acquired: Instant::now(),
                        token: Token("fixture".into()),
                    })
                })
            });
            wait.recv_timeout(remaining(deadline).unwrap()).unwrap();
            let short = Instant::now() + Duration::from_millis(20);
            let error = scope
                .acquire(repo, short, || panic!("duplicate acquisition"))
                .err()
                .unwrap();
            assert!(error.to_string().contains("deadline elapsed"));
            assert!(Instant::now() >= short);
            release.send(()).unwrap();
            active.join().unwrap().unwrap()
        });
        let cached = scope
            .acquire(repo, deadline, || panic!("lost active acquisition"))
            .unwrap();
        assert!(Arc::ptr_eq(&pull, &cached));
    }

    #[test]
    fn acquisition_failure_is_shared_but_does_not_poison_the_next_request() {
        let cache = Client::default();
        let repo = "library/test";
        let deadline = Instant::now() + Duration::from_secs(2);
        let active = cache.scope(repo);
        let queued = cache.scope(repo);
        assert!(active
            .acquire(repo, deadline, || anyhow::bail!("offline"))
            .is_err());
        let error = queued
            .acquire(repo, deadline, || panic!("duplicate acquisition"))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "offline");
        let retry = cache.scope(repo);
        assert!(!Arc::ptr_eq(&active, &retry));
        assert!(retry
            .acquire(repo, deadline, || Ok(AnonymousPull {
                repository: repo.to_owned(),
                acquired: Instant::now(),
                token: Token("fixture".into()),
            }))
            .is_ok());
    }

    #[test]
    fn scopes_survive_interleaved_repositories_and_are_bounded() {
        let cache = Client::default();
        let first = cache.scope("library/test");
        for n in 0..100 {
            assert!(!Arc::ptr_eq(
                &first,
                &cache.scope(&format!("library/other{n}"))
            ));
        }
        assert!(Arc::ptr_eq(&first, &cache.scope("library/test")));
        assert!(
            cache.scopes.lock().unwrap().len()
                <= conjet_launch_service::handshake::BUILD_RELAY_CONNECTIONS
        );
    }

    #[test]
    fn layer_stream_skips_redirects_and_never_replays_partial_bytes() {
        for (status, headers, expected, succeeds) in [
            ("200 OK", "Content-Length: 4", "data", true),
            (
                "307 Temporary Redirect",
                "Location: http://example.invalid/\r\nContent-Length: 4",
                "",
                false,
            ),
            ("200 OK", "Content-Length: 9", "data", false),
        ] {
            let deadline = Instant::now() + Duration::from_secs(2);
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let mut socket = accept(&listener, deadline);
                read_request(&mut socket, deadline);
                write!(
                    socket.get_mut(),
                    "HTTP/1.1 {status}\r\nConnection: close\r\n{headers}\r\n\r\ndata"
                )
                .unwrap();
                drop(socket);
                listener
            });
            let pool = Connections::default();
            let mut body = Vec::new();
            let result = pool.with_handle(deadline, |handle| {
                fetch_into(
                    handle,
                    &url,
                    None,
                    BUFFERED_LIMIT + 1,
                    deadline,
                    Destination::Layer(&mut body),
                )
            });
            let listener = server.join().unwrap();
            assert_eq!(result.is_ok(), succeeds, "{result:?}");
            assert_eq!(body, expected.as_bytes());
            assert_eq!(pool.idle.lock().unwrap().len(), 4);
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }

    #[test]
    fn large_layer_stream_exceeds_the_buffer_limit_without_a_body_allocation() {
        use std::io::{self, Read};

        let size = 56 * 1024 * 1024;
        let deadline = Instant::now() + Duration::from_secs(5);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut socket = accept(&listener, deadline);
            read_request(&mut socket, deadline);
            write!(
                socket.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n"
            )
            .unwrap();
            io::copy(&mut io::repeat(42).take(size as u64), socket.get_mut()).unwrap()
        });
        let received = fetch_into(
            &mut Easy::new(),
            &url,
            None,
            size,
            deadline,
            Destination::Layer(&mut io::sink()),
        );
        assert_eq!(server.join().unwrap(), size as u64);
        assert_eq!(received.unwrap(), size as u64);
    }

    #[test]
    fn layer_stream_reports_the_destination_write_failure() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut socket = accept(&listener, deadline);
            read_request(&mut socket, deadline);
            write!(
                socket.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndata"
            )
            .unwrap();
        });
        let mut short = &mut [0_u8; 2][..];
        let err = fetch_into(
            &mut Easy::new(),
            &url,
            None,
            BUFFERED_LIMIT + 1,
            deadline,
            Destination::Layer(&mut short),
        )
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(
            err.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::WriteZero
        );
    }

    #[test]
    fn rejects_oversize_metadata_and_insecure_redirects() {
        for (status, detail, expected) in [
            ("200 OK", "", "descriptor bound"),
            (
                "307 Temporary Redirect",
                "Location: http://127.0.0.1:1/unused\r\n",
                "HTTPS registry redirect",
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/metadata", listener.local_addr().unwrap());
            let deadline = Instant::now() + Duration::from_secs(2);
            let server = std::thread::spawn(move || {
                let mut socket = accept(&listener, deadline);
                read_request(&mut socket, deadline);
                write!(
                    socket.get_mut(),
                    "HTTP/1.1 {status}\r\n{detail}Content-Length: 5\r\n\r\nextra"
                )
                .unwrap();
            });
            let result = fetch(&mut Easy::new(), &url, None, 4, deadline);
            server.join().unwrap();
            assert!(result.unwrap_err().to_string().contains(expected));
        }
    }

    fn accept(listener: &TcpListener, deadline: Instant) -> BufReader<TcpStream> {
        listener.set_nonblocking(true).unwrap();
        loop {
            let wait = remaining(deadline).unwrap();
            match listener.accept() {
                Ok((socket, _)) => {
                    socket.set_nonblocking(false).unwrap();
                    return BufReader::new(socket);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(wait.min(Duration::from_millis(2)));
                }
                Err(error) => panic!("fixture accept failed: {error}"),
            }
        }
    }

    fn read_request(socket: &mut BufReader<TcpStream>, deadline: Instant) {
        let mut line = String::new();
        loop {
            socket
                .get_ref()
                .set_read_timeout(Some(remaining(deadline).unwrap()))
                .unwrap();
            line.clear();
            assert_ne!(socket.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                socket
                    .get_ref()
                    .set_write_timeout(Some(remaining(deadline).unwrap()))
                    .unwrap();
                break;
            }
        }
    }

    #[test]
    fn anonymous_registry_probe_overlaps_token_and_releases_handle_on_rejection() {
        let deadline = Instant::now() + Duration::from_secs(3);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            // Neither endpoint replies until both have connected.
            let mut sockets = [accept(&listener, deadline), accept(&listener, deadline)];
            let mut paths = Vec::new();
            for socket in &mut sockets {
                socket
                    .get_ref()
                    .set_read_timeout(Some(remaining(deadline).unwrap()))
                    .unwrap();
                let mut line = String::new();
                socket.read_line(&mut line).unwrap();
                paths.push(line.trim().to_owned());
                let probe = line.starts_with("HEAD ");
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
                }
                let (status, body) = if probe {
                    ("405 Method Not Allowed", "")
                } else {
                    ("200 OK", "ok")
                };
                write!(
                    socket.get_mut(),
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
            paths.sort();
            paths
        });
        let pool = Connections::default();
        let result = pool.token_body(
            &format!("{url}/token"),
            &format!("{url}/v2/"),
            true,
            deadline,
        );
        assert_eq!(
            server.join().unwrap(),
            ["GET /token HTTP/1.1", "HEAD /v2/ HTTP/1.1"]
        );
        assert_eq!(result.unwrap(), b"ok");
        assert_eq!(pool.idle.lock().unwrap().len(), 4);
    }

    #[test]
    fn scoped_reads_reuse_the_socket_and_token_but_fetch_fresh_metadata() {
        let repo = "library/test";
        let deadline = Instant::now() + Duration::from_secs(2);
        let client = Client::default();
        let pull = client
            .scope(repo)
            .acquire(repo, deadline, || {
                Ok(AnonymousPull {
                    repository: repo.to_owned(),
                    acquired: Instant::now(),
                    token: Token("fixture".into()),
                })
            })
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/manifests/latest", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            // A single accepted connection must carry both tag resolutions.
            let mut socket = accept(&listener, deadline);
            for value in ["old", "new"] {
                read_request(&mut socket, deadline);
                write!(
                    socket.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{value}"
                )
                .unwrap();
            }
        });
        for expected in [b"old", b"new"] {
            let body = client
                .with_scope(repo, deadline, |connections, token| {
                    assert!(std::ptr::eq(token, &pull.token));
                    connections.get(&url, Some(token), 3, deadline)
                })
                .unwrap();
            assert_eq!(&body, expected);
        }
        server.join().unwrap();
    }

    #[test]
    fn invalid_buffer_limits_do_not_start_a_scope_or_acquire_connections() {
        let client = Client::default();
        for bound in [0, BUFFERED_LIMIT + 1] {
            let result = client.read("library/test", "blobs", "unused", bound, Instant::now());
            assert!(result.unwrap_err().to_string().contains("registry bound"));
        }
        assert!(client.connections.get().is_none());
        assert!(client.scopes.lock().unwrap().is_empty());
    }

    #[test]
    fn interrupted_metadata_is_restarted_and_the_next_read_reuses_the_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/metadata", listener.local_addr().unwrap());
        let deadline = Instant::now() + Duration::from_secs(4);
        let server = std::thread::spawn(move || {
            for responses in [vec!["bad"], vec!["good", "next"]] {
                let mut socket = accept(&listener, deadline);
                for response in responses {
                    read_request(&mut socket, deadline);
                    write!(
                        socket.get_mut(),
                        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n{response}"
                    )
                    .unwrap();
                }
            }
        });
        let mut handle = Easy::new();
        let token = Token("fixture".into());
        assert_eq!(
            fetch(&mut handle, &url, Some(&token), 4, deadline).unwrap(),
            b"good"
        );
        assert_eq!(
            fetch(&mut handle, &url, Some(&token), 4, deadline).unwrap(),
            b"next"
        );
        server.join().unwrap();
    }
}
