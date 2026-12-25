use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{Value, json};

use super::{Item, Owner, Rejected, BACKEND, PLATFORM};

// Docker CLI gates platform-specific inspect on the negotiated API version.
const API_VERSION: &str = "1.49";
const MAX_HEADERS: usize = 16384;
const MAX_BODY: usize = 16384;
const MAX_REJECTED_UPLOAD_BODY: usize = 256 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(3);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const IDLE_TIMEOUT: Duration = Duration::from_secs(38);
const ARCHIVE_READ_TIMEOUT: Duration = Duration::from_secs(60);

struct Request {
    method: String,
    path: String,
    route_start: usize,
    query: BTreeMap<String, String>,
    raw_query: String,
    create_options: BTreeMap<String, Vec<String>>,
    image_names: Vec<String>,
    image_platforms: Vec<super::archive::Platform>,
    body: Vec<u8>,
    archive: Option<File>,
    close: bool,
    tcp_upgrade: bool,
    buildkit_upgrade: Option<super::buildkit_hijack::Upgrade>,
    websocket_accept: Option<String>,
    registry_auth: Option<super::registry_auth::Credentials>,
}

impl Request {
    fn route(&self) -> &str {
        &self.path[self.route_start..]
    }
}

type Result<T> = std::result::Result<T, Rejected>;

pub(super) fn decode(value: &str) -> Result<String> {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let Some((byte, tail)) = rest.split_first() {
        rest = tail;
        if *byte == b'%' {
            let hex = rest
                .get(..2)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .ok_or_else(|| Rejected::bad("invalid URL percent escape"))?;
            bytes.push(hex);
            rest = &rest[2..];
        } else {
            bytes.push(*byte);
        }
    }
    String::from_utf8(bytes).map_err(|_| Rejected::bad("invalid URL encoding"))
}

fn image_reference(path: &str, suffix: &str) -> Result<String> {
    let name = path
        .strip_prefix("/images/")
        .and_then(|path| path.strip_suffix(suffix))
        .filter(|name| !name.is_empty())
        .ok_or_else(|| Rejected::bad("missing Docker image reference"))?;
    decode(name)
}

// Darwin rejects SO_RCVTIMEO and SO_SNDTIMEO after a peer closes, even
// when a complete request is queued. Drain only bytes already available.
fn handle_timeout_error(stream: &UnixStream, error: io::Error) -> io::Result<()> {
    if cfg!(target_os = "macos")
        && error.raw_os_error() == Some(libc::EINVAL)
        && client_disconnected(stream)
    {
        return stream.set_nonblocking(true);
    }
    Err(error)
}

fn line(
    reader: &mut BufReader<UnixStream>,
    left: &mut usize,
    deadline: Instant,
    accept_bare_lf: bool,
) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Rejected(408, "Docker request deadline elapsed".into()));
        }
        reader
            .get_ref()
            .set_read_timeout(Some(remaining))
            .or_else(|error| handle_timeout_error(reader.get_ref(), error))
            .map_err(|_| Rejected::internal("cannot set read deadline"))?;
        let available = reader
            .fill_buf()
            .map_err(|_| Rejected(408, "Docker request was interrupted".into()))?;
        if available.is_empty() && bytes.is_empty() {
            return Ok(None);
        }
        let consumed = available.iter().position(|byte| *byte == b'\n');
        let count = consumed.map_or(available.len(), |index| index + 1);
        if count == 0 || count > *left {
            return Err(Rejected::bad("incomplete or oversized request header"));
        }
        bytes.extend_from_slice(&available[..count]);
        reader.consume(count);
        *left -= count;
        if consumed.is_some() {
            let bytes = bytes
                .strip_suffix(b"\r\n")
                .or_else(|| bytes.strip_suffix(b"\n").filter(|_| accept_bare_lf))
                .ok_or_else(|| Rejected::bad("malformed HTTP line"))?;
            return String::from_utf8(bytes.to_vec())
                .map(Some)
                .map_err(|_| Rejected::bad("invalid HTTP header encoding"));
        }
    }
}

fn copy_body(
    reader: &mut BufReader<UnixStream>,
    writer: &mut impl Write,
    mut count: usize,
    deadline: Instant,
) -> Result<()> {
    if count == 0 {
        return Ok(());
    }
    let mut buffer = [0; 32768];
    while count != 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Rejected(408, "Docker request deadline elapsed".into()));
        }
        reader
            .get_ref()
            .set_read_timeout(Some(remaining))
            .or_else(|error| handle_timeout_error(reader.get_ref(), error))
            .map_err(|_| Rejected::internal("cannot set read deadline"))?;
        let next = count.min(buffer.len());
        let read = reader.read(&mut buffer[..next]).map_err(|error| {
            if matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) {
                Rejected(408, "Docker request deadline elapsed".into())
            } else {
                Rejected::bad("incomplete Docker request body")
            }
        })?;
        if read == 0 {
            return Err(Rejected::bad("incomplete Docker request body"));
        }
        writer
            .write_all(&buffer[..read])
            .map_err(|_| Rejected::internal("cannot write Docker request body"))?;
        count -= read;
    }
    Ok(())
}

#[cfg(test)]
mod framing_tests {
    use super::*;

    #[test]
    fn next_exit_skips_a_prior_result_but_keeps_a_subscribed_run() {
        let mut state = super::super::Lifecycle::default();
        let first = subscription_generation(&state, true).unwrap();
        assert!(!wait_ready(&state, "next-exit", first));
        assert!(wait_ready(&state, "not-running", first));
        state.started = true;
        state.terminal = Some(Arc::new(super::super::Terminal {
            code: 7,
            stdout: Vec::new(),
            stderr: Vec::new(),
            witness: Value::Null,
            delivery_error: None,
        }));
        let next = subscription_generation(&state, true).unwrap();
        assert_eq!(next, first + 1);
        assert_eq!(subscription_generation(&state, false).unwrap(), first);
        assert!(wait_ready(&state, "not-running", first));
        assert!(!wait_ready(&state, "next-exit", next));
        let previous = state.terminal.take().unwrap();
        state.previous.push_back((first, previous));
        state.generation = next;
        assert!(wait_ready(&state, "next-exit", first));
        assert_eq!(state.terminal_for(first).unwrap().code, 7);
        assert_eq!(wait_result(&state, "next-exit", first).unwrap(), 7);
        assert!(!wait_ready(&state, "next-exit", next));
        state.error = Some("guest cleanup failed".into());
        assert!(wait_ready(&state, "next-exit", next));
        assert!(wait_result(&state, "next-exit", next).is_err());
        assert_eq!(wait_result(&state, "next-exit", first).unwrap(), 7);
        state.error = None;
        state.removed = true;
        assert!(wait_ready(&state, "next-exit", next));
        assert!(matches!(
            wait_result(&state, "next-exit", next + 1),
            Err(Rejected(404, _))
        ));
    }

    #[test]
    fn live_attachment_before_restart_waits_for_exactly_the_next_run() {
        let mut state = super::super::Lifecycle::default();
        assert_eq!(attach_position(&state, true, false).unwrap(), (0, [0, 0]));
        state.started = true;
        state.generation = 3;
        state.live = [b"old".to_vec(), Vec::new()];
        assert_eq!(attach_position(&state, true, false).unwrap(), (3, [3, 0]));
        state.terminal = Some(Arc::new(super::super::Terminal {
            code: 0,
            stdout: b"finished".to_vec(),
            stderr: Vec::new(),
            witness: Value::Null,
            delivery_error: None,
        }));
        assert_eq!(attach_position(&state, true, false).unwrap(), (4, [0, 0]));
        assert_eq!(attach_position(&state, true, true).unwrap(), (3, [0, 0]));
        assert_eq!(attach_position(&state, false, false).unwrap(), (3, [8, 0]));
        state.generation = u64::MAX;
        assert!(attach_position(&state, true, false).is_err());
    }

    #[test]
    fn tail_counts_retained_lines_and_preserves_a_partial_last_line() {
        let streams = [&b"one\ntwo\n"[..], &b"warning\nlast"[..]];
        assert_eq!(tail_offsets(streams, [true, true], 0), [8, 12]);
        assert_eq!(tail_offsets(streams, [true, true], 1), [8, 8]);
        assert_eq!(tail_offsets(streams, [true, true], 3), [4, 0]);
        assert_eq!(tail_offsets(streams, [true, false], 1), [4, 0]);
        assert_eq!(
            tail_offsets([&b"one\n\n"[..], &[]], [true, true], 1),
            [4, 0]
        );
    }

    #[test]
    fn owned_registry_push_accepts_empty_sdk_auth_and_rejects_credentials() {
        assert!(anonymous_registry_auth("e30="));
        assert!(anonymous_registry_auth("e30"));
        assert!(anonymous_registry_auth("eyJ1c2VybmFtZSI6bnVsbH0"));
        assert!(!anonymous_registry_auth("e30é"));
        assert!(!anonymous_registry_auth("eyJ1c2VybmFtZSI6ImZpeHR1cmUifQ"));
    }

    #[test]
    fn log_chunks_keep_http_and_docker_framing_separate() {
        let mut wire = Vec::new();
        send_log_chunk(&mut wire, false, 2, b"err\n").unwrap();
        send_log_chunk(&mut wire, true, 1, b"raw\n").unwrap();
        assert_eq!(wire, b"c\r\n\x02\0\0\0\0\0\0\x04err\n\r\n4\r\nraw\n\r\n");
    }

    #[test]
    fn closed_peer_preserves_a_queued_request_but_not_a_truncated_body() {
        for (body, complete) in [("{}", true), ("{", false)] {
            let (mut client, server) = UnixStream::pair().unwrap();
            write!(
                client,
                "POST /v1.44/containers/demo/start HTTP/1.1\r\nContent-Length: 2\r\n\r\n{body}"
            )
            .unwrap();
            drop(client);
            server
                .set_write_timeout(Some(WRITE_TIMEOUT))
                .or_else(|error| handle_timeout_error(&server, error))
                .unwrap();
            let result = parse(&mut BufReader::new(server), None);
            if complete {
                assert_eq!(result.unwrap().unwrap().body, b"{}");
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn disconnected_stream_releases_darwin_slot_but_half_close_preserves_output() {
        let (client, server) = UnixStream::pair().unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        assert!(!client_disconnected(&server));
        drop(client);
        assert!(client_disconnected(&server));
    }

    fn request(bytes: &[u8]) -> (BufReader<UnixStream>, UnixStream) {
        let (mut client, server) = UnixStream::pair().unwrap();
        client.write_all(bytes).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        (BufReader::new(server), client)
    }

    #[test]
    fn negotiated_api_parses_platform_selectors_and_preserves_legacy_requests() {
        let platform = "platform=%7B%22os%22%3A%22linux%22%2C%22architecture%22%3A%22amd64%22%7D";
        for (version, suffix, recognized) in [
            ("1.44", "json", false),
            ("1.48", "history", true),
            ("1.48", "get", true),
            (API_VERSION, "json", true),
            (API_VERSION, "history", true),
            ("1.57", "json", true),
        ] {
            let bytes = format!("GET /v{version}/images/web/{suffix}?{platform} HTTP/1.1\r\n\r\n");
            let (mut reader, _client) = request(bytes.as_bytes());
            let parsed = parse(&mut reader, None).unwrap().unwrap();
            assert_eq!(parsed.image_platforms.len(), usize::from(recognized));
            if recognized {
                assert_eq!(parsed.image_platforms[0].to_string(), "linux/amd64");
            }
        }
    }

    #[test]
    fn newer_api_routes_are_scoped_before_parsing_bodies_or_upgrades() {
        let (mut reader, _client) =
            request(b"POST /v1.57/volumes/create HTTP/1.1\r\nContent-Length: 2\r\n\r\n{}");
        let parsed = parse(&mut reader, None).unwrap().unwrap();
        assert_eq!(parsed.path, "/v1.57/volumes/create");
        assert_eq!(parsed.route(), "/volumes/create");
        assert_eq!(parsed.body, b"{}");

        let (mut reader, _client) = request(b"GET /v1.57/images/json?manifests=1 HTTP/1.1\r\n\r\n");
        let parsed = parse(&mut reader, None).unwrap().unwrap();
        assert_eq!(parsed.route(), "/images/json");
        assert_eq!(parsed.query["manifests"], "1");

        for start in [
            "POST /v1.57/session",
            "PUT /v1.57/volumes/local",
            "POST /v1.57/images/json",
            "GET /v1.57/containers/json",
            "GET /v1.999/volumes",
        ] {
            let (mut reader, _client) = request(format!("{start} HTTP/1.1\r\n").as_bytes());
            assert!(
                matches!(parse(&mut reader, None), Err(Rejected(400, _))),
                "{start}"
            );
        }

        let (mut reader, _client) =
            request(b"POST /v1.44/v1.44/session HTTP/1.1\r\nContent-Length: 0\r\n\r\n");
        let parsed = parse(&mut reader, None).unwrap().unwrap();
        assert_eq!(parsed.route(), "/v1.44/session");
        assert!(parsed.buildkit_upgrade.is_none());
    }

    #[test]
    fn buildkit_hijack_accepts_only_a_bodyless_h2c_upgrade() {
        let (mut reader, _client) = request(
            b"POST /v1.44/session HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nContent-Length: 0\r\n\r\nPRI * HTTP/2.0",
        );
        assert!(
            parse(&mut reader, None)
                .unwrap()
                .unwrap()
                .buildkit_upgrade
                .is_some()
        );
        let mut frame = String::new();
        reader.read_to_string(&mut frame).unwrap();
        assert_eq!(frame, "PRI * HTTP/2.0");

        for invalid in [
            "POST /grpc HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n",
            "POST /grpc HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nContent-Length: 1\r\n\r\nx",
            "POST /grpc HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "POST /grpc? HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: h2c\r\n\r\n",
            "POST /grpc HTTP/1.1\r\nConnection: close, Upgrade\r\nUpgrade: h2c\r\n\r\n",
            "POST /grpc HTTP/1.1\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nUpgrade: h2c\r\n\r\n",
        ] {
            let (mut reader, _client) = request(invalid.as_bytes());
            assert!(
                matches!(parse(&mut reader, None), Err(Rejected(400, _))),
                "{invalid}"
            );
        }
    }

    #[test]
    fn dockerode_create_query_requires_matching_body() {
        let (mut reader, _client) = request(b"POST /containers/create?name=owned&Cmd=%2Fbin%2Fecho&Cmd=ok&HostConfig=%7B%7D HTTP/1.1\r\n\r\n");
        let scope = parse(&mut reader, None).unwrap().unwrap();
        assert_eq!(scope.query["name"], "owned");
        let body = json!({"Cmd":["/bin/echo", "ok"], "HostConfig":{}});
        assert!(verify_create_options(&body, &scope.create_options).is_ok());
        let wrong = json!({"Cmd":["ok", "/bin/echo"], "HostConfig":{}});
        assert!(verify_create_options(&wrong, &scope.create_options).is_err());

        let (mut reader, _client) =
            request(b"POST /containers/create?name=a&name=b HTTP/1.1\r\n\r\n");
        assert!(matches!(parse(&mut reader, None),
            Err(Rejected(400, message)) if message == "duplicate query option"));
    }

    #[test]
    fn sdk_header_line_endings_and_container_removal_booleans() {
        let (mut reader, _client) = request(
            b"GET /v1.44/_ping HTTP/1.1\r\nUser-Agent: Docker.DotNet\r\nHost: d.sock:80\nConnection: close\n\r\n",
        );
        let ping = parse(&mut reader, None).unwrap().unwrap();
        assert_eq!(ping.path, "/v1.44/_ping");
        assert!(ping.close);
        for (term, want) in [
            ("False", false),
            ("True", true),
            ("TRUE", true),
            ("0", false),
        ] {
            assert_eq!(parse_boolean(Some(&term.into())).unwrap(), want);
        }
        assert!(parse_boolean(Some(&"no".into())).is_err());
        let (mut reader, _client) = request(
            b"POST /volumes/create HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\n{}\r\n0\r\n\r\n",
        );
        assert!(matches!(parse(&mut reader, None), Err(Rejected(400, _))));
    }

    #[test]
    fn invalid_image_load_platform_consumes_a_small_sent_body() {
        let (mut reader, _client) = request(b"POST /v1.57/images/load?platform=%5B%5D HTTP/1.1\r\nContent-Length: 4\r\n\r\nbodyGET /_ping HTTP/1.1\r\n\r\n");
        assert!(
            matches!(parse(&mut reader, None), Err(Rejected(400, message))
            if message.contains("OCI image platform object"))
        );
        assert_eq!(parse(&mut reader, None).unwrap().unwrap().path, "/_ping");
    }

    #[test]
    fn invalid_image_load_platform_rejects_before_waiting_for_large_or_expected_body() {
        for headers in [
            format!("Content-Length: {}", MAX_REJECTED_UPLOAD_BODY + 1),
            "Content-Length: 4\r\nExpect: 100-continue".into(),
            "Transfer-Encoding: chunked".into(),
        ] {
            let bytes =
                format!("POST /v1.57/images/load?platform=%7Bbad HTTP/1.1\r\n{headers}\r\n\r\n");
            let (mut reader, _client) = request(bytes.as_bytes());
            let Rejected(status, message) = parse(&mut reader, None)
                .err()
                .expect("invalid image load must be rejected");
            assert_eq!(
                (status, message.as_str()),
                (400, "invalid JSON OCI image platform"),
                "{headers}"
            );
        }
    }

    #[test]
    fn archive_chunked_body_leaves_next_request_intact() {
        let scratch = tempfile::tempdir().unwrap();
        let (mut reader, _client) = request(b"POST /v1.44/images/load HTTP/1.1\r\nTransfer-Encoding: chunked\r\nTrailer: X-Archive\r\n\r\n3\r\nabc\r\n1\r\nd\r\n0\r\nX-Archive: complete\r\n\r\nGET /_ping HTTP/1.1\r\n\r\n");
        let loaded = parse(&mut reader, Some(scratch.path())).unwrap().unwrap();
        let mut body = String::new();
        loaded.archive.unwrap().read_to_string(&mut body).unwrap();
        assert_eq!(body, "abcd");
        assert_eq!(parse(&mut reader, None).unwrap().unwrap().path, "/_ping");
    }

    #[test]
    fn archive_framing_rejects_ambiguity_truncation_and_unbounded_chunks() {
        let scratch = tempfile::tempdir().unwrap();
        let oversized_chunk = format!(
            "Transfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            super::super::archive::LIMIT + 1
        );
        for (headers_and_body, status) in [
            (
                &b"Content-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"[..],
                400,
            ),
            (&b"Transfer-Encoding: chunked\r\n\r\n4\r\nab"[..], 400),
            (oversized_chunk.as_bytes(), 413),
            (
                &b"Transfer-Encoding: chunked\r\n\r\n0\r\nMalformed-Trailer\r\n\r\n"[..],
                400,
            ),
        ] {
            let mut bytes = b"POST /images/load HTTP/1.1\r\n".to_vec();
            bytes.extend(headers_and_body);
            let (mut reader, _client) = request(&bytes);
            assert!(
                matches!(parse(&mut reader, Some(scratch.path())), Err(Rejected(code, _)) if code == status)
            );
        }
    }

    #[test]
    fn chunked_json_respects_body_limit_and_preserves_the_next_request() {
        let (mut reader, _client) = request(b"POST /v1.44/volumes/create HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\nX-Fixture: complete\r\n\r\nGET /_ping HTTP/1.1\r\n\r\n");
        let created = parse(&mut reader, None).unwrap().unwrap();
        assert_eq!(created.body, b"{}");
        assert!(created.archive.is_none());
        assert_eq!(parse(&mut reader, None).unwrap().unwrap().path, "/_ping");

        let oversized = format!(
            "POST /volumes/create HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n",
            MAX_BODY + 1
        );
        let (mut reader, _client) = request(oversized.as_bytes());
        assert!(matches!(parse(&mut reader, None), Err(Rejected(413, _))));
    }
}

fn header_field(header: &str) -> Result<(&str, &str)> {
    let (key, value) = header
        .split_once(':')
        .ok_or_else(|| Rejected::bad("malformed HTTP header"))?;
    if key.is_empty()
        || !key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^`_|~".contains(&byte))
        || !value
            .bytes()
            .all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte))
    {
        return Err(Rejected::bad("malformed HTTP header"));
    }
    Ok((key, value.trim()))
}

fn read_trailers(reader: &mut BufReader<UnixStream>, deadline: Instant) -> Result<()> {
    let mut budget = MAX_HEADERS;
    loop {
        let trailer = line(reader, &mut budget, deadline, false)?
            .ok_or_else(|| Rejected::bad("incomplete HTTP trailers"))?;
        if trailer.is_empty() {
            return Ok(());
        }
        let (name, _) = header_field(&trailer)?;
        if [
            "content-length",
            "transfer-encoding",
            "connection",
            "host",
            "expect",
            "upgrade",
        ]
        .iter()
        .any(|field| name.eq_ignore_ascii_case(field))
        {
            return Err(Rejected::bad("invalid HTTP trailer field"));
        }
    }
}

fn copy_chunks(
    reader: &mut BufReader<UnixStream>,
    writer: &mut impl Write,
    deadline: Instant,
    mut budget: usize,
) -> Result<()> {
    // Bound framing overhead independently of the decoded body.
    let mut framing = 1024 * 1024;
    loop {
        let size = line(reader, &mut framing, deadline, false)?
            .ok_or_else(|| Rejected::bad("missing Docker body chunk"))?;
        if size.is_empty() || size.len() > 16 || !size.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Rejected::bad("invalid Docker body chunk size"));
        }
        let count = usize::from_str_radix(&size, 16)
            .map_err(|_| Rejected::bad("invalid Docker body chunk size"))?;
        if count > budget {
            return Err(Rejected(
                413,
                "Docker request body exceeds its bound".into(),
            ));
        }
        if count == 0 {
            return read_trailers(reader, deadline);
        }
        copy_body(reader, writer, count, deadline)?;
        budget -= count;
        if line(reader, &mut framing, deadline, false)?.as_deref() != Some("") {
            return Err(Rejected::bad("invalid Docker body chunk terminator"));
        }
    }
}

fn anonymous_registry_auth(encoded: &str) -> bool {
    let bytes = base64::engine::general_purpose::URL_SAFE
        .decode(encoded)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded));
    bytes
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .as_ref()
        .and_then(Value::as_object)
        .is_some_and(|fields| fields.values().all(|value| value.is_null() || value == ""))
}

fn route_start(method: &str, path: &str) -> Result<usize> {
    let Some((version, _)) = path[1..].split_once('/') else {
        return Ok(0);
    };
    if !version.strip_prefix('v').is_some_and(|number| {
        number
            .bytes()
            .all(|byte| byte == b'.' || byte.is_ascii_digit())
    }) {
        return Ok(0);
    }
    let offset = 1 + version.len();
    match version {
        "v1.44" | "v1.45" | "v1.46" | "v1.47" | "v1.48" | "v1.49" => Ok(offset),
        "v1.57" if supports_v157(method, &path[offset..]) => Ok(offset),
        "v1.57" => Err(Rejected::bad("Docker API 1.57 operation is not supported")),
        _ => Err(Rejected::bad(format!(
            "this native endpoint negotiates Docker API {API_VERSION}",
        ))),
    }
}

fn image_platform_route(method: &str, path: &str) -> bool {
    match (method, path) {
        ("POST", "/images/load") | ("GET", "/images/get") => true,
        ("DELETE", path) => path
            .strip_prefix("/images/")
            .is_some_and(|name| !name.is_empty()),
        ("GET", path) => path.strip_prefix("/images/").is_some_and(|name| {
            ["/get", "/history", "/json"].iter().any(|suffix| {
                name.strip_suffix(suffix)
                    .is_some_and(|image| !image.is_empty())
            })
        }),
        _ => false,
    }
}

fn supports_v157(method: &str, path: &str) -> bool {
    if image_platform_route(method, path) {
        return true;
    }
    match (method, path) {
        ("GET", "/volumes" | "/images/json") | ("POST", "/volumes/create" | "/volumes/prune") => {
            true
        }
        ("GET" | "DELETE", _) => path
            .strip_prefix("/volumes/")
            .is_some_and(|name| !name.is_empty() && !name.contains('/')),
        _ => false,
    }
}

fn parse(
    reader: &mut BufReader<UnixStream>,
    archive_root: Option<&Path>,
) -> Result<Option<Request>> {
    let mut left = MAX_HEADERS;
    let deadline = Instant::now() + READ_TIMEOUT;
    let Some(first) = line(reader, &mut left, deadline, true)? else {
        return Ok(None);
    };
    let mut fields = first.split(' ');
    let (Some(method), Some(target), Some("HTTP/1.1"), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return Err(Rejected::bad("expected an HTTP/1.1 request"));
    };
    if !target.starts_with('/')
        || target.contains('#')
        || !target.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(Rejected::bad("expected an origin-form request target"));
    }
    let (path, raw_query) = target.split_once('?').unwrap_or((target, ""));
    let route_start = route_start(method, path)?;
    let route = &path[route_start..];
    let load = method == "POST" && route == "/images/load";
    let build = method == "POST" && route == "/build";
    let copy = method == "PUT"
        && route
            .strip_prefix("/containers/")
            .and_then(|route| route.strip_suffix("/archive"))
            .is_some_and(super::request::name);
    let push = method == "POST"
        && route
            .strip_prefix("/images/")
            .is_some_and(|path| path.ends_with("/push"));
    let pull = method == "POST" && route == "/images/create";
    let inspect_distribution = method == "GET"
        && route
            .strip_prefix("/distribution/")
            .is_some_and(|path| path.ends_with("/json"));
    let spooled = load || copy || build;
    let accepts_body = matches!(method, "POST" | "PUT");
    let body_limit = if load {
        super::archive::LIMIT
    } else if copy {
        super::workload_copy::UPLOAD_LIMIT
    } else if build {
        super::build_api::CONTEXT_LIMIT
    } else if method == "PUT" && super::swarm::task_files(route).is_some() {
        32 * 1024
    } else {
        MAX_BODY
    };
    let mut size = None;
    let mut chunked = false;
    let mut expect = false;
    let mut close = false;
    let mut connection_upgrade = false;
    let mut tcp_upgrade = false;
    let mut websocket_upgrade = false;
    let mut buildkit_upgrade = super::buildkit_hijack::Endpoint::parse(method, route)
        .map(super::buildkit_hijack::Upgrade::new);
    let mut websocket_key = None;
    let mut websocket_version = None;
    let mut push_auth = false;
    let mut registry_auth = None;
    let websocket_route = method == "GET"
        && route
            .strip_prefix("/containers/")
            .is_some_and(|path| path.ends_with("/attach/ws"));
    loop {
        let header = line(reader, &mut left, deadline, true)?
            .ok_or_else(|| Rejected::bad("incomplete HTTP headers"))?;
        if header.is_empty() {
            break;
        }
        let (key, value) = header_field(&header)?;
        if let Some(upgrade) = &mut buildkit_upgrade {
            upgrade.append(key, value)?;
        }
        if push && key.eq_ignore_ascii_case("x-registry-auth") {
            if push_auth || !anonymous_registry_auth(value) {
                return Err(Rejected::bad(
                    "native registry push requires an anonymous auth configuration",
                ));
            }
            push_auth = true;
        }
        if (pull || inspect_distribution) && key.eq_ignore_ascii_case("x-registry-auth") {
            if registry_auth.is_some() {
                return Err(Rejected::bad(
                    "duplicate Docker registry authentication header",
                ));
            }
            registry_auth = Some(
                super::registry_auth::Credentials::decode(value)
                    .map_err(|error| Rejected::bad(error.to_string()))?,
            );
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            if !accepts_body || chunked || !value.eq_ignore_ascii_case("chunked") {
                return Err(Rejected::bad("unsupported Docker request body framing"));
            }
            chunked = true;
        }
        if key.eq_ignore_ascii_case("expect") {
            if !accepts_body || expect || !value.eq_ignore_ascii_case("100-continue") {
                return Err(Rejected::bad("unsupported Docker request expectation"));
            }
            expect = true;
        }
        if key.eq_ignore_ascii_case("content-length") {
            if size.is_some()
                || value.is_empty()
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(Rejected::bad("invalid content length"));
            }
            size = value
                .parse::<usize>()
                .ok()
                .filter(|bytes| *bytes <= body_limit);
            if size.is_none() {
                return Err(Rejected(
                    413,
                    "Docker request body exceeds its bound".into(),
                ));
            }
        }
        if key.eq_ignore_ascii_case("connection") {
            close |= value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("close"));
            connection_upgrade |= value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"));
        }
        if key.eq_ignore_ascii_case("upgrade") {
            tcp_upgrade |= value.eq_ignore_ascii_case("tcp");
            websocket_upgrade |= value.eq_ignore_ascii_case("websocket");
        }
        if websocket_route {
            if key.eq_ignore_ascii_case("sec-websocket-key")
                && websocket_key.replace(value.to_owned()).is_some()
            {
                return Err(Rejected::bad("duplicate WebSocket key"));
            }
            if key.eq_ignore_ascii_case("sec-websocket-version")
                && websocket_version.replace(value.to_owned()).is_some()
            {
                return Err(Rejected::bad("duplicate WebSocket version"));
            }
        }
    }
    if let Some(upgrade) = &buildkit_upgrade {
        upgrade.validate(
            connection_upgrade,
            close,
            size,
            target.contains('?') || chunked || expect,
        )?;
    }
    let websocket_accept = if websocket_route {
        if !connection_upgrade
            || !websocket_upgrade
            || tcp_upgrade
            || size.is_some_and(|size| size != 0)
        {
            return Err(Rejected::bad("expected WebSocket attach upgrade"));
        }
        Some(super::websocket::accept(
            websocket_key.as_deref().unwrap_or(""),
            websocket_version.as_deref().unwrap_or(""),
        )?)
    } else {
        None
    };
    let mut query = BTreeMap::new();
    let mut image_names = Vec::new();
    let mut image_platforms = Vec::new();
    let collect_platforms = match &path[..route_start] {
        "/v1.57" => image_platform_route(method, route),
        "/v1.49" => method != "DELETE" && image_platform_route(method, route),
        "/v1.48" => {
            method != "DELETE" && !route.ends_with("/json") && image_platform_route(method, route)
        }
        _ => false,
    };
    let platform_parameter = if method == "DELETE" {
        "platforms"
    } else {
        "platform"
    };
    let history = route.ends_with("/history");
    let mut history_platform_seen = false;
    let save = method == "GET" && route == "/images/get";
    let mut create_options = BTreeMap::<String, Vec<String>>::new();
    let create = (method == "POST").then_some(route);
    for pair in raw_query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode(key)?;
        let value = decode(&value.replace('+', " "))?;
        let duplicated = create == Some("/networks/create")
            || (create == Some("/commit") && key == "changes")
            || (create == Some("/containers/create")
                && !matches!(key.as_str(), "name" | "platform"));
        if save && matches!(key.as_str(), "names" | "names[]") {
            if value.is_empty() || image_names.len() >= super::archive::MAX_IMAGES {
                return Err(Rejected::bad("invalid Docker image save names"));
            }
            image_names.push(value);
        } else if collect_platforms && key == platform_parameter {
            if history {
                if history_platform_seen {
                    continue;
                }
                history_platform_seen = true;
                if value.is_empty() {
                    continue;
                }
            }
            let platform = if value.trim_start().starts_with('{') {
                serde_json::from_str(&value)
                    .map_err(|_| Rejected::bad("invalid JSON OCI image platform"))
            } else {
                Err(Rejected::bad("expected a JSON OCI image platform object"))
            };
            match platform {
                Ok(platform) => image_platforms.push(platform),
                Err(error) => {
                    // A client that has started a small upload must be able to
                    // finish writing before we close with the query error.
                    if load && !expect && !chunked {
                        if let Some(count) = size.filter(|size| *size <= MAX_REJECTED_UPLOAD_BODY) {
                            copy_body(reader, &mut io::sink(), count, deadline)?;
                        }
                    }
                    return Err(error);
                }
            }
        } else if duplicated {
            create_options.entry(key).or_default().push(value);
        } else if query.insert(key, value).is_some() {
            return Err(Rejected::bad("duplicate query option"));
        }
    }
    if chunked && size.is_some() {
        return Err(Rejected::bad("invalid Docker request body framing"));
    }
    let count = size.unwrap_or(0);
    let mut archive = if spooled {
        if !chunked && count == 0 {
            return Err(Rejected::bad("invalid Docker archive framing"));
        }
        let root = archive_root
            .ok_or_else(|| Rejected(501, "native archive scratch is not configured".into()))?;
        Some(
            tempfile::tempfile_in(root)
                .map_err(|_| Rejected::internal("cannot spool Docker archive"))?,
        )
    } else {
        None
    };
    if expect && (chunked || count != 0) {
        reader
            .get_ref()
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(|_| Rejected::bad("Docker request client disconnected"))?;
    }
    let mut body = Vec::new();
    if let Some(spool) = archive.as_mut() {
        use std::io::Seek;
        let deadline = Instant::now() + ARCHIVE_READ_TIMEOUT;
        if chunked {
            copy_chunks(reader, spool, deadline, body_limit)?;
        } else {
            copy_body(reader, spool, count, deadline)?;
        }
        spool
            .rewind()
            .map_err(|_| Rejected::internal("cannot rewind Docker archive"))?;
    } else if chunked {
        copy_chunks(reader, &mut body, deadline, body_limit)?;
    } else {
        body.reserve_exact(count);
        copy_body(reader, &mut body, count, deadline)?;
    }
    Ok(Some(Request {
        method: method.into(),
        path: path.into(),
        route_start,
        query,
        raw_query: raw_query.to_owned(),
        create_options,
        image_names,
        image_platforms,
        body,
        archive,
        close,
        tcp_upgrade: connection_upgrade && tcp_upgrade,
        buildkit_upgrade,
        websocket_accept,
        registry_auth,
    }))
}

fn header(writer: &mut UnixStream, status: u16, lines: &str) -> io::Result<()> {
    let reason = match status {
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Content Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        super::INSUFFICIENT_STORAGE => "Insufficient Storage",
        _ => "Error",
    };
    write!(
        writer,
        "HTTP/1.1 {status} {reason}\r\nAPI-Version: {API_VERSION}\r\nOstype: linux\r\n{lines}\r\n"
    )
}

struct Reply {
    status: u16,
    content_type: &'static str,
    data: Vec<u8>,
    attributed: bool,
}

impl Reply {
    fn empty(status: u16) -> Self {
        Self {
            status,
            content_type: "",
            data: Vec::new(),
            attributed: false,
        }
    }

    fn json(status: u16, data: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            data: data.to_string().into_bytes(),
            attributed: false,
        }
    }

    fn send(self, writer: &mut UnixStream, head: bool, close: bool) -> io::Result<()> {
        let mut lines = format!("Content-Length: {}\r\n", self.data.len());
        if close {
            lines.push_str("Connection: close\r\n");
        }
        if !self.content_type.is_empty() {
            lines.push_str(&format!("Content-Type: {}\r\n", self.content_type));
        }
        if self.attributed {
            lines.push_str(&format!("X-Conjet-Backend: {BACKEND}\r\n"));
        }
        header(writer, self.status, &lines)?;
        if !head {
            writer.write_all(&self.data)?;
        }
        Ok(())
    }
}

enum Action {
    Reply(Reply),
    Build(File, super::build_api::Options),
    Pull(String, super::LinuxPlatform),
    Create(Option<String>, Value, Option<super::LinuxPlatform>),
    Archive(File),
    WorkloadArchive(String, Option<File>),
    ContainerExport(Arc<Item>),
    Wait(Arc<Item>, String, u64),
    Attach {
        item: Arc<Item>,
        streams: [bool; 2],
        generation: u64,
        stdin: bool,
        detach: Option<Vec<u8>>,
        cursors: [usize; 2],
        websocket: Option<String>,
    },
    Logs(Arc<Item>, [bool; 2], u64, bool, Option<usize>),
    Exec(Arc<super::exec::Entry>, super::exec::Start),
    Events(super::events::Subscription),
}

fn parse_boolean(value: Option<&String>) -> Result<bool> {
    match value.map(String::as_str) {
        None | Some("0" | "f" | "F" | "false" | "False" | "FALSE") => Ok(false),
        Some("1" | "t" | "T" | "true" | "True" | "TRUE") => Ok(true),
        _ => Err(Rejected::bad("invalid Docker boolean query value")),
    }
}

fn disabled(value: Option<&String>) -> bool {
    value.map_or(true, |value| matches!(value.as_str(), "0" | "false"))
}

fn verify_create_options(body: &Value, query: &BTreeMap<String, Vec<String>>) -> Result<()> {
    fn matches_value(value: &Value, raw: &str) -> bool {
        match value {
            Value::String(value) => value == raw,
            Value::Null => raw.is_empty(),
            _ => serde_json::from_str::<Value>(raw).is_ok_and(|parsed| &parsed == value),
        }
    }

    // Dockerode mirrors its JSON create options in the query, with a repeated
    // key for each array member. Only the validated JSON body has semantics.
    if query.iter().all(|(name, raw)| match body.get(name) {
        Some(Value::Array(values)) => {
            values.len() == raw.len()
                && values
                    .iter()
                    .zip(raw)
                    .all(|(value, raw)| matches_value(value, raw))
        }
        Some(value) => raw.len() == 1 && matches_value(value, &raw[0]),
        None => false,
    }) {
        Ok(())
    } else {
        Err(Rejected::bad(
            "create options in query must match the JSON body",
        ))
    }
}

fn dispatch(owner: &Arc<Owner>, request: &Request) -> Result<Action> {
    let method = request.method.as_str();
    let query = &request.query;
    let path = request.route();
    if let Some(swarm) = &owner.swarm {
        if super::swarm::route(method, path) {
            let target = if request.raw_query.is_empty() {
                path.to_owned()
            } else {
                format!("{path}?{}", request.raw_query)
            };
            let (status, body) =
                swarm.request(method, &target, &request.body, owner.memory_bytes)?;
            return Ok(Action::Reply(if body.is_null() {
                Reply::empty(status)
            } else {
                Reply::json(status, body)
            }));
        }
    }
    let reply = match (method, path) {
        ("POST", "/build") => {
            if owner.build_client.is_none() {
                return Err(Rejected(
                    501,
                    "Native Docker build requires local Docker CLI and Docker Buildx executables. Install both and restart this Conjet profile.".into(),
                ));
            }
            let archive = request
                .archive
                .as_ref()
                .ok_or_else(|| Rejected::bad("missing Docker build upload"))?
                .try_clone()
                .map_err(|error| Rejected::internal(error.to_string()))?;
            return Ok(Action::Build(
                archive,
                super::build_api::Options::parse(query)?,
            ));
        }
        ("HEAD" | "GET", "/_ping") => {
            let mut reply = Reply::empty(200);
            if method == "GET" {
                reply.data.extend_from_slice(b"OK");
            }
            reply
        }
        ("GET", "/version") => Reply::json(
            200,
            json!({
                "Version":"0.1.0","ApiVersion":API_VERSION,"MinAPIVersion":"1.44",
                "Os":"linux","Arch":"arm64","Platform":{"Name":PLATFORM},
                "ConjetContainerCapacity":super::CONTAINERS,
            }),
        ),
        ("POST", "/auth") => {
            if !query.is_empty() {
                return Err(Rejected::bad("invalid registry authentication request"));
            }
            let credentials = super::registry_auth::Credentials::from_json(&request.body)
                .map_err(|_| Rejected::bad("invalid registry authentication fields"))?;
            let identity_token = owner.authenticate_registry(&credentials)?;
            Reply::json(
                200,
                json!({"Status": "Login Succeeded", "IdentityToken": identity_token}),
            )
        }
        ("GET", "/info") if query.is_empty() => {
            let containers = owner.ledger.lock().unwrap().active.clone();
            let (mut running, mut paused, mut stopped) = (0, 0, 0);
            for item in &containers {
                match item.state().status() {
                    "running" | "restarting" => running += 1,
                    "paused" => paused += 1,
                    _ => stopped += 1,
                }
            }
            let mut info = json!({
                "SystemTime":super::events::daemon_time()?,
                "OSType":"linux","Architecture":"aarch64","NCPU":owner.vcpu_count,"MemTotal":owner.memory_bytes,
                "Containers":containers.len(),"ContainersRunning":running,
                "ContainersPaused":paused,"ContainersStopped":stopped,"Driver":BACKEND,
                "ExperimentalBuild":false,
                "SecurityOptions":["name=seccomp,profile=builtin"],
                // Docker's userns option means opt-out via UsernsMode=host.
                // Conjet's per-workload mappings are always enforced.
                "ConjetCapabilities":{"RootlessEngine":false,"CheckpointRestore":false,
                    "MappedWorkloadUsers":true,"ManagedPlugins":false,"QemuX86_64":owner.qemu_x86_64},
                "Plugins":{"Volume":["local"],"Network":["bridge"],"Log":[]},
                "LoggingDriver":"conjet",
            });
            if let Some(swarm) = &owner.swarm {
                info["Swarm"] = swarm
                    .info(owner.memory_bytes)
                    .unwrap_or_else(|_| json!({"LocalNodeState":"error","ControlAvailable":false}));
            }
            Reply::json(200, info)
        }
        ("GET", "/plugins") => {
            if query.keys().any(|key| key != "filters") {
                return Err(Rejected::bad("invalid Docker plugin query"));
            }
            let filters = super::discovery::parse_filters(query.get("filters"))?;
            if filters
                .keys()
                .any(|key| !matches!(key.as_str(), "enabled" | "capability"))
                || filters.get("enabled").is_some_and(|values| {
                    values
                        .iter()
                        .any(|value| !matches!(value.as_str(), "0" | "1" | "false" | "true"))
                })
            {
                return Err(Rejected::bad("invalid Docker plugin filters"));
            }
            Reply::json(200, json!([]))
        }
        ("GET", path) if path.starts_with("/plugins/") && path.ends_with("/json") => {
            let reference = path
                .strip_prefix("/plugins/")
                .and_then(|tail| tail.strip_suffix("/json"))
                .ok_or_else(|| Rejected::bad("invalid Docker plugin reference"))?;
            let reference = decode(reference)?;
            if !query.is_empty()
                || reference.is_empty()
                || reference.len() > 128
                || !reference
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-/@:".contains(&byte))
            {
                return Err(Rejected::bad("invalid Docker plugin reference"));
            }
            return Err(Rejected(404, "managed Docker plugin was not found".into()));
        }
        (_, path) if path == "/plugins" || path.starts_with("/plugins/") => {
            return Err(Rejected(
                501,
                "native managed Docker plugins are unsupported".into(),
            ));
        }
        ("POST", "/containers/prune" | "/networks/prune") => {
            if query.keys().any(|key| key != "filters") || !request.body.is_empty() {
                return Err(Rejected::bad("invalid Docker prune options"));
            }
            let filters = super::prune::Filters::parse(query.get("filters"))?;
            Reply::json(
                200,
                if path == "/containers/prune" {
                    owner.prune_containers(&filters)?
                } else {
                    owner.prune_networks(&filters)?
                },
            )
        }
        ("POST", "/containers/create") => {
            if query
                .keys()
                .any(|key| !matches!(key.as_str(), "name" | "platform"))
            {
                return Err(Rejected::bad("unsupported container create option"));
            }
            let platform = query
                .get("platform")
                .map(|s| super::LinuxPlatform::parse(s))
                .transpose()?;
            let mut config: Value = serde_json::from_slice(&request.body)
                .map_err(|_| Rejected::bad("invalid Docker request object"))?;
            verify_create_options(&config, &request.create_options)?;
            if let Some(fields) = config.as_object_mut() {
                for (field, option) in
                    [("name", "name"), ("Name", "name"), ("platform", "platform")]
                {
                    if let Some(value) = fields.remove(field) {
                        if !value.is_null()
                            && !value.as_str().is_some_and(|value| {
                                query.get(option).is_some_and(|query| query == value)
                            })
                        {
                            return Err(Rejected::bad(
                                "container create route option differs from the body",
                            ));
                        }
                    }
                }
            }
            return Ok(Action::Create(query.get("name").cloned(), config, platform));
        }
        ("GET", "/containers/json")
            if query
                .keys()
                .all(|key| matches!(key.as_str(), "filters" | "all" | "size")) =>
        {
            let all = match query.get("all").map(String::as_str) {
                None | Some("false" | "0") => false,
                Some("true" | "1") => true,
                _ => return Err(Rejected::bad("invalid Docker container discovery scope")),
            };
            // The Docker CLI requests size for JSON formatting. Native OCI
            // has no layer-size accounting and leaves those fields absent.
            if !matches!(
                query.get("size").map(String::as_str),
                None | Some("true" | "1" | "false" | "0")
            ) {
                return Err(Rejected::bad("invalid Docker container size option"));
            }
            let filters = super::discovery::Filters::containers(query.get("filters"))?;
            Reply::json(200, owner.list_containers(&filters, all))
        }
        ("GET", "/events") if query.is_empty() => {
            let ledger = owner.ledger.lock().unwrap();
            let mut reply = Reply::empty(200);
            reply.content_type = "application/json";
            for event in &ledger.events {
                reply.data.extend_from_slice(event.to_string().as_bytes());
                reply.data.push(b'\n');
            }
            reply
        }
        ("GET", "/events") => {
            return Ok(Action::Events(super::events::Subscription::parse(query)?));
        }
        ("GET", "/networks") if query.keys().all(|key| key == "filters") => {
            let filters = super::discovery::Filters::networks(query.get("filters"))?;
            Reply::json(200, owner.list_networks(&filters))
        }
        (_, _) if path.starts_with("/conjet/swarm/overlay/") && query.is_empty() => {
            let vni = path
                .trim_start_matches("/conjet/swarm/overlay/")
                .parse()
                .map_err(|_| Rejected::bad("invalid private overlay VNI"))?;
            match method {
                "POST" => {
                    let plan = serde_json::from_slice(&request.body)
                        .map_err(|_| Rejected::bad("invalid private overlay plan"))?;
                    Reply::json(201, owner.create_overlay_members(vni, plan)?)
                }
                "GET" if request.body.is_empty() => {
                    Reply::json(200, owner.overlay_member_packets(vni)?)
                }
                "DELETE" if request.body.is_empty() => {
                    owner.delete_overlay_members(vni)?;
                    Reply::empty(204)
                }
                _ => return Err(Rejected::bad("unsupported private overlay operation")),
            }
        }
        ("POST", "/networks/create") => {
            let body = serde_json::from_slice(&request.body)
                .map_err(|_| Rejected::bad("invalid Docker network request"))?;
            verify_create_options(&body, &request.create_options)?;
            Reply::json(201, owner.create_network(body)?)
        }
        ("GET", "/volumes") if query.keys().all(|key| key == "filters") => {
            let filters = super::discovery::Filters::parse(query.get("filters"))?;
            Reply::json(200, super::volume::list(owner, &filters)?)
        }
        ("POST", "/volumes/create") if query.is_empty() => {
            let body = serde_json::from_slice(&request.body)
                .map_err(|_| Rejected::bad("invalid Docker volume request"))?;
            Reply::json(201, super::volume::create(owner, &body)?)
        }
        ("POST", "/volumes/prune") if query.keys().all(|key| key == "filters") => {
            Reply::json(200, super::volume::prune(owner, query.get("filters"))?)
        }
        (_, _) if path.starts_with("/volumes/") => {
            let name = decode(&path["/volumes/".len()..])?;
            match method {
                "GET" if query.is_empty() => {
                    Reply::json(200, super::volume::inspect(owner, &name)?)
                }
                "DELETE" if query.keys().all(|key| key == "force") => {
                    let force = match query.get("force").map(String::as_str) {
                        Some("true" | "1") => true,
                        Some("false" | "0") | None => false,
                        _ => return Err(Rejected::bad("invalid volume removal force option")),
                    };
                    match owner.remove_volume(&name) {
                        Ok(()) => {}
                        Err(Rejected(404, _)) if force => {}
                        Err(error) => return Err(error),
                    }
                    Reply::empty(204)
                }
                _ => return Err(Rejected::bad("unsupported Docker volume operation")),
            }
        }
        (_, _) if path.starts_with("/networks/") => {
            let route = &path["/networks/".len()..];
            let (reference, operation) = route.split_once('/').unwrap_or((route, ""));
            let reference = decode(reference)?;
            if !super::request::name(&reference) {
                return Err(Rejected::bad("invalid Docker network identifier"));
            }
            match (method, operation) {
                ("GET", "")
                    if query.iter().all(|(name, value)| {
                        name == "verbose" || (name == "scope" && value.is_empty())
                    }) =>
                {
                    // A standalone private bridge already includes all live
                    // endpoints in inspect output, including verbose queries.
                    parse_boolean(query.get("verbose"))?;
                    Reply::json(200, owner.inspect_network(&reference)?)
                }
                ("DELETE", "") if query.is_empty() => {
                    owner.remove_network(&reference)?;
                    Reply::empty(204)
                }
                ("POST", "connect" | "disconnect") if query.is_empty() => {
                    let body = serde_json::from_slice(&request.body)
                        .map_err(|_| Rejected::bad("invalid Docker network change body"))?;
                    super::network::change(owner, &reference, &body, operation == "connect")?;
                    Reply::empty(200)
                }
                _ => return Err(Rejected::bad("unsupported Docker network request")),
            }
        }
        ("POST", "/images/load") => {
            if query.keys().any(|key| key != "quiet")
                || query
                    .get("quiet")
                    .is_some_and(|value| !matches!(value.as_str(), "0" | "1" | "true" | "false"))
            {
                return Err(Rejected::bad("unsupported image load option"));
            }
            let archive = request
                .archive
                .as_ref()
                .ok_or_else(|| Rejected::bad("missing Docker archive upload"))?;
            let data = match owner.load_archive(archive, &request.image_platforms) {
                Ok(data) => data,
                Err(Rejected(_, message)) if request.path.starts_with("/v1.57/") => {
                    let mut data = serde_json::to_vec(&json!({
                        "error": message, "errorDetail": {"message": message},
                    }))
                    .map_err(|_| Rejected::internal("cannot report image load error"))?;
                    data.push(b'\n');
                    data
                }
                Err(error) => return Err(error),
            };
            Reply {
                status: 200,
                content_type: "application/json",
                data,
                attributed: false,
            }
        }
        ("GET", "/images/get") => {
            if !query.is_empty() || request.image_names.is_empty() || !request.body.is_empty() {
                return Err(Rejected::bad("invalid Docker image save options"));
            }
            return Ok(Action::Archive(
                owner.save_archives(&request.image_names, &request.image_platforms)?,
            ));
        }
        ("GET", _) if path.starts_with("/images/") && path.ends_with("/get") => {
            if !query.is_empty() || !request.body.is_empty() {
                return Err(Rejected::bad("unsupported image save option"));
            }
            return Ok(Action::Archive(owner.save_archives(
                &[image_reference(path, "/get")?],
                &request.image_platforms,
            )?));
        }
        ("GET", "/images/json") => {
            let modern = matches!(
                &request.path[..request.route_start],
                "/v1.48" | "/v1.49" | "/v1.57"
            );
            if query.keys().any(|key| match key.as_str() {
                "filters" | "all" | "digests" | "shared-size" => false,
                "manifests" | "identity" => !modern,
                _ => true,
            }) {
                return Err(Rejected::bad("unsupported image list option"));
            }
            let flag = |key| parse_boolean(query.get(key)).unwrap_or(false);
            let options = super::image_summary::Options {
                modern,
                manifests: modern && flag("manifests"),
                identity: modern && flag("identity"),
                shared_size: flag("shared-size"),
            };
            if options.identity && !options.manifests {
                return Err(Rejected::bad(
                    "conflicting options: identity requires manifests=1",
                ));
            }
            let filters = super::discovery::parse_filters(query.get("filters"))?;
            if filters.is_empty() {
                let images = owner.list_images(&[], &[], None, options)?;
                return Ok(Action::Reply(Reply::json(
                    200,
                    json!(super::image_summary::render(images, options)),
                )));
            }
            if filters.keys().any(|filter| {
                !matches!(
                    filter.as_str(),
                    "label" | "label!" | "dangling" | "reference" | "before" | "since" | "until"
                )
            }) {
                return Err(Rejected::bad("unsupported Docker image list filter"));
            }
            let values = |key| filters.get(key).map_or(&[][..], Vec::as_slice);
            let dangling = filters
                .get("dangling")
                .map(|values| {
                    super::discovery::boolean_filter(values)
                        .ok_or_else(|| Rejected::bad("invalid Docker image dangling filter"))
                })
                .transpose()?;
            let until = super::image_time::until(values("until"))?;
            let inventory = owner.list_images(values("before"), values("since"), until, options)?;
            let required = values("label");
            let excluded = values("label!");
            let references = filters.get("reference");
            let mut matched = Vec::new();
            for mut entry in inventory {
                let image = &mut entry.info;
                if dangling.is_some_and(|value| value != super::discovery::image_is_dangling(image))
                    || !super::discovery::image_labels_match(required, excluded, &image["Labels"])
                {
                    continue;
                }
                if let Some(patterns) = references {
                    let mut count = 0;
                    for field in ["RepoTags", "RepoDigests"] {
                        let aliases = image[field].as_array_mut().expect("image aliases");
                        aliases.retain(|alias| {
                            alias.as_str().is_some_and(|alias| {
                                patterns.iter().any(|pattern| {
                                    super::discovery::image_reference_match(pattern, alias)
                                })
                            })
                        });
                        count += aliases.len();
                    }
                    if count == 0 {
                        continue;
                    }
                }
                matched.push(entry);
            }
            // Older stores can represent a cached registry digest without a
            // digest record. Retain discovery of that exact pinned reference.
            let exact_cached_digest = references
                .filter(|names| {
                    !modern && !options.shared_size && filters.len() == 1 && names.len() == 1
                })
                .map(|names| names[0].as_str())
                .filter(|name| {
                    name.rsplit_once('@')
                        .is_some_and(|(_, digest)| super::request::digest(digest))
                });
            let Some(reference) = exact_cached_digest.filter(|_| matched.is_empty()) else {
                return Ok(Action::Reply(Reply::json(
                    200,
                    json!(super::image_summary::render(matched, options)),
                )));
            };
            let images = match owner.inspect_image(reference) {
                Ok(mut image) => {
                    Owner::finish_image_summary(&mut image);
                    image["RepoTags"] = json!([]);
                    image["RepoDigests"]
                        .as_array_mut()
                        .expect("image digest inventory")
                        .retain(|name| name.as_str() == Some(reference));
                    if image["RepoDigests"]
                        .as_array()
                        .is_some_and(|digests| !digests.is_empty())
                    {
                        vec![image]
                    } else {
                        Vec::new()
                    }
                }
                Err(Rejected(404, _)) => Vec::new(),
                Err(error) => return Err(error),
            };
            Reply::json(200, json!(images))
        }
        ("GET", _) if path.starts_with("/images/") && path.ends_with("/json") => {
            let reference = image_reference(path, "/json")?;
            let platform = match request.image_platforms.as_slice() {
                [] => None,
                [platform] => Some(super::LinuxPlatform::parse(&platform.to_string())?),
                _ => return Err(Rejected::bad("image inspect requires a single platform")),
            };
            Reply::json(200, owner.inspect_image_platform(&reference, platform)?)
        }
        ("GET", _) if path.starts_with("/images/") && path.ends_with("/history") => {
            if !query.is_empty() {
                return Err(Rejected::bad("unsupported image history option"));
            }
            Reply::json(
                200,
                owner.image_history(
                    &image_reference(path, "/history")?,
                    &request.image_platforms,
                    request.path.starts_with("/v1.57/"),
                )?,
            )
        }
        ("POST", _) if path.starts_with("/images/") && path.ends_with("/tag") => {
            let reference = image_reference(path, "/tag")?;
            if query
                .keys()
                .any(|key| !matches!(key.as_str(), "repo" | "tag"))
                || !request.body.is_empty()
            {
                return Err(Rejected::bad("invalid Docker tag request"));
            }
            let repository = query
                .get("repo")
                .ok_or_else(|| Rejected::bad("missing Docker tag repository"))?;
            owner.tag_image(
                &reference,
                repository,
                query.get("tag").map_or("", String::as_str),
            )?;
            Reply::empty(201)
        }
        ("POST", _) if path.starts_with("/images/") && path.ends_with("/push") => {
            if query.keys().any(|key| key != "tag") || !request.body.is_empty() {
                return Err(Rejected::bad("invalid native registry push options"));
            }
            let repository = image_reference(path, "/push")?;
            let tag = query.get("tag").map_or("latest", String::as_str);
            let mut reply = Reply::json(200, owner.push_image(&repository, tag)?);
            reply.data.push(b'\n');
            reply
        }
        ("POST", "/images/prune") => {
            if query.keys().any(|key| key != "filters") || !request.body.is_empty() {
                return Err(Rejected::bad("invalid image prune options"));
            }
            let filters = super::discovery::parse_filters(query.get("filters"))?;
            Reply::json(200, owner.prune_images(filters)?)
        }
        ("POST", "/commit") => {
            if query.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "container" | "repo" | "tag" | "pause" | "author" | "comment"
                )
            }) {
                return Err(Rejected::bad("unsupported native container commit option"));
            }
            let name = query
                .get("container")
                .ok_or_else(|| Rejected::bad("commit requires a container"))?;
            let item = owner.lookup(name)?;
            let config = if request.body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice::<Value>(&request.body)
                    .map_err(|_| Rejected::bad("invalid commit container configuration"))?
            };
            if !config.is_null() && !config.is_object() {
                return Err(Rejected::bad("invalid commit container configuration"));
            }
            let options = super::commit::Options {
                repository: query
                    .get("repo")
                    .map(String::as_str)
                    .filter(|repo| !repo.is_empty()),
                tag: query.get("tag").map_or("latest", String::as_str),
                pause: query.get("pause").is_none() || parse_boolean(query.get("pause"))?,
                author: query.get("author").map_or("", String::as_str),
                message: query.get("comment").map_or("", String::as_str),
                changes: request
                    .create_options
                    .get("changes")
                    .map_or(&[], Vec::as_slice),
                config,
            };
            Reply::json(201, owner.commit_container(&item, options)?)
        }
        ("GET", _) if path.starts_with("/distribution/") && path.ends_with("/json") => {
            if !query.is_empty() || !request.body.is_empty() {
                return Err(Rejected::bad("invalid distribution inspect request"));
            }
            let path = path
                .strip_prefix("/distribution/")
                .expect("distribution route");
            let reference = path
                .strip_suffix("/json")
                .filter(|name| !name.is_empty())
                .ok_or_else(|| Rejected::bad("missing Docker image reference"))?;
            Reply::json(
                200,
                owner.inspect_distribution(&decode(reference)?, request.registry_auth.as_ref())?,
            )
        }
        ("POST", "/images/create") => {
            if query
                .keys()
                .any(|key| !matches!(key.as_str(), "fromImage" | "tag" | "platform"))
                || !request.body.is_empty()
            {
                return Err(Rejected::bad("unsupported registry pull option"));
            }
            let platform = query
                .get("platform")
                .map(|s| super::LinuxPlatform::parse(s))
                .transpose()?
                .unwrap_or_default();
            let from = query
                .get("fromImage")
                .ok_or_else(|| Rejected::bad("missing registry image reference"))?;
            let reference = query
                .get("tag")
                .filter(|value| !value.is_empty())
                .map_or_else(
                    || from.to_owned(),
                    |tag| {
                        let separator = if tag.contains(':') { '@' } else { ':' };
                        format!("{from}{separator}{tag}")
                    },
                );
            return Ok(Action::Pull(reference, platform));
        }
        ("DELETE", _) if path.starts_with("/images/") => {
            if query
                .keys()
                .any(|key| !matches!(key.as_str(), "force" | "noprune"))
            {
                return Err(Rejected::bad("unsupported image removal option"));
            }
            let name = decode(&path["/images/".len()..])?;
            let force = parse_boolean(query.get("force"))?;
            let prune = !parse_boolean(query.get("noprune"))?;
            let result = if request.image_platforms.is_empty() {
                owner.remove_image(&name, force, prune)?
            } else {
                if !force {
                    return Err(Rejected::bad("platform removal requires force"));
                }
                owner.remove_image_platforms(&name, &request.image_platforms)?
            };
            Reply::json(200, result)
        }
        (_, _) if path.starts_with("/exec/") => {
            let (id, operation) = path["/exec/".len()..]
                .split_once('/')
                .ok_or_else(|| Rejected::bad("invalid native exec route"))?;
            if !super::request::name(id) || (operation != "resize" && !query.is_empty()) {
                return Err(Rejected::bad("invalid native exec identifier or query"));
            }
            let entry = owner.lookup_exec(id)?;
            match (method, operation) {
                ("POST", "start") => {
                    if entry.stdin() && !request.tcp_upgrade {
                        return Err(Rejected::bad("exec stdin requires a TCP upgrade"));
                    }
                    let start = entry.reserve(&request.body)?;
                    return Ok(Action::Exec(entry, start));
                }
                ("POST", "resize") => {
                    if query.len() != 2 {
                        return Err(Rejected::bad("exec resize requires h and w"));
                    }
                    let dimension = |key| {
                        query
                            .get(key)
                            .and_then(|value| value.parse::<u16>().ok())
                            .filter(|dim| *dim != 0)
                            .ok_or_else(|| Rejected::bad("invalid exec terminal dimensions"))
                    };
                    entry.resize(owner, dimension("h")?, dimension("w")?)?;
                    Reply::empty(200)
                }
                ("GET", "json") => Reply::json(200, entry.inspect()),
                _ => return Err(Rejected(501, "unsupported native exec operation".into())),
            }
        }
        _ => return container(owner, path, request),
    };
    Ok(Action::Reply(reply))
}

fn container(owner: &Arc<Owner>, path: &str, request: &Request) -> Result<Action> {
    let method = request.method.as_str();
    let query = &request.query;
    let body = request.body.as_slice();
    let route = path
        .strip_prefix("/containers/")
        .ok_or_else(|| Rejected(501, "unsupported Docker API operation".into()))?;
    let (id, action) = route.split_once('/').unwrap_or((route, ""));
    if !super::request::name(id) {
        return Err(Rejected::bad("invalid Docker container identifier"));
    }
    let item = owner.lookup(id)?;
    if matches!((method, action), ("GET" | "POST", "checkpoints"))
        || (method == "DELETE" && action.starts_with("checkpoints/"))
        || (method == "POST"
            && action == "start"
            && (query.contains_key("checkpoint") || query.contains_key("checkpoint-dir")))
    {
        return Err(Rejected(
            501,
            "native checkpoint and restore are unsupported".into(),
        ));
    }
    let allowed_query: &[&str] = match (method, action) {
        ("GET", "top") => &["ps_args"],
        ("HEAD" | "GET", "archive") => &["path"],
        ("PUT", "archive") => &["path", "noOverwriteDirNonDir", "copyUIDGID"],
        ("POST", "attach") | ("GET", "attach/ws") => {
            &["stdin", "stdout", "stderr", "logs", "stream", "detachKeys"]
        }
        ("GET", "logs") => &[
            "stdout",
            "stderr",
            "follow",
            "tail",
            "since",
            "until",
            "timestamps",
            "details",
        ],
        ("POST", "wait") => &["condition"],
        ("POST", "stop" | "restart") => &["t", "signal"],
        ("POST", "kill") => &["signal"],
        ("POST", "rename") => &["name"],
        ("GET", "stats") => &["stream", "one-shot"],
        ("DELETE", "") => &["force", "v", "link"],
        _ => &[],
    };
    if query
        .keys()
        .any(|key| !allowed_query.contains(&key.as_str()))
    {
        return Err(Rejected::bad("unsupported Docker container query"));
    }
    let mut reply = match (method, action) {
        ("HEAD" | "GET", "archive") => {
            if !body.is_empty() {
                return Err(Rejected::bad("unexpected Docker archive request body"));
            }
            let path = query
                .get("path")
                .ok_or_else(|| Rejected::bad("missing workload archive path"))?;
            let (stat, archive) = owner.workload_archive(&item, path, method == "HEAD")?;
            return Ok(Action::WorkloadArchive(stat, archive));
        }
        ("PUT", "archive") => {
            let copy_uid_gid = match query.get("copyUIDGID").map(String::as_str) {
                None | Some("0" | "false") => false,
                Some("1" | "true") => true,
                _ => return Err(Rejected::bad("invalid workload archive ownership option")),
            };
            if query
                .get("noOverwriteDirNonDir")
                .is_some_and(|value| !matches!(value.as_str(), "0" | "false" | "1" | "true"))
            {
                return Err(Rejected::bad("invalid workload archive overwrite option"));
            }
            let path = query
                .get("path")
                .ok_or_else(|| Rejected::bad("missing workload archive path"))?;
            let archive = request
                .archive
                .as_ref()
                .ok_or_else(|| Rejected::bad("missing workload archive body"))?;
            if !owner.accept_buildkit_config(&item, path, archive)? {
                owner.workload_upload(&item, path, archive, copy_uid_gid)?;
            }
            Reply::empty(200)
        }
        ("POST", "exec") => {
            let data = serde_json::from_slice(body)
                .map_err(|_| Rejected::bad("invalid Docker exec body"))?;
            Reply::json(201, owner.create_exec(item, data)?)
        }
        ("POST", "start") => {
            let started = owner.start(&item)?;
            let mut reply = Reply::empty(if started { 204 } else { 304 });
            reply.attributed = true;
            reply
        }
        ("POST", "rename") => {
            let name = query
                .get("name")
                .map(|name| {
                    let name = name.trim();
                    name.strip_prefix('/').unwrap_or(name)
                })
                .filter(|name| super::request::name(name))
                .ok_or_else(|| Rejected::bad("invalid Docker container name"))?;
            owner.rename(&item, name)?;
            Reply::empty(204)
        }
        ("POST", "pause" | "unpause") => {
            owner.pause(&item, action == "pause")?;
            Reply::empty(204)
        }
        ("POST", "update") => {
            let settings = serde_json::from_slice(body)
                .map_err(|_| Rejected::bad("invalid Docker update body"))?;
            owner.update_resources(&item, &settings)?;
            Reply::json(200, json!({"Warnings":[]}))
        }
        ("GET", "stats") => {
            if query.get("stream").is_none() || !disabled(query.get("stream")) {
                return Err(Rejected::bad("native stats require stream=false"));
            }
            Reply::json(200, owner.stats(&item, !disabled(query.get("one-shot")))?)
        }
        ("POST", "stop" | "restart") => {
            let grace = super::request::stop_grace(
                &item.container.config,
                query.get("t").map(String::as_str),
            )?;
            let signal = super::request::stop_signal(
                query
                    .get("signal")
                    .map(String::as_str)
                    .or_else(|| item.container.config["StopSignal"].as_str()),
            )?;
            if action == "restart" {
                owner.restart(&item, signal, grace)?;
                Reply::empty(204)
            } else {
                Reply::empty(if owner.stop(&item, signal, grace)? {
                    204
                } else {
                    304
                })
            }
        }
        ("POST", "kill") => {
            if query
                .get("signal")
                .is_some_and(|value| !matches!(value.as_str(), "SIGKILL" | "KILL" | "9"))
            {
                return Err(Rejected::bad("kill supports SIGKILL"));
            }
            if !owner.stop(&item, super::KILL, 0)? {
                return Err(Rejected(409, "container is not running".into()));
            }
            Reply::empty(204)
        }
        ("POST", "wait") => {
            let condition = query.get("condition").map_or("not-running", String::as_str);
            if !matches!(condition, "next-exit" | "not-running" | "removed") {
                return Err(Rejected::bad("unsupported wait condition"));
            }
            let generation = subscription_generation(&item.state(), condition == "next-exit")?;
            return Ok(Action::Wait(item, condition.to_owned(), generation));
        }
        ("POST", "attach") | ("GET", "attach/ws") => {
            let stdin = !disabled(query.get("stdin"));
            if stdin
                && (item.container.config["OpenStdin"] != true
                    || (!request.tcp_upgrade && request.websocket_accept.is_none()))
            {
                return Err(Rejected::bad(
                    "attached stdin requires open workload input and a transport upgrade",
                ));
            }
            let keys = query.get("detachKeys");
            let keys = if item.container.config["Tty"] == true || keys.is_some() {
                Some(super::workload_input::detach_keys(
                    keys.map_or("", String::as_str),
                )?)
            } else {
                None
            };
            let detach = keys.filter(|_| item.container.config["Tty"] == true);
            let streams = ["stdout", "stderr"]
                .map(|name| query.get(name).is_none() || !disabled(query.get(name)));
            let state = item.state();
            let (generation, cursors) = attach_position(
                &state,
                !disabled(query.get("stream")),
                !disabled(query.get("logs")),
            )?;
            drop(state);
            return Ok(Action::Attach {
                item,
                streams,
                generation,
                stdin,
                detach,
                cursors,
                websocket: request.websocket_accept.clone(),
            });
        }
        ("GET", "logs") => {
            if !disabled(query.get("timestamps"))
                || !disabled(query.get("details"))
                || query.get("until").is_some_and(|value| value != "0")
            {
                return Err(Rejected::bad(
                    "log duration and formatting filters are unsupported",
                ));
            }
            let state = item.state();
            if let Some(since) = query.get("since") {
                let earliest = super::events::epoch_ns(since)
                    .ok_or_else(|| Rejected::bad("invalid Docker log start timestamp"))?;
                // A request at or before the generation start includes all
                // output of this generation without filtering individual frames.
                if earliest != 0
                    && state
                        .started_at
                        .as_deref()
                        .and_then(super::events::parse_daemon_time)
                        .is_none_or(|start| earliest > start)
                {
                    return Err(Rejected::bad(
                        "log time after workload start is unsupported",
                    ));
                }
            }
            let tail = query
                .get("tail")
                .filter(|value| !matches!(value.as_str(), "" | "all" | "-1"))
                .map(|value| {
                    value
                        .parse::<usize>()
                        .map_err(|_| Rejected::bad("invalid log tail count"))
                })
                .transpose()?;
            let enabled = ["stdout", "stderr"]
                .map(|name| query.get(name).is_none() || !disabled(query.get(name)));
            let follow = !disabled(query.get("follow"));
            let generation = state.generation;
            drop(state);
            return Ok(Action::Logs(item, enabled, generation, follow, tail));
        }
        ("GET", "export") => return Ok(Action::ContainerExport(item)),
        ("GET", "top") => Reply::json(
            200,
            super::process_list::top(
                owner,
                &item,
                query.get("ps_args").map_or("", String::as_str),
            )?,
        ),
        ("GET", "json") => {
            let mut state = item.state();
            if state.status() == "running" && state.exec_startup != super::ExecStartup::Ready {
                state.exec_startup = super::ExecStartup::Awaiting;
                state = item
                    .changed
                    .wait_timeout_while(state, Duration::from_secs(2), |state| {
                        !state.removed
                            && state.status() == "running"
                            && state.exec_startup != super::ExecStartup::Ready
                    })
                    .unwrap()
                    .0;
            }
            if state.removed {
                return Err(Rejected(404, "container was removed".into()));
            }
            let status = state.status();
            let code = state.terminal.as_ref().map_or_else(
                || if state.error.is_some() { 125 } else { 0 },
                |terminal| terminal.code,
            );
            let container = &item.container;
            let mut config = container.config.clone();
            let mut host = state
                .resource_override
                .as_ref()
                .map_or(&container.config["HostConfig"], |(host, _)| host)
                .clone();
            config["Tty"] = json!(container.config["Tty"] == true);
            let networks = state.network_settings();
            host["NetworkMode"] = json!(
                state
                    .networks
                    .first()
                    .map_or("none", |attachment| attachment.network.name.as_str())
            );
            let specs = container.spec["argv"].as_array().expect("validated args");
            let created = container
                .created
                .as_secs()
                .try_into()
                .map_err(|_| Rejected::internal("container creation time is out of range"))?;
            let created = super::events::format_time(created, container.created.subsec_nanos())?;
            let mut lifecycle = json!({
                "Status":status,"Running":matches!(status, "running" | "restarting" | "paused"),
                "Paused":state.paused,"Restarting":state.restarting,"Pid":state.pid,"ExitCode":code,
                "StartedAt":state.started_at.as_deref().unwrap_or("0001-01-01T00:00:00Z"),
                "FinishedAt":state.finished_at.as_deref().unwrap_or("0001-01-01T00:00:00Z"),
                "OOMKilled":state.terminal.as_ref().is_some_and(|terminal|
                    terminal.witness["exit"]["oom_killed"] == true),
                "Error":state.error.as_deref().unwrap_or("")
            });
            if let Some(health) = &state.health {
                lifecycle["Health"] = health.inspect();
            }
            let mut reply = Reply::json(
                200,
                json!({
                    "Id":container.id,"Name":format!("/{}",container.name().as_str()),"Image":container.image.id,
                    "Created":created,
                    "Driver":BACKEND,"Platform":"linux","Path":specs[0],"Args":specs[1..],
                    "Mounts":container.mounts(),
                    "RestartCount":state.restart_count,
                    "State":lifecycle,
                    "Config":config,"HostConfig":host,"NetworkSettings":{
                        "Networks":networks, "Ports":item.port_metadata(!state.network_addresses.is_empty())
                    },
                }),
            );
            reply.attributed = true;
            reply
        }
        ("DELETE", "") => {
            if parse_boolean(query.get("link"))? {
                return Err(Rejected::bad("unsupported container removal options"));
            }
            let volumes = parse_boolean(query.get("v"))?;
            owner.remove(&item, parse_boolean(query.get("force"))?)?;
            if volumes {
                for volume in item.container.volumes.iter().filter(|v| v.anonymous) {
                    match owner.remove_volume(&volume.mount.name) {
                        Ok(()) | Err(Rejected(404 | 409, _)) => {}
                        Err(error) => return Err(error),
                    }
                }
            }
            Reply::empty(204)
        }
        _ => return Err(Rejected(501, "unsupported container operation".into())),
    };
    if method == "HEAD" {
        reply.data.clear();
    }
    Ok(Action::Reply(reply))
}

// Docker subscribes to both live output and the next exit before restarting a
// stopped container. Pin both subscriptions before acknowledging either one.
fn subscription_generation(state: &super::Lifecycle, next: bool) -> Result<u64> {
    if next && state.terminal.is_some() && !state.removed {
        return state
            .generation
            .checked_add(1)
            .ok_or_else(|| Rejected::internal("container generation exhausted"));
    }
    Ok(state.generation)
}

fn wait_ready(state: &super::Lifecycle, condition: &str, generation: u64) -> bool {
    state.error.is_some()
        || state.removed
        || match condition {
            "removed" => false,
            "not-running" if !state.started => true,
            _ => {
                state.generation > generation
                    || (state.generation == generation && state.terminal.is_some())
            }
        }
}

fn wait_result(state: &super::Lifecycle, condition: &str, generation: u64) -> Result<i64> {
    if state.removed && generation > state.generation {
        return Err(Rejected(404, "container removed before restart".into()));
    }
    let selected = if condition == "removed" {
        state.generation
    } else {
        generation
    };
    if let Some(error) = state
        .error
        .as_ref()
        .filter(|_| selected == state.generation)
    {
        return Err(Rejected::internal(error));
    }
    match state.terminal_for(selected) {
        Some(terminal) if terminal.delivery_error.is_some() => Err(Rejected::internal(
            terminal.delivery_error.as_ref().unwrap(),
        )),
        Some(terminal) => Ok(terminal.code),
        None if selected != state.generation => {
            Err(Rejected::internal("container execution history expired"))
        }
        None => Ok(0),
    }
}

fn wait(item: &Item, condition: &str, generation: u64, writer: &mut UnixStream) -> io::Result<()> {
    header(
        writer,
        200,
        "Content-Type: application/json\r\nConnection: close\r\n",
    )?;
    let mut state = item.state();
    while !wait_ready(&state, condition, generation) {
        let Some(next) = item.next_update(state, || client_disconnected(writer)) else {
            return Ok(());
        };
        state = next;
    }
    let outcome = wait_result(&state, condition, generation);
    drop(state);
    let reply = match outcome {
        Ok(code) => json!({"StatusCode":code,"Error":null}),
        Err(Rejected(_, message)) => json!({"StatusCode":125,"Error":{"Message":message}}),
    };
    writer.write_all(reply.to_string().as_bytes())
}

// Compose and docker start -a open a live stream before submitting the start.
// Subscribe to exactly that run, without replaying the previous exit or logs.
fn attach_position(
    state: &super::Lifecycle,
    stream: bool,
    logs: bool,
) -> Result<(u64, [usize; 2])> {
    let generation = subscription_generation(state, stream && !logs)?;
    if generation != state.generation {
        return Ok((generation, [0; 2]));
    }
    let cursors = if logs {
        [0; 2]
    } else {
        state.terminal.as_ref().map_or_else(
            || state.live.each_ref().map(Vec::len),
            |terminal| [terminal.stdout.len(), terminal.stderr.len()],
        )
    };
    Ok((state.generation, cursors))
}

fn attach(
    item: &Item,
    enabled: [bool; 2],
    generation: u64,
    cursors: [usize; 2],
    writer: &mut UnixStream,
) -> io::Result<()> {
    header(
        writer,
        101,
        &format!(
            "Connection: Upgrade\r\nUpgrade: tcp\r\nContent-Type: {}\r\n",
            output_type(item)
        ),
    )?;
    send_output(item, enabled, generation, true, None, cursors, writer)
}

fn output_type(item: &Item) -> &'static str {
    if item.container.config["Tty"] == true {
        "application/vnd.docker.raw-stream"
    } else {
        "application/vnd.docker.multiplexed-stream"
    }
}

fn tail_offsets(streams: [&[u8]; 2], enabled: [bool; 2], mut lines: usize) -> [usize; 2] {
    let mut offsets = [0; 2];
    for index in (0..2).rev().filter(|index| enabled[*index]) {
        let data = streams[index];
        if lines == 0 || data.is_empty() {
            offsets[index] = data.len();
            continue;
        }
        // Ignore only the terminating delimiter. Empty lines still count.
        let content = data.strip_suffix(b"\n").unwrap_or(data);
        let mut starts = content
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(position, &byte)| (byte == b'\n').then_some(position + 1));
        offsets[index] = loop {
            lines -= 1;
            match starts.next() {
                Some(offset) if lines == 0 => break offset,
                Some(_) => {}
                None => break 0,
            }
        };
    }
    offsets
}

fn send_output(
    item: &Item,
    enabled: [bool; 2],
    generation: u64,
    follow: bool,
    tail: Option<usize>,
    cursors: [usize; 2],
    writer: &mut UnixStream,
) -> io::Result<()> {
    let peer = writer.try_clone()?;
    output_frames(
        item,
        enabled,
        generation,
        follow,
        tail,
        cursors,
        || client_disconnected(&peer),
        |stream, data| {
            if item.container.config["Tty"] == true {
                writer.write_all(data)
            } else {
                send_frame(writer, stream, data)
            }
        },
    )
}

fn output_frames(
    item: &Item,
    enabled: [bool; 2],
    generation: u64,
    follow: bool,
    mut tail: Option<usize>,
    mut cursors: [usize; 2],
    disconnected: impl Fn() -> bool,
    mut emit: impl FnMut(u8, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let tty = item.container.config["Tty"] == true;
    let enabled = if tty {
        [enabled[0] || enabled[1], false]
    } else {
        enabled
    };
    loop {
        let mut state = item.state();
        let (frames, finished, failure) = loop {
            let terminal = state.terminal_for(generation);
            let same_generation = state.generation == generation;
            let streams = match terminal {
                Some(terminal) => [&terminal.stdout[..], &terminal.stderr[..]],
                _ if same_generation => [&state.live[0][..], &state.live[1][..]],
                _ => [&[][..], &[][..]],
            };
            if let Some(lines) = tail.take() {
                cursors = tail_offsets(streams, enabled, lines);
            }
            let complete = state.generation > generation
                || terminal.is_some()
                || state.removed
                || state.error.is_some();
            let chunks: [Vec<u8>; 2] = std::array::from_fn(|index| {
                if !enabled[index] {
                    return Vec::new();
                }
                let begin = cursors[index].min(streams[index].len());
                let end = if follow {
                    (begin + super::CHUNK).min(streams[index].len())
                } else {
                    streams[index].len()
                };
                streams[index][begin..end].to_vec()
            });
            if chunks.iter().any(|chunk| !chunk.is_empty()) || complete || !follow {
                let failure = terminal
                    .and_then(|terminal| terminal.delivery_error.clone())
                    .or_else(|| same_generation.then(|| state.error.clone()).flatten());
                break (chunks, complete, failure);
            }
            let Some(next) = item.next_update(state, &disconnected) else {
                return Ok(());
            };
            state = next;
        };
        drop(state);
        let empty = frames.iter().all(Vec::is_empty);
        for (index, chunk) in frames.into_iter().enumerate() {
            if chunk.is_empty() {
                continue;
            }
            emit(index as u8 + 1, &chunk)?;
            cursors[index] += chunk.len();
        }
        if !follow || (empty && finished) {
            if let Some(error) = failure {
                emit(3, error.as_bytes())?;
            }
            return Ok(());
        }
    }
}

pub(super) fn client_disconnected(stream: &UnixStream) -> bool {
    // Darwin does not return a hangup if no events were requested. A
    // read poll also sees a peer's write half-close as a hangup, which
    // is valid for a client that is still receiving streamed output.
    let mut socket = libc::pollfd {
        fd: stream.as_raw_fd(),
        events: libc::POLLOUT,
        revents: 0,
    };
    let ready = unsafe { libc::poll(&mut socket, 1, 0) };
    ready > 0 && socket.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0
}

fn send_frame(writer: &mut impl Write, kind: u8, data: &[u8]) -> io::Result<()> {
    let mut frame = [0; 8];
    frame[0] = kind;
    frame[4..].copy_from_slice(&(data.len() as u32).to_be_bytes());
    writer.write_all(&frame)?;
    writer.write_all(data)
}

fn send_log_chunk(writer: &mut impl Write, tty: bool, kind: u8, data: &[u8]) -> io::Result<()> {
    let size = data.len() + if tty { 0 } else { 8 };
    write!(writer, "{size:x}\r\n")?;
    if tty {
        writer.write_all(data)?;
    } else {
        send_frame(writer, kind, data)?;
    }
    writer.write_all(b"\r\n")
}

fn await_request(reader: &BufReader<UnixStream>) -> io::Result<bool> {
    if !reader.buffer().is_empty() {
        return Ok(true);
    }
    let began = Instant::now();
    let mut poll = libc::pollfd {
        fd: reader.get_ref().as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    while began.elapsed() < IDLE_TIMEOUT && !super::STOP.load(std::sync::atomic::Ordering::Acquire)
    {
        match unsafe { libc::poll(&mut poll, 1, 200) } {
            0 => {}
            result if result > 0 => return Ok(true),
            _ => {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
    }
    Ok(false)
}

pub(super) fn serve(
    mut stream: UnixStream,
    owner: &Arc<Owner>,
    trace_requests: bool,
) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream
        .set_write_timeout(Some(WRITE_TIMEOUT))
        .or_else(|error| handle_timeout_error(&stream, error))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    while await_request(&reader)? {
        let request = match parse(&mut reader, owner.archive_root.as_deref()) {
            Ok(Some(request)) => request,
            Ok(None) => break,
            Err(Rejected(status, message)) => {
                Reply::json(status, json!({"message":message})).send(&mut stream, false, true)?;
                break;
            }
        };
        let close = request.close || super::STOP.load(std::sync::atomic::Ordering::Acquire);
        if trace_requests {
            eprintln!(
                "{}",
                json!({
                    "method": request.method, "path": request.path,
                    "query_keys": request.query.keys().collect::<Vec<_>>(),
                })
            );
        }
        if let Some(upgrade) = request.buildkit_upgrade {
            let bridge = owner
                .build_client
                .as_ref()
                .and_then(|client| client.gateway.as_ref());
            let Some(gateway) = bridge else {
                Reply::json(
                    501,
                    json!({"message":"default Docker Buildx driver is unavailable"}),
                )
                .send(&mut stream, false, true)?;
                break;
            };
            if upgrade.is_control()
                && !super::buildkit_hijack::Upgrade::accept_control(&mut reader, &mut stream)?
            {
                break;
            }
            match gateway.connect(owner, &stream) {
                Ok((lease, companion)) => {
                    let result = upgrade.relay(companion, &mut reader, &mut stream);
                    drop(lease);
                    return result;
                }
                Err(Rejected(_, message)) if upgrade.is_control() => {
                    return Err(io::Error::other(message));
                }
                Err(Rejected(status, message)) => {
                    Reply::json(status, json!({"message": message})).send(
                        &mut stream,
                        false,
                        true,
                    )?;
                    break;
                }
            }
        }
        if let Some(id) =
            super::swarm::task_files(request.route()).filter(|_| request.method == "PUT")
        {
            let response = if !request.raw_query.is_empty() {
                Err(Rejected::bad("unexpected internal Swarm file options"))
            } else if owner
                .swarm
                .as_ref()
                .is_some_and(|swarm| swarm.owns(&stream))
            {
                owner
                    .stage_swarm_task_data(id, &request.body)
                    .map(|()| Reply::empty(204))
            } else {
                Err(Rejected(
                    403,
                    "Swarm task data requires the packaged controller".into(),
                ))
            };
            response
                .unwrap_or_else(|Rejected(status, message)| {
                    Reply::json(status, json!({"message":message}))
                })
                .send(&mut stream, false, close)?;
            if close {
                break;
            }
            continue;
        }
        match dispatch(owner, &request) {
            Ok(Action::Reply(reply)) => reply.send(&mut stream, request.method == "HEAD", close)?,
            Ok(Action::Build(context, options)) => {
                let client = owner.build_client.as_ref().expect("validated build client");
                let reply = match client.build(owner, context, options, &stream) {
                    Ok(data) => Reply {
                        status: 200,
                        content_type: "application/json",
                        data,
                        attributed: false,
                    },
                    Err(Rejected(status, message)) => {
                        Reply::json(status, json!({"message": message}))
                    }
                };
                reply.send(&mut stream, false, true)?;
                break;
            }
            Ok(Action::Create(name, config, platform)) => {
                let result = owner.create(name.as_deref(), config, platform, &stream);
                if client_disconnected(&stream) {
                    break;
                }
                let reply = match result {
                    Ok(item) => Reply::json(201, json!({"Id":item.container.id,"Warnings":[]})),
                    Err(Rejected(status, message)) => {
                        Reply::json(status, json!({"message":message}))
                    }
                };
                reply.send(&mut stream, false, close)?;
            }
            Ok(Action::Pull(reference, platform)) => {
                let cancelled = || client_disconnected(&stream);
                let result = owner.pull_image(
                    &reference,
                    platform,
                    request.registry_auth.as_ref(),
                    cancelled,
                );
                if cancelled() {
                    break;
                }
                let reply = match result {
                    Ok(progress) => {
                        let mut reply = Reply::json(200, progress);
                        reply.data.push(b'\n');
                        reply
                    }
                    Err(Rejected(status, message)) => {
                        Reply::json(status, json!({"message": message}))
                    }
                };
                reply.send(&mut stream, false, close)?;
            }
            Ok(Action::Archive(mut spool)) => {
                header(
                    &mut stream,
                    200,
                    &format!(
                        "Content-Type: application/x-tar\r\nContent-Length: {}\r\nConnection: close\r\n",
                        spool.metadata()?.len()
                    ),
                )?;
                io::copy(&mut spool, &mut stream)?;
                break;
            }
            Ok(Action::ContainerExport(item)) => {
                let source = super::workload_copy::archive_handle(&item).and_then(|handle| {
                    owner
                        .scoped_peer()?
                        .container_archive(&handle, false)
                        .map_err(Rejected::guest)
                });
                let mut source = match source {
                    Ok(source) => source,
                    Err(Rejected(status, message)) => {
                        Reply::json(status, json!({"message":message})).send(
                            &mut stream,
                            false,
                            close,
                        )?;
                        if close {
                            break;
                        }
                        continue;
                    }
                };
                header(
                    &mut stream,
                    200,
                    "Connection: close\r\nTransfer-Encoding: chunked\r\nContent-Type: application/x-tar\r\n",
                )?;
                use conjet_launch_service::wire::{EXEC_STREAM_CHUNK, read_exec_stream};
                let mut buffer = [0; EXEC_STREAM_CHUNK];
                loop {
                    let (kind, count) = read_exec_stream(&mut source, &mut buffer)?;
                    match kind {
                        1 => send_log_chunk(&mut stream, true, 1, &buffer[..count])?,
                        4 if buffer[0] == 0 => {
                            stream.write_all(b"0\r\n\r\n")?;
                            break;
                        }
                        _ => {
                            return Err(io::Error::other(
                                "native container export did not complete",
                            ));
                        }
                    }
                }
                break;
            }
            Ok(Action::WorkloadArchive(stat, mut spool)) => {
                let bytes = spool
                    .as_ref()
                    .map(File::metadata)
                    .transpose()?
                    .map_or(0, |info| info.len());
                header(
                    &mut stream,
                    200,
                    &format!(
                        "Content-Type: application/x-tar\r\nContent-Length: {bytes}\r\nX-Docker-Container-Path-Stat: {stat}\r\nConnection: close\r\n"
                    ),
                )?;
                if let Some(spool) = &mut spool {
                    io::copy(spool, &mut stream)?;
                }
                break;
            }
            Err(Rejected(status, message)) => Reply::json(status, json!({"message":message}))
                .send(&mut stream, request.method == "HEAD", close)?,
            Ok(Action::Wait(item, condition, generation)) => {
                wait(&item, &condition, generation, &mut stream)?;
                break;
            }
            Ok(Action::Attach {
                item,
                streams,
                generation,
                stdin,
                detach,
                cursors,
                websocket,
            }) => {
                let _input = if stdin {
                    match item.input_attachment.try_lock() {
                        Ok(input) => Some(input),
                        Err(_) => {
                            Reply::json(
                                409,
                                json!({"message":"native workload input already has an attachment"}),
                            ).send(&mut stream, false, true)?;
                            break;
                        }
                    }
                } else {
                    None
                };
                if let Some(accept) = websocket {
                    header(
                        &mut stream,
                        101,
                        &format!(
                            "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n"
                        ),
                    )?;
                    let socket = super::websocket::Socket::new(reader)?;
                    std::thread::scope(|tasks| -> io::Result<()> {
                        let channel = stream.try_clone()?;
                        let input = tasks.spawn({
                            let socket = &socket;
                            let item = &item;
                            move || {
                                let mut reader = socket.reader();
                                let outcome = if stdin {
                                    let result = super::workload_input::relay(
                                        owner,
                                        item,
                                        generation,
                                        &mut reader,
                                        detach.as_deref(),
                                        || client_disconnected(&channel),
                                    );
                                    if matches!(result, Ok(true)) {
                                        let _ = socket.close();
                                    }
                                    if matches!(result, Ok(false)) && !reader.ended {
                                        return Ok(());
                                    }
                                    result.map(|_| ())
                                } else {
                                    super::websocket::consume(reader)
                                };
                                let _ = channel.shutdown(Shutdown::Both);
                                item.changed.notify_all();
                                outcome
                            }
                        });
                        let output = output_frames(
                            &item,
                            streams,
                            generation,
                            true,
                            None,
                            cursors,
                            || client_disconnected(&stream),
                            |_, bytes| socket.send(bytes),
                        );
                        let _ = socket.close();
                        let _ = stream.shutdown(Shutdown::Read);
                        let received = input.join().map_err(|_| {
                            io::Error::other("native WebSocket input worker stopped")
                        })?;
                        output.and(received)
                    })?;
                } else if stdin {
                    reader
                        .get_ref()
                        .set_read_timeout(Some(Duration::from_millis(250)))?;
                    let channel = reader.get_ref().try_clone()?;
                    std::thread::scope(|tasks| -> io::Result<()> {
                        let input = tasks.spawn(|| {
                            let outcome = super::workload_input::relay(
                                owner,
                                &item,
                                generation,
                                reader,
                                detach.as_deref(),
                                || client_disconnected(&channel),
                            );
                            if matches!(outcome, Ok(true)) {
                                let _ = channel.shutdown(Shutdown::Both);
                                item.changed.notify_all();
                            }
                            outcome
                        });
                        let output = attach(&item, streams, generation, cursors, &mut stream);
                        let _ = stream.shutdown(Shutdown::Read);
                        let sent = input
                            .join()
                            .map_err(|_| io::Error::other("native input worker stopped"))?;
                        if matches!(sent, Ok(true)) {
                            return Ok(());
                        }
                        output?;
                        if let Err(error) = sent {
                            if item.container.config["Tty"] == true {
                                stream.write_all(error.to_string().as_bytes())?;
                            } else {
                                send_frame(&mut stream, 3, error.to_string().as_bytes())?;
                            }
                        }
                        Ok(())
                    })?;
                } else {
                    attach(&item, streams, generation, cursors, &mut stream)?;
                }
                break;
            }
            Ok(Action::Logs(item, streams, generation, follow, tail)) => {
                header(
                    &mut stream,
                    200,
                    &format!(
                        "Connection: close\r\nTransfer-Encoding: chunked\r\nContent-Type: {}\r\n",
                        output_type(&item)
                    ),
                )?;
                let peer = stream.try_clone()?;
                let tty = item.container.config["Tty"] == true;
                output_frames(
                    &item,
                    streams,
                    generation,
                    follow,
                    tail,
                    [0; 2],
                    || client_disconnected(&peer),
                    |kind, data| send_log_chunk(&mut stream, tty, kind, data),
                )?;
                stream.write_all(b"0\r\n\r\n")?;
                break;
            }
            Ok(Action::Events(subscription)) => {
                header(
                    &mut stream,
                    200,
                    "Connection: close\r\nContent-Type: application/json\r\n",
                )?;
                subscription.stream(owner, &mut stream)?;
                break;
            }
            Ok(Action::Exec(entry, start)) => {
                let (status, connection) = if request.tcp_upgrade {
                    (101, "Connection: Upgrade\r\nUpgrade: tcp\r\n")
                } else {
                    (200, "Connection: close\r\n")
                };
                let stream_type = if entry.tty() { "raw" } else { "multiplexed" };
                let sent = header(
                    &mut stream,
                    status,
                    &format!(
                        "{connection}Content-Type: application/vnd.docker.{stream_type}-stream\r\n"
                    ),
                );
                if let Err(error) = sent {
                    if matches!(start, super::exec::Start::Run(..)) {
                        entry.fail("native exec client disconnected before start".into());
                    }
                    return Err(error);
                }
                let (handle, size) = match start {
                    super::exec::Start::Run(handle, size) => (handle, size),
                    super::exec::Start::AlreadyStarted(message) => {
                        // Docker commits the response before checking whether a
                        // non-detached exec already ran, then reports it in stdout.
                        if entry.tty() {
                            stream.write_all(message.as_bytes())?;
                        } else {
                            send_frame(&mut stream, 1, message.as_bytes())?;
                        }
                        break;
                    }
                };
                if !entry.tty() || entry.stdin() || request.tcp_upgrade {
                    if let Err(error) =
                        entry.run_stream(owner, &handle, size, &mut reader, &mut stream)
                    {
                        if entry.tty() {
                            stream.write_all(error.to_string().as_bytes())?;
                        } else {
                            send_frame(&mut stream, 3, error.to_string().as_bytes())?;
                        }
                    }
                    break;
                }
                // Upgrade clients switch readers at the header boundary. Write
                // the handshake before starting the guest process, as Docker does.
                let result = entry.run(owner, handle, size);
                if entry.tty() {
                    stream.write_all(&result.output[0])?;
                    if let Some(error) = result.error {
                        stream.write_all(error.as_bytes())?;
                    }
                } else {
                    for (index, data) in result.output.into_iter().enumerate() {
                        if !data.is_empty() {
                            send_frame(&mut stream, index as u8 + 1, &data)?;
                        }
                    }
                    if let Some(error) = result.error {
                        send_frame(&mut stream, 3, error.as_bytes())?;
                    }
                }
                break;
            }
        }
        if close {
            break;
        }
    }
    stream.shutdown(Shutdown::Write)
}
