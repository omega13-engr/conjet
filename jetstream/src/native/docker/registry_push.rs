// A bounded Distribution writer for an explicitly owned loopback endpoint.
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};

const HEADERS: usize = 8192;
const IO_TIMEOUT: Duration = Duration::from_secs(4);

struct Reply {
    status: u16,
    location: Option<String>,
    digest: Option<String>,
}

fn budget(deadline: Instant) -> anyhow::Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    ensure!(!left.is_zero(), "owned registry upload deadline elapsed");
    Ok(left.min(IO_TIMEOUT))
}

fn exchange(
    address: SocketAddr,
    method: &str,
    path: &str,
    content_type: &str,
    size: u64,
    mut payload: impl Read,
    deadline: Instant,
) -> anyhow::Result<Reply> {
    ensure!(
        address.ip().is_loopback() && address.port() != 0,
        "unowned registry upload endpoint"
    );
    let mut socket = TcpStream::connect_timeout(&address, budget(deadline)?)?;
    socket.set_write_timeout(Some(budget(deadline)?))?;
    write!(socket,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {size}\r\n\r\n"
    )?;
    let mut remaining = size;
    let mut bytes = [0; 64 * 1024];
    while remaining > 0 {
        ensure!(
            !super::STOP.load(Ordering::Acquire),
            "registry upload owner stopped"
        );
        let chunk = remaining.min(bytes.len() as u64) as usize;
        payload.read_exact(&mut bytes[..chunk])?;
        socket.set_write_timeout(Some(budget(deadline)?))?;
        socket.write_all(&bytes[..chunk])?;
        remaining -= chunk as u64;
    }
    let mut response = BufReader::new(socket);
    let mut result = Reply {
        status: 0,
        location: None,
        digest: None,
    };
    let mut consumed = 0;
    loop {
        response
            .get_ref()
            .set_read_timeout(Some(budget(deadline)?))?;
        ensure!(
            consumed < HEADERS,
            "registry response exceeded its header bound"
        );
        let mut line = String::new();
        let bytes = (&mut response)
            .take((HEADERS - consumed) as u64)
            .read_line(&mut line)?;
        let line = line
            .strip_suffix("\r\n")
            .context("invalid registry reply framing")?;
        if consumed == 0 {
            let mut parts = line.splitn(3, ' ');
            ensure!(
                matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1")),
                "invalid registry reply version"
            );
            result.status = parts
                .next()
                .context("missing registry response status")?
                .parse()?;
            ensure!(
                (200..=599).contains(&result.status),
                "invalid registry response status"
            );
        } else if line.is_empty() {
            return Ok(result);
        } else {
            let (header, value) = line.split_once(':').context("invalid registry header")?;
            let field = if header.eq_ignore_ascii_case("location") {
                Some(&mut result.location)
            } else if header.eq_ignore_ascii_case("docker-content-digest") {
                Some(&mut result.digest)
            } else {
                None
            };
            if let Some(field) = field {
                ensure!(field.is_none(), "duplicate registry reply field");
                *field = Some(value.trim().to_owned());
            }
        }
        consumed += bytes;
    }
}

fn upload_paths(
    address: SocketAddr,
    prefix: &str,
    location: &str,
    digest: &str,
) -> anyhow::Result<(String, String)> {
    ensure!(
        location.len() <= 8192 && !location.contains('#'),
        "invalid registry upload location"
    );
    let location = if let Some(rest) = location.strip_prefix("http://") {
        let (authority, suffix) = rest.split_once('/').context("malformed upload location")?;
        ensure!(
            authority == address.to_string(),
            "registry changed upload authority"
        );
        format!("/{suffix}")
    } else if location.starts_with('/') {
        location.to_owned()
    } else {
        // The initiation request ends in a slash, so a relative handle
        // resolves against that same repository's upload collection.
        format!("{prefix}{location}")
    };
    let (path, query) = location.split_once('?').unwrap_or((&location, ""));
    let upload = path
        .strip_prefix(prefix)
        .context("registry changed upload repository")?;
    let decoded = super::http::decode(upload)
        .map_err(|_| anyhow::anyhow!("invalid registry upload session encoding"))?;
    ensure!(
        !decoded.is_empty()
            && upload.len() <= 512
            && !matches!(decoded.as_str(), "." | "..")
            && decoded.bytes().all(uri_segment_byte)
            && upload
                .bytes()
                .all(|byte| uri_segment_byte(byte) || byte == b'%'),
        "invalid registry upload session ID",
    );
    ensure!(query.len() <= 4096, "invalid registry upload query");
    for field in query.split('&').filter(|field| !field.is_empty()) {
        let (key, value) = field.split_once('=').unwrap_or((field, ""));
        let decoded_key = super::http::decode(&key.replace('+', " "))
            .map_err(|_| anyhow::anyhow!("invalid registry upload query key"))?;
        let decoded_value = super::http::decode(value)
            .map_err(|_| anyhow::anyhow!("invalid registry upload query value"))?;
        ensure!(
            !decoded_key.is_empty()
                && !decoded_key.eq_ignore_ascii_case("digest")
                && !decoded_key.chars().any(char::is_control)
                && !decoded_value.chars().any(char::is_control)
                && field
                    .bytes()
                    .all(|byte| uri_segment_byte(byte) || b"%/?".contains(&byte)),
            "invalid registry upload query",
        );
    }
    let complete = if query.is_empty() {
        format!("{path}?digest={digest}")
    } else {
        format!("{location}&digest={digest}")
    };
    Ok((location, complete))
}

fn uri_segment_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@".contains(&byte)
}

pub(super) struct Upload<'a> {
    address: SocketAddr,
    repository: &'a str,
    deadline: Instant,
}

impl<'a> Upload<'a> {
    pub(super) fn new(address: SocketAddr, repository: &'a str, deadline: Instant) -> Self {
        Self {
            address,
            repository,
            deadline,
        }
    }

    pub(super) fn blob(&self, digest: &str, size: u64, file: impl Read) -> anyhow::Result<()> {
        let base = format!("/v2/{}/blobs/", self.repository);
        let kind = "application/octet-stream";
        let head = exchange(
            self.address,
            "HEAD",
            &format!("{base}{digest}"),
            kind,
            0,
            io::empty(),
            self.deadline,
        )?;
        match head.status {
            200 => {
                ensure!(
                    head.digest.as_deref() == Some(digest),
                    "registry existing blob digest differs"
                );
                return Ok(());
            }
            404 => {}
            _ => anyhow::bail!("registry blob inspection failed with HTTP {}", head.status),
        }
        let collection = format!("{base}uploads/");
        let begun = exchange(
            self.address,
            "POST",
            &collection,
            kind,
            0,
            io::empty(),
            self.deadline,
        )?;
        ensure!(begun.status == 202, "registry did not begin a blob upload");
        let (session, complete) = upload_paths(
            self.address,
            &collection,
            begun
                .location
                .as_deref()
                .context("no registry upload location")?,
            digest,
        )?;
        let stored = (|| {
            let reply = exchange(
                self.address,
                "PUT",
                &complete,
                kind,
                size,
                file,
                self.deadline,
            )?;
            ensure!(
                reply.status == 201 && reply.digest.as_deref() == Some(digest),
                "registry did not verify the uploaded blob"
            );
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = stored {
            // A successful PUT can lose its reply, in which case the upload
            // has already disappeared. Never remove the resulting shared blob.
            let abort = exchange(
                self.address,
                "DELETE",
                &session,
                kind,
                0,
                io::empty(),
                Instant::now() + Duration::from_secs(2),
            );
            if !abort.is_ok_and(|reply| matches!(reply.status, 202 | 204 | 404)) {
                return Err(error.context("registry upload cleanup could not be verified"));
            }
            return Err(error);
        }
        Ok(())
    }

    pub(super) fn manifest(
        &self,
        tag: &str,
        digest: &str,
        media_type: &str,
        payload: &[u8],
    ) -> anyhow::Result<()> {
        let url = format!("/v2/{}/manifests/{tag}", self.repository);
        let result = exchange(
            self.address,
            "PUT",
            &url,
            media_type,
            payload.len() as u64,
            payload,
            self.deadline,
        )?;
        ensure!(
            result.status == 201 && result.digest.as_deref() == Some(digest),
            "registry did not verify the published manifest"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_locations_must_remain_at_the_same_registry_and_repository() {
        let address: SocketAddr = "127.0.0.1:41900".parse().unwrap();
        let prefix = "/v2/fixture/app/blobs/uploads/";
        let id = "ea839272-1c30-44e7-a750-4d3e06e12ab3";
        let location = format!("{prefix}{id}?_state=proof%3D");
        let digest = format!("sha256:{}", "b".repeat(64));
        let absolute = format!("http://{address}{location}");
        let (abandon, commit) = upload_paths(address, prefix, &absolute, &digest).unwrap();
        assert_eq!(abandon, location);
        assert_eq!(commit, format!("{location}&digest={digest}"));
        let (abandon, commit) = upload_paths(
            address,
            prefix,
            "opaque.Registry_~42?cursor=first%2Fpart&generation=2",
            &digest,
        )
        .unwrap();
        assert_eq!(
            abandon,
            format!("{prefix}opaque.Registry_~42?cursor=first%2Fpart&generation=2")
        );
        assert_eq!(commit, format!("{abandon}&digest={digest}"));
        for wrong in [
            format!("http://127.0.0.1:41901{location}"),
            format!("{location}&digest=wrong"),
            format!("/v2/fixture/other/blobs/uploads/{id}"),
            format!("{prefix}../{id}"),
            format!("{prefix}%2E%2E"),
            format!("{prefix}opaque%2Fpart"),
            format!("{location}&di%67est=wrong"),
            format!("{location}#fragment"),
        ] {
            assert!(upload_paths(address, prefix, &wrong, &digest).is_err());
        }
    }
}
