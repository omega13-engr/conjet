//! Anonymous Docker Hub reads for builds and pulls. Preserve DNS, TCP and TLS state between
//! requests without pooling request headers or changing the account pull path.
use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use curl::easy::{Easy, List};

use super::super::registry::remaining;
use super::{transient_transfer, AnonymousPull, Token};

// A single small layer can reuse the registry and CDN connections opened
// for its config. Larger layers keep the bounded streaming file path.
const BUFFERED_LIMIT: usize = 8 * 1024 * 1024;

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
    scopes: Mutex<BTreeMap<String, Arc<Scope>>>,
}

impl Client {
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

    pub(in super::super) fn download(
        &self,
        repo: &str,
        kind: &str,
        reference: &str,
        bound: usize,
        deadline: Instant,
        writer: &mut impl Write,
    ) -> anyhow::Result<u64> {
        ensure!(bound > 0, "registry response has no remaining byte budget");
        let connections = self.connections.get_or_init(Connections::default);
        let scope = self.scope(repo);
        let pull = scope.acquire(repo, deadline, || connections.acquire(repo, deadline))?;
        let download = if bound <= BUFFERED_LIMIT {
            connections
                .download(&pull.token, repo, kind, reference, bound, deadline)
                .and_then(|body| {
                    writer.write_all(&body)?;
                    Ok(body.len() as u64)
                })
        } else {
            pull.token
                .download(repo, kind, reference, bound, deadline, writer)
        };
        download.inspect_err(|_| {
            let mut slot = scope.state.lock().unwrap();
            if matches!(&*slot, State::Ready(current) if Arc::ptr_eq(current, &pull)) {
                *slot = State::Empty;
            }
        })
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
    fn acquire(&self, repository: &str, deadline: Instant) -> anyhow::Result<AnonymousPull> {
        let body = self
            .get(&Token::anonymous_url(repository), None, 65_536, deadline)
            .context("request Docker Hub mirror scope")?;
        Ok(AnonymousPull {
            repository: repository.to_owned(),
            acquired: Instant::now(),
            token: Token::decode_token(&body)?,
        })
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
        let result = fetch(&mut handle, url, token, bound, deadline);
        handle.reset();
        self.idle.lock().unwrap().push(handle);
        self.available.notify_one();
        result
    }
}

fn fetch(
    handle: &mut Easy,
    origin: &str,
    token: Option<&Token>,
    bound: usize,
    deadline: Instant,
) -> anyhow::Result<Vec<u8>> {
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
                .min(Duration::from_secs(20))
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
        let mut body = Vec::new();
        let result = {
            let mut transfer = handle.transfer();
            // A stalled remote read must not hold the native owner open on shutdown.
            transfer.progress_function(|_, _, _, _| remaining(deadline).is_ok())?;
            transfer.write_function(|chunk| {
                if chunk.len() > response_limit - body.len() {
                    return Ok(0);
                }
                body.extend_from_slice(chunk);
                Ok(chunk.len())
            })?;
            transfer.perform()
        };
        if let Err(error) = result {
            // Nothing is committed until the entire response has arrived. A
            // truncated response can be discarded and retried from byte zero.
            if retries == 2 || !transient_transfer(Some(error.code() as i32)) {
                return Err(error.into());
            }
            retries += 1;
            std::thread::sleep(remaining(deadline)?.min(Duration::from_millis(150 * retries)));
            continue;
        }
        match handle.response_code()? {
            200 => {
                ensure!(body.len() <= bound, "mirror body exceeds descriptor bound");
                return Ok(body);
            }
            301 | 302 | 303 | 307 | 308 if redirects < 4 => {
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
            status => anyhow::bail!("unexpected Docker Hub metadata status {status}"),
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
