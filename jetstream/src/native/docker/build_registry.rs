use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use conjet_launch_service::socket::Stream;

use super::{Owner, STOP};

const HEADER_LIMIT: usize = 8192;
const INLINE_BYTES: u64 = 8192;
const RETRY_INTERVAL: Duration = Duration::from_millis(50);
const WORKERS: usize = conjet_launch_service::handshake::BUILD_RELAY_CONNECTIONS;

pub(super) struct Relay {
    owner: Arc<Owner>,
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl Relay {
    pub(super) fn start(owner: &Arc<Owner>, trace: bool) -> io::Result<Self> {
        let mut relay = Self {
            owner: owner.clone(),
            stop: Arc::new(AtomicBool::new(false)),
            workers: Vec::with_capacity(WORKERS),
        };
        let acceptance = Arc::new(Mutex::new(()));
        for _ in 0..WORKERS {
            let acceptance = acceptance.clone();
            let owner = owner.clone();
            let stop = relay.stop.clone();
            relay.workers.push(
                thread::Builder::new()
                    .name("native-build-registry".into())
                    .spawn(move || {
                        let stopping =
                            || stop.load(Ordering::Acquire) || STOP.load(Ordering::Acquire);
                        while !stopping() {
                            // Only one idle poller holds a control connection.
                            // Busy transfers release this gate to the next worker.
                            let mut gate = Some(acceptance.lock().unwrap());
                            if stopping() {
                                break;
                            }
                            // Worker startup publishes a container event under the ledger
                            // lock. Sleep without polling when no builder is running.
                            let ledger = owner
                                .event_changed
                                .wait_while(owner.ledger.lock().unwrap(), |ledger| {
                                    !stopping()
                                        && !ledger.closing
                                        && !ledger.has_build_registry_worker()
                                })
                                .unwrap();
                            if stopping() || ledger.closing {
                                break;
                            }
                            drop(ledger);
                            let Ok(mut peer) = owner.scoped_peer() else {
                                thread::sleep(RETRY_INTERVAL);
                                continue;
                            };
                            while !stopping() && owner.has_build_registry_worker() {
                                let started = Instant::now();
                                match peer.poll_build_registry() {
                                    Ok(true) => {
                                        drop(gate.take());
                                        if let Err(error) =
                                            serve(&owner, &mut peer.into_build_registry(), trace)
                                        {
                                            eprintln!("native build relay failed: {error:#}");
                                        }
                                        break;
                                    }
                                    Ok(false) => {
                                        // The guest already waits up to 150 ms for a connection.
                                        // Back off only on a quick miss (busy or no listener).
                                        if let Some(wait) =
                                            RETRY_INTERVAL.checked_sub(started.elapsed())
                                        {
                                            thread::sleep(wait);
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                        }
                    })?,
            );
        }
        Ok(relay)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        {
            // Pair the predicate update with wait_while, including partial
            // startup where the owner's regular shutdown path did not run.
            let _ledger = self.owner.ledger.lock().unwrap();
            self.stop.store(true, Ordering::Release);
            self.owner.event_changed.notify_all();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Object<'a> {
    Ping,
    Content {
        repository: &'a str,
        digest: &'a str,
        manifest: bool,
    },
}

fn request(line: &str) -> anyhow::Result<(bool, Object<'_>)> {
    let mut fields = line.split_ascii_whitespace();
    let head = match fields.next() {
        Some("GET") => false,
        Some("HEAD") => true,
        _ => anyhow::bail!("unsupported registry method"),
    };
    let url = fields.next().context("missing registry path")?;
    ensure!(
        fields.next() == Some("HTTP/1.1") && fields.next().is_none(),
        "unsupported registry request layout"
    );
    let (path, query) = url.split_once('?').map_or((url, ""), |pair| pair);
    ensure!(
        matches!(query, "" | "ns=docker.io"),
        "unsupported registry namespace"
    );
    let path = path
        .strip_prefix("/v2/")
        .context("expected a distribution request")?;
    if path.is_empty() {
        return Ok((head, Object::Ping));
    }
    let (path, digest) = path.rsplit_once('/').context("missing registry digest")?;
    let (repository, kind) = path
        .rsplit_once('/')
        .context("missing registry repository")?;
    ensure!(
        super::build_mirror::repository(repository),
        "invalid registry repository"
    );
    let manifest = match kind {
        "manifests" => true,
        "blobs" => false,
        _ => anyhow::bail!("unsupported registry object"),
    };
    ensure!(
        super::request::digest(digest) || (manifest && super::public_registry::valid_tag(digest)),
        "expected a registry digest or a supported image tag"
    );
    Ok((
        head,
        Object::Content {
            repository,
            digest,
            manifest,
        },
    ))
}

// A CONNECT request and the first tunnel bytes may arrive in the same read.
fn read_header<'a>(
    reader: &mut impl Read,
    buffer: &'a mut [u8],
) -> anyhow::Result<(&'a str, &'a [u8])> {
    let mut used: usize = 0;
    loop {
        ensure!(used < buffer.len(), "registry header limit exceeded");
        let start = used.saturating_sub(3);
        let size = reader.read(&mut buffer[used..])?;
        ensure!(size > 0, "truncated registry header");
        used += size;
        if let Some(offset) = buffer[start..used]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        {
            let end = start + offset + 4;
            return Ok((std::str::from_utf8(&buffer[..end])?, &buffer[end..used]));
        }
    }
}

fn serve(owner: &Owner, stream: &mut Stream, trace: bool) -> anyhow::Result<()> {
    let mut buffer = [0; HEADER_LIMIT];
    let (header, prefix) = match read_header(stream, &mut buffer) {
        Ok(parts) => parts,
        Err(error) => {
            stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
            return Err(error);
        }
    };
    let line = header
        .split("\r\n")
        .next()
        .context("missing registry request")?;
    if line.starts_with("CONNECT ")
        || line
            .split_whitespace()
            .nth(1)
            .is_some_and(|url| url.starts_with("http://"))
    {
        return super::build_proxy::serve(owner, stream, header, prefix);
    }
    let (head, object) = match request(line) {
        Ok(request) => request,
        Err(error) => {
            stream.write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
            return Err(error);
        }
    };
    let Object::Content {
        repository,
        digest,
        manifest,
    } = object
    else {
        stream.write_all(b"HTTP/1.1 200 OK\r\nDocker-Distribution-Api-Version: registry/2.0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    };
    // Release the image store before waiting on registry I/O. Container
    // creation and image inspection must not queue behind a layer download.
    let mirror = owner
        .store
        .as_ref()
        .context("registry mirror requires a private store")?
        .lock()
        .unwrap()
        .build_mirror();
    let result = mirror.and_then(|cache| cache.read(repository, digest, manifest));
    match result {
        Ok((file, content_type, digest, cached)) => {
            let size = file.metadata()?.len();
            send_object(stream, file, head, content_type, &digest, size)?;
            if trace {
                eprintln!(
                    "{}",
                    serde_json::json!({
                        "event":"build_registry", "repository":repository, "digest":digest,
                        "head":head, "manifest":manifest, "bytes":if head {0} else {size},
                        "source":if cached {"verified-cache"} else {"public-https"},
                    })
                );
            }
        }
        Err(error) => {
            eprintln!("native build registry could not serve the pinned object: {error:#}");
            stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )?;
        }
    }
    Ok(())
}

fn send_object(
    stream: &mut impl Write,
    file: impl Read,
    head: bool,
    content_type: &str,
    digest: &str,
    size: u64,
) -> anyhow::Result<()> {
    // Each Stream write polls and sends across the VM boundary. Send a single
    // frame for HEAD and small manifests, and stream larger objects as before.
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {size}\r\nDocker-Content-Digest: {digest}\r\nConnection: close\r\n\r\n"
    ).into_bytes();
    if !head && size <= INLINE_BYTES {
        response.reserve(size as usize + 1);
        ensure!(
            file.take(size + 1).read_to_end(&mut response)? as u64 == size,
            "registry object size changed during transfer"
        );
        stream.write_all(&response)?;
        return Ok(());
    }
    stream.write_all(&response)?;
    if !head {
        let mut body = file.take(size);
        ensure!(
            io::copy(&mut body, stream)? == size && body.into_inner().read(&mut [0])? == 0,
            "registry object size changed during transfer"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_reply_coalesces_headers_and_body_without_changing_head_or_layer_bytes() {
        #[derive(Default)]
        struct Sink(Vec<Vec<u8>>);
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.push(bytes.to_vec());
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let digest = format!("sha256:{}", "a".repeat(64));
        for size in [7, INLINE_BYTES, INLINE_BYTES + 1] {
            let bytes = vec![1; size as usize];
            for head in [false, true] {
                let mut sink = Sink::default();
                send_object(&mut sink, bytes.as_slice(), head, "test", &digest, size).unwrap();
                if head || size <= INLINE_BYTES {
                    assert_eq!(sink.0.len(), 1);
                }
                let mut expected = format!("HTTP/1.1 200 OK\r\nContent-Type: test\r\nContent-Length: {size}\r\nDocker-Content-Digest: {digest}\r\nConnection: close\r\n\r\n").into_bytes();
                if !head {
                    expected.extend_from_slice(&bytes);
                }
                assert_eq!(sink.0.concat(), expected);
            }
            for actual in [size - 1, size + 1] {
                let body = io::repeat(0).take(actual);
                assert!(send_object(&mut io::sink(), body, false, "test", &digest, size).is_err());
            }
        }
    }

    #[test]
    fn relay_preserves_coalesced_tunnel_bytes_and_split_headers() {
        let header = "CONNECT example.org:443 HTTP/1.1\r\n\r\n";
        let tls = b"\x16\x03\x01\xff";
        let bytes = [header.as_bytes(), tls].concat();
        let mut buffer = [0; HEADER_LIMIT];
        for split in 0..header.len() {
            let mut stream = bytes[..split].chain(&bytes[split..]);
            assert_eq!(
                read_header(&mut stream, &mut buffer).unwrap(),
                (header, tls.as_slice())
            );
        }
        assert!(read_header(&mut &bytes[..header.len() - 1], &mut buffer).is_err());
        assert!(read_header(&mut bytes.as_slice(), &mut buffer[..header.len() - 1]).is_err());
    }

    #[test]
    fn registry_accepts_only_distribution_reads_by_digest() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let path = format!("/v2/library/node/manifests/{digest}?ns=docker.io");
        assert_eq!(
            request(&format!("HEAD {path} HTTP/1.1")).unwrap(),
            (
                true,
                Object::Content {
                    repository: "library/node",
                    digest: &digest,
                    manifest: true
                }
            )
        );
        assert!(request("HEAD /v2/docker/dockerfile/manifests/1?ns=docker.io HTTP/1.1").is_ok());
        for line in [
            format!("PUT {path} HTTP/1.1"),
            "GET /v2/library/node/blobs/latest HTTP/1.1".into(),
            format!("GET /v2/library/node/blobs/{digest}?ns=example.com HTTP/1.1"),
            format!("GET http://example.com/v2/library/node/blobs/{digest} HTTP/1.1"),
        ] {
            assert!(request(&line).is_err());
        }
    }
}
