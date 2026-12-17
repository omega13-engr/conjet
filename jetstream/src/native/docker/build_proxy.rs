//! Public web egress for the authenticated, private BuildKit worker relay.
use std::io::Write;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{Owner, STOP};
use anyhow::{ensure, Context};
use conjet_launch_service::socket::Stream;
use jetstream::devices::build_egress::public;

struct Request<'a> {
    host: &'a str,
    port: u16,
    path: &'a str,
    method: &'a str,
}

fn parse(line: &str) -> anyhow::Result<Request<'_>> {
    let words: Vec<_> = line.split_ascii_whitespace().collect();
    // Python before 3.12 opens HTTPS tunnels with HTTP/1.0, often without
    // Host. CONNECT takes its destination from the authority in the line.
    ensure!(
        matches!(
            words.as_slice(),
            [_, _, "HTTP/1.1"] | ["CONNECT", _, "HTTP/1.0"]
        ),
        "invalid proxy request"
    );
    let (method, target) = (words[0], words[1]);
    let (authority, path) = if method == "CONNECT" {
        (target, "")
    } else {
        ensure!(
            matches!(method, "GET" | "HEAD"),
            "unsupported web proxy method"
        );
        let target = target
            .strip_prefix("http://")
            .context("expected absolute HTTP URL")?;
        target
            .split_once('/')
            .map_or((target, "/"), |(host, _)| (host, &target[host.len()..]))
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>()?),
        None => (authority, 80),
    };
    ensure!(
        !host.is_empty()
            && host.len() <= 253
            && host.split('.').all(|label| !label.is_empty()
                && label.len() <= 63
                && label.as_bytes()[0].is_ascii_alphanumeric()
                && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')),
        "invalid proxy hostname"
    );
    ensure!(
        (method == "CONNECT" && port == 443) || (method != "CONNECT" && port == 80),
        "unsupported web proxy port"
    );
    ensure!(!path.contains('#'), "invalid HTTP request path");
    Ok(Request {
        host,
        port,
        path,
        method,
    })
}

type Headers<'a> = Vec<(&'a str, &'a str)>;

fn headers(header: &str) -> anyhow::Result<Headers<'_>> {
    let mut fields = Vec::new();
    for line in header.split("\r\n").skip(1).filter(|s| !s.is_empty()) {
        let (name, value) = line.split_once(':').context("invalid proxy header")?;
        ensure!(
            !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && value.bytes().all(|b| b == b'\t' || (b >= 32 && b != 127)),
            "invalid proxy header characters"
        );
        ensure!(
            !name.eq_ignore_ascii_case("transfer-encoding")
                && (!name.eq_ignore_ascii_case("content-length") || value.trim() == "0"),
            "proxy request bodies are unsupported"
        );
        fields.push((name, value));
    }
    // Honor named hop-by-hop fields without forwarding proxy credentials.
    let hops: Vec<_> = fields
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, value)| value.split(',').map(str::trim))
        .collect();
    Ok(fields
        .iter()
        .copied()
        .filter(|(name, _)| {
            ![
                "host",
                "connection",
                "proxy-connection",
                "proxy-authorization",
                "keep-alive",
                "upgrade",
                "te",
                "trailer",
                "content-length",
            ]
            .iter()
            .chain(hops.iter())
            .any(|n| name.eq_ignore_ascii_case(n))
        })
        .collect())
}

fn connect(request: &Request<'_>) -> anyhow::Result<TcpStream> {
    let addresses: Vec<_> = (request.host, request.port)
        .to_socket_addrs()?
        .take(16)
        .collect();
    ensure!(
        !addresses.is_empty() && addresses.iter().all(|a| public(a.ip())),
        "proxy destination is not public"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut connected = None;
    for address in addresses {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Ok(socket) = TcpStream::connect_timeout(
            &SocketAddr::new(address.ip(), request.port),
            remaining.min(Duration::from_secs(3)),
        ) {
            connected = Some(socket);
            break;
        }
    }
    let remote = connected.context("public web connection failed")?;
    remote.set_write_timeout(Some(Duration::from_secs(10)))?;
    remote.set_nodelay(true)?;
    Ok(remote)
}

fn parse_request<'a>(
    stream: &mut impl Write,
    header: &'a str,
) -> anyhow::Result<(Request<'a>, Headers<'a>)> {
    let line = header.split("\r\n").next().unwrap_or_default();
    let result = parse(line).and_then(|request| Ok((request, headers(header)?)));
    if result.is_err() {
        stream.write_all(
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
    }
    result
}

fn upstream(
    stream: &mut impl Write,
    result: anyhow::Result<TcpStream>,
) -> anyhow::Result<TcpStream> {
    if result.is_err() {
        stream.write_all(
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
    }
    result
}

pub(super) fn serve(
    owner: &Owner,
    stream: &mut Stream,
    header: &str,
    prefix: &[u8],
) -> anyhow::Result<()> {
    let (request, fields) = parse_request(stream, header)?;
    let mut remote = upstream(stream, connect(&request))?;
    if request.method == "CONNECT" {
        stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        remote.write_all(prefix)?;
    } else {
        // Avoid sending a separate TCP segment for each small header field.
        let mut head = Vec::with_capacity(header.len() + 32);
        write!(
            head,
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            request.method, request.path, request.host
        )?;
        for (name, value) in fields {
            write!(head, "{name}:{value}\r\n")?;
        }
        head.extend_from_slice(b"\r\n");
        remote.write_all(&head)?;
    }
    conjet_launch_service::relay::pump(stream, &remote, Duration::from_secs(30), || {
        STOP.load(Ordering::Acquire) || !owner.has_build_registry_worker()
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_connect_tunnels_use_the_request_authority_with_or_without_host() {
        for header in [
            "CONNECT pypi.org:443 HTTP/1.0\r\n\r\n",
            "CONNECT pypi.org:443 HTTP/1.1\r\nHost: pypi.org:443\r\n\r\n",
        ] {
            let mut reply = Vec::new();
            let (request, fields) = parse_request(&mut reply, header).unwrap();
            assert_eq!(request.host, "pypi.org");
            assert_eq!(request.port, 443);
            assert!(fields.is_empty());
            assert!(reply.is_empty());
        }
    }

    #[test]
    fn invalid_proxy_requests_receive_a_response_before_disconnect() {
        for header in [
            "GET http://example.org/ HTTP/1.0\r\n\r\n",
            "CONNECT example.org:443 HTTP/2.0\r\n\r\n",
            "CONNECT example.org:80 HTTP/1.0\r\n\r\n",
            "CONNECT example.org:443 HTTP/1.0\r\nContent-Length: 1\r\n\r\n",
        ] {
            let mut reply = Vec::new();
            assert!(parse_request(&mut reply, header).is_err());
            assert_eq!(
                reply,
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    }

    #[test]
    fn failed_upstream_connection_sends_http_error_before_close() {
        let mut reply = Vec::new();
        assert!(upstream(&mut reply, Err(anyhow::anyhow!("offline"))).is_err());
        assert_eq!(
            reply,
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn accepts_web_downloads_but_rejects_ambiguous_destinations() {
        assert_eq!(
            parse("CONNECT registry.npmjs.org:443 HTTP/1.1")
                .unwrap()
                .port,
            443
        );
        assert_eq!(
            parse("GET http://deb.debian.org/debian/ HTTP/1.1")
                .unwrap()
                .path,
            "/debian/"
        );
        for request in [
            "CONNECT localhost:22 HTTP/1.1",
            "GET http://a@b/ HTTP/1.1",
            "GET http://a:443/ HTTP/1.1",
            "POST http://a/ HTTP/1.1",
            "CONNECT [::1]:443 HTTP/1.1",
            "CONNECT x:443/ HTTP/1.1",
        ] {
            assert!(parse(request).is_err(), "{request}");
        }
    }
    #[test]
    fn validates_headers_before_connecting_and_strips_hop_fields() {
        assert!(headers("GET http://x/ HTTP/1.1\r\nX: a\nb\r\n\r\n").is_err());
        assert!(headers("GET http://x/ HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n").is_err());
        assert!(headers("CONNECT x:443 HTTP/1.1\r\nContent-Length: 2\r\n\r\n").is_err());
        let fields = headers("GET http://x/ HTTP/1.1\r\nConnection: X-Private\r\nX-Private: hidden\r\nProxy-Authorization: hidden\r\nAccept: */*\r\n\r\n").unwrap();
        assert_eq!(fields, vec![("Accept", " */*")]);
    }
    #[test]
    fn cannot_proxy_to_host_private_or_special_networks() {
        for address in [
            "0.0.0.0",
            "10.0.0.1",
            "127.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "2001::1",
        ] {
            assert!(!public(address.parse().unwrap()), "{address}");
        }
        assert!(public("1.1.1.1".parse().unwrap()));
        assert!(public("2606:4700::1111".parse().unwrap()));
    }
}
