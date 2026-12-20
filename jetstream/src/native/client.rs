use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context};
use base64::Engine;
use clap::{Args, ValueEnum};
use conjet_launch_service::handshake::{hex, host, random, unhex, Key};
use conjet_launch_service::socket::{read_key, Stream};
use conjet_launch_service::spec::{
    ExecOverrides, LaunchRequest, LaunchSpec, NATIVE_LIMITS, WORKLOAD_GID, WORKLOAD_UID,
};
use conjet_launch_service::wire::{
    ExecConsole, Frame, Kind, RequestId, WireError, COPY_DOWNLOAD_CAPABILITY, COPY_LIMIT,
    COPY_UPLOAD_CAPABILITY, HEALTH_TIMEOUT_OUTPUT_CAPABILITY, IMAGE_BUDGET_MS, LAYER_BUDGET_MS,
    LAYER_IMAGE_BUDGET_CAPABILITY,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::session::{Identity, ENDPOINT, KEY, LOCK, MANIFEST};

#[derive(Debug, Args)]
pub(super) struct Target {
    /// Private directory printed by the foreground session.
    #[arg(long)]
    session: PathBuf,
    /// Deadline for the operation, followed by bounded cleanup if it times out.
    #[arg(long, default_value_t = 3000, value_parser = clap::value_parser!(u64).range(100..=30000))]
    timeout_ms: u64,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(super) enum Pressure {
    On,
    Off,
}

pub(super) enum Operation {
    Run,
    Prepare,
    Claim(String),
    Status,
    Cancel(String),
    Memory(Option<Pressure>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Handle {
    boot_id: String,
    workload_id: String,
}

impl Handle {
    fn parse(token: &str) -> anyhow::Result<Self> {
        let (boot_id, workload_id) = token.split_once('.').context("invalid workload token")?;
        unhex::<16>(boot_id).context("invalid token generation")?;
        unhex::<16>(workload_id).context("invalid workload ID")?;
        Ok(Self {
            boot_id: boot_id.into(),
            workload_id: workload_id.into(),
        })
    }

    fn token(&self) -> String {
        format!("{}.{}", self.boot_id, self.workload_id)
    }
}

pub(super) struct Connection {
    pub(super) boot: String,
    pub(super) oci: bool,
    pub(super) mapped_ids: bool,
    pub(super) pending_watch: bool,
    pub(super) copy_download: bool,
    pub(super) copy_upload: bool,
    pub(super) large_image_chunks: bool,
    pub(super) binary_image_upload: bool,
    pub(super) layer_store: bool,
    pub(super) streamed_layers: bool,
    layer_image_budget: bool,
    pub(super) health_timeout_output: bool,
    pub(super) service_cache_observation: bool,
    stream: Stream,
}

fn read_copy_download(
    mut stream: impl Read,
    id: RequestId,
    size: u64,
    output: &mut impl Write,
) -> anyhow::Result<()> {
    let start: Value = Frame::read(&mut stream)?.expect(Kind::CopyDownload, id)?;
    ensure!(
        start["size"].as_u64() == Some(size),
        "invalid archive download size"
    );
    ensure!(
        io::copy(&mut (&mut stream).take(size), output)? == size,
        "incomplete archive download"
    );
    let end: Value = Frame::read(stream)?.expect(Kind::CopyDownload, id)?;
    ensure!(
        end["copied"].as_u64() == Some(size),
        "invalid archive download acknowledgement"
    );
    Ok(())
}

fn transfer_image_chunk(
    stream: &mut (impl Read + Write),
    id: RequestId,
    request: &conjet_launch_service::wire::ImageUpload,
    bytes: &[u8],
) -> anyhow::Result<Value> {
    ensure!(
        request.valid() && request.length == bytes.len(),
        "invalid image upload bounds"
    );
    let ready_span = super::docker::timing::Span::new(&request.transfer, 0, "upload_staging_ack");
    Frame::write(&mut *stream, Kind::ImageUpload, id, request)?;
    let ready: Value =
        Frame::read_reply(&mut *stream, Kind::ImageUpload, id, "image upload staging")?;
    ensure!(
        ready["offset"].as_u64() == Some(request.offset),
        "invalid image upload staging acknowledgement"
    );
    drop(ready_span);
    let payload = super::docker::timing::Span::new(&request.transfer, 0, "upload_payload_write")
        .bytes(bytes.len() as u64);
    stream.write_all(bytes)?;
    drop(payload);
    let _completion =
        super::docker::timing::Span::new(&request.transfer, 0, "upload_completion_ack");
    let reply: Value = Frame::read_reply(stream, Kind::ImageUpload, id, "image upload completion")?;
    ensure!(
        reply["offset"].as_u64() == request.offset.checked_add(request.length as u64),
        "invalid image upload completion acknowledgement"
    );
    Ok(reply)
}

// A checkpoint may copy a whole parent tree even if this layer is tiny.
// Share the existing absolute image deadline instead of multiplying it by depth.
fn layer_budget(remaining: Duration, extended: bool) -> anyhow::Result<u64> {
    let limit = if extended {
        IMAGE_BUDGET_MS
    } else {
        LAYER_BUDGET_MS
    };
    let available = remaining.as_millis().min(IMAGE_BUDGET_MS as u128) as u64;
    ensure!(available > 0, "layer stream deadline elapsed");
    // Leave room for a correlated rejection even when the guest runs out of time.
    Ok((available - (available / 10).min(1000)).min(limit))
}

fn transfer_layer_stream(
    stream: &mut (impl Read + Write),
    id: RequestId,
    request: &conjet_launch_service::wire::LayerPrepare,
    expected_chain: &str,
    file: &mut impl Read,
    size: u64,
) -> anyhow::Result<Value> {
    ensure!(
        request.valid() && size > 0 && size <= conjet_launch_service::oci::packed::BYTE_LIMIT,
        "invalid streamed preparation bounds"
    );

    Frame::write(&mut *stream, Kind::LayerPrepare, id, request)?;
    let ready: Value =
        Frame::read_reply(&mut *stream, Kind::LayerPrepare, id, "layer stream staging")?;
    ensure!(
        ready["chain"] == expected_chain,
        "streamed layer staging identity differs"
    );
    match ready["state"].as_str() {
        Some("prepared") => return Ok(ready),
        Some("local") => ensure!(ready["size"] == 0, "invalid local layer staging reply"),
        Some("ready") => {
            ensure!(
                ready["size"].as_u64() == Some(size),
                "streamed layer staging size differs"
            );
            let payload =
                super::docker::timing::Span::new(expected_chain, 0, "stream_payload_send")
                    .bytes(size);
            // The guest report includes a connection prefix plus this exact wire ID.
            // Join by the unique suffix within the enclosing host create lineage.
            let correlation = if super::docker::timing::profiling() {
                format!("stream-request:{}", hex(&id))
            } else {
                String::new()
            };
            let detail = super::docker::timing::Detail::new(&correlation);
            let phase = conjet_launch_service::startup_profile::Span::new(
                "stream_payload_io",
                expected_chain,
                false,
            );
            send_layer_payload(stream, file, size)?;
            phase.success(size);
            detail.success();
            drop(payload);
        }
        _ => bail!("invalid streamed preparation staging state"),
    }
    let _completion = super::docker::timing::Span::new(expected_chain, 0, "stream_verified_ack");
    let reply: Value = Frame::read_reply(
        &mut *stream,
        Kind::LayerPrepare,
        id,
        "verified layer completion",
    )?;
    ensure!(
        reply["state"] == "prepared" && reply["chain"] == expected_chain,
        "invalid streamed preparation acknowledgement"
    );
    Ok(reply)
}

fn send_layer_payload(
    stream: &mut impl Write,
    file: &mut impl Read,
    size: u64,
) -> anyhow::Result<()> {
    use conjet_launch_service::startup_profile::Operation;
    let mut buffer = [0; conjet_launch_service::wire::LAYER_STREAM_BUFFER];
    let mut sent = 0;
    while sent < size {
        let length = (size - sent).min(buffer.len() as u64) as usize;
        let reading = Operation::new("stream_source_read");
        file.read_exact(&mut buffer[..length])
            .with_context(|| format!("layer source read failed after {sent}/{size} bytes"))?;
        reading.success(length as u64);
        let writing = Operation::new("stream_socket_write");
        stream
            .write_all(&buffer[..length])
            .with_context(|| format!("layer payload send failed after {sent}/{size} bytes"))?;
        writing.success(length as u64);
        sent += length as u64;
    }
    Ok(())
}

#[cfg(test)]
mod image_upload_tests {
    use super::*;
    use std::io::Cursor;
    struct Duplex {
        replies: Cursor<Vec<u8>>,
        sent: Vec<u8>,
    }
    impl Read for Duplex {
        fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
            self.replies.read(data)
        }
    }
    impl Write for Duplex {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.sent.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    #[test]
    fn stream_io_aggregates_are_bounded_and_failures_remain_visible() {
        use conjet_launch_service::startup_profile::{Scope, Span};
        let bytes = vec![37; 3 * conjet_launch_service::wire::LAYER_STREAM_BUFFER + 17];
        let scope = Scope::start(true, "stream-io-test".into());
        let phase = Span::new("stream_payload_io", "test", false);
        let mut source = Cursor::new(&bytes);
        let mut output = Vec::new();
        send_layer_payload(&mut output, &mut source, bytes.len() as u64 - 1).unwrap();
        phase.success(output.len() as u64);
        let report = scope.finish(true).unwrap();
        assert_eq!(output, bytes[..bytes.len() - 1]);
        assert_eq!(source.position(), output.len() as u64);
        assert_eq!(report.rows.len(), 3);
        for stage in ["stream_source_read", "stream_socket_write"] {
            let row = report.rows.iter().find(|r| r.stage == stage).unwrap();
            assert_eq!(row.count, 4);
            assert_eq!(row.bytes, output.len() as u64);
            assert_eq!(row.failed, 0);
            assert!(row.cpu_ns.is_some());
        }
        let scope = Scope::start(true, "stream-read-failure".into());
        assert!(send_layer_payload(&mut Vec::new(), &mut Cursor::new(b"short"), 100).is_err());
        let report = scope.finish(false).unwrap();
        assert_eq!(report.rows.len(), 1);
        assert_eq!(report.rows[0].stage, "stream_source_read");
        assert_eq!(report.rows[0].failed, 1);
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "injected"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let scope = Scope::start(true, "stream-write-failure".into());
        assert!(send_layer_payload(&mut Broken, &mut Cursor::new(b"abc"), 3).is_err());
        let report = scope.finish(false).unwrap();
        assert_eq!(
            report
                .rows
                .iter()
                .find(|r| r.stage == "stream_socket_write")
                .unwrap()
                .failed,
            1
        );
    }

    #[test]
    fn negotiated_layer_budget_shares_one_deadline_and_reserves_reply_time() {
        let remaining = Duration::from_secs(70);
        assert_eq!(layer_budget(remaining, false).unwrap(), 30_000);
        assert_eq!(layer_budget(remaining, true).unwrap(), 69_000);
        assert_eq!(
            layer_budget(Duration::from_secs(600), true).unwrap(),
            179_000
        );
        assert_eq!(layer_budget(Duration::from_millis(10), true).unwrap(), 9);
        assert!(layer_budget(Duration::ZERO, true).is_err());
    }

    #[test]
    fn streamed_layer_requires_correlated_staging_and_verified_completion() {
        let chain = format!("sha256:{}", "b".repeat(64));
        let request = conjet_launch_service::wire::LayerPrepare {
            boot_id: "c".repeat(32),
            manifest: format!("sha256:{}", "a".repeat(64)),
            index: 0,
            budget_ms: 1000,
            image_budget: false,
            profile: false,
        };
        for fault in 0..10 {
            let id = [1; 16];
            let mut replies = Vec::new();
            let state = match fault {
                6 => "bad",
                7 => "local",
                8 => "prepared",
                _ => "ready",
            };
            Frame::write(&mut replies, Kind::LayerPrepare, if fault == 9 { [2;16] } else { id }, &json!({"state":state,"chain":if fault == 1 { "wrong" } else { &chain }, "size":if fault==2 {4} else if fault==7 {0} else {3}})).unwrap();
            if fault != 3 && fault != 8 {
                Frame::write(
                    &mut replies,
                    Kind::LayerPrepare,
                    if fault == 4 { [2; 16] } else { id },
                    &json!({"state":"prepared","chain":if fault == 5 { "wrong" } else { &chain }}),
                )
                .unwrap();
            }
            let mut duplex = Duplex {
                replies: Cursor::new(replies),
                sent: Vec::new(),
            };
            let result = transfer_layer_stream(
                &mut duplex,
                id,
                &request,
                &chain,
                &mut Cursor::new(b"abc"),
                3,
            );
            assert_eq!(result.is_ok(), matches!(fault, 0 | 7 | 8), "fault {fault}");
            if fault == 3 {
                let diagnostic = format!("{:#}", result.as_ref().unwrap_err());
                assert!(diagnostic.contains("verified layer completion"));
                assert!(diagnostic.contains("request=01010101010101010101010101010101"));
                assert!(diagnostic.contains("0/28 bytes"));
            }
            let mut sent = Cursor::new(duplex.sent);
            let _: conjet_launch_service::wire::LayerPrepare = Frame::read(&mut sent)
                .unwrap()
                .expect(Kind::LayerPrepare, id)
                .unwrap();
            let mut bytes = Vec::new();
            sent.read_to_end(&mut bytes).unwrap();
            assert_eq!(
                bytes.as_slice(),
                if matches!(fault, 0 | 3 | 4 | 5) {
                    b"abc".as_slice()
                } else {
                    b"".as_slice()
                }
            );
        }
    }

    #[test]
    fn binary_upload_preserves_bytes_and_requires_both_correlated_acknowledgements() {
        use conjet_launch_service::wire::{ImageUpload, IMAGE_UPLOAD_LIMIT};
        let bytes: Vec<u8> = (0..IMAGE_UPLOAD_LIMIT).map(|n| n as u8).collect();
        let request = ImageUpload {
            boot_id: "a".repeat(32),
            transfer: "b".repeat(32),
            offset: 17,
            length: bytes.len(),
            budget_ms: 1000,
        };
        for fault in 0..5 {
            let id = [1; 16];
            let mut replies = Vec::new();
            Frame::write(
                &mut replies,
                Kind::ImageUpload,
                if fault == 1 { [2; 16] } else { id },
                &json!({"offset":if fault==2 {0} else {17}}),
            )
            .unwrap();
            if fault != 3 {
                Frame::write(
                    &mut replies,
                    Kind::ImageUpload,
                    id,
                    &json!({"offset":17+bytes.len()-usize::from(fault==4)}),
                )
                .unwrap();
            }
            let mut stream = Duplex {
                replies: Cursor::new(replies),
                sent: Vec::new(),
            };
            let result = transfer_image_chunk(&mut stream, id, &request, &bytes);
            assert_eq!(result.is_ok(), fault == 0);
            if fault == 3 {
                let diagnostic = format!("{:#}", result.as_ref().unwrap_err());
                assert!(diagnostic.contains("image upload completion"));
                assert!(diagnostic.contains("request=01010101010101010101010101010101"));
                assert!(diagnostic.contains("0/28 bytes"));
            }
            let mut sent = Cursor::new(stream.sent);
            let header: ImageUpload = Frame::read(&mut sent)
                .unwrap()
                .expect(Kind::ImageUpload, id)
                .unwrap();
            assert_eq!(header.length, bytes.len());
            let mut body = Vec::new();
            sent.read_to_end(&mut body).unwrap();
            if matches!(fault, 1 | 2) {
                assert!(body.is_empty());
            } else {
                assert_eq!(body, bytes);
            }
        }
    }
}

impl Connection {
    pub(super) fn cancellation_stream(&self) -> io::Result<Stream> {
        self.stream.try_clone()
    }

    pub(super) fn poll_host_gateway(&mut self) -> anyhow::Result<Option<std::net::SocketAddr>> {
        let response = self.exchange(
            Kind::HostGateway,
            Kind::HostGateway,
            &json!({}),
            Duration::from_millis(500),
        )?;
        if response == json!({"accepted":false}) {
            return Ok(None);
        }
        ensure!(
            response["accepted"] == true,
            "invalid host gateway acknowledgement"
        );
        let port = response["port"]
            .as_u64()
            .and_then(|value| u16::try_from(value).ok())
            .filter(|port| *port != 0)
            .context("invalid host gateway port")?;
        let origin = match response["family"].as_u64() {
            Some(4) => std::net::Ipv4Addr::LOCALHOST.into(),
            Some(6) => std::net::Ipv6Addr::LOCALHOST.into(),
            _ => anyhow::bail!("invalid host gateway address family"),
        };
        Ok(Some(std::net::SocketAddr::new(origin, port)))
    }

    pub(super) fn into_host_gateway(mut self) -> Stream {
        self.stream.deadline(None);
        self.stream
    }

    pub(super) fn poll_build_registry(&mut self) -> anyhow::Result<bool> {
        let result = self.exchange(
            Kind::BuildRegistry,
            Kind::BuildRegistry,
            &json!({"boot_id":self.boot.clone()}),
            Duration::from_secs(2),
        );
        match result {
            Ok(response) if response["connected"] == true => Ok(true),
            Err(WireError::PeerError(code)) if matches!(code.as_str(), "not_found" | "busy") => {
                Ok(false)
            }
            Err(error) => Err(error.into()),
            _ => anyhow::bail!("invalid BuildKit registry connection acknowledgement"),
        }
    }

    pub(super) fn into_build_registry(mut self) -> Stream {
        self.stream
            .deadline(Some(Instant::now() + Duration::from_secs(180)));
        self.stream
    }

    pub(super) fn open(directory: &Path, identity: &Identity, key: &Key) -> anyhow::Result<Self> {
        // The guest bounds concurrent transport workers. A just-closed peer
        // can still occupy a slot when the next socket makes its handshake.
        // Retry only a connection closed before any operation was sent.
        for delay in [20, 50, 100] {
            match Self::open_once(directory, identity, key) {
                Err(error) if transient_open(&error) => {
                    std::thread::sleep(Duration::from_millis(delay));
                }
                result => return result,
            }
        }
        Self::open_once(directory, identity, key)
    }

    fn open_once(directory: &Path, identity: &Identity, key: &Key) -> anyhow::Result<Self> {
        let unix = UnixStream::connect(directory.join(ENDPOINT))?;
        let mut pid: libc::pid_t = 0;
        let mut size = std::mem::size_of_val(&pid) as libc::socklen_t;
        // LOCAL_PEERPID is provided by the kernel for the connected socket.
        let result = unsafe {
            libc::getsockopt(
                unix.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut size,
            )
        };
        ensure!(
            result == 0
                && pid > 0
                && pid == identity.pid
                && size as usize == std::mem::size_of_val(&pid),
            "native session peer PID mismatch"
        );
        let mut stream = Stream::unix(unix, None)?;
        stream.deadline(Some(Instant::now() + Duration::from_secs(1)));
        let hello = host(&mut stream, key)?;
        let oci = hello
            .capabilities
            .iter()
            .any(|value| value == "native_oci_arm64_v1");
        ensure!(
            oci || hello
                .capabilities
                .iter()
                .any(|value| value == "native_static_arm64_v1"),
            "peer lacks the experimental native protocol"
        );
        Ok(Self {
            boot: hello.boot_id,
            oci,
            mapped_ids: hello
                .capabilities
                .iter()
                .any(|value| value == conjet_launch_service::spec::MAPPED_IDS_CAPABILITY),
            pending_watch: hello.capabilities.iter().any(|value| {
                value == conjet_launch_service::core_admission::PENDING_WATCH_CAPABILITY
            }),
            copy_download: hello
                .capabilities
                .iter()
                .any(|value| value == COPY_DOWNLOAD_CAPABILITY),
            streamed_layers: hello
                .capabilities
                .iter()
                .any(|value| value == conjet_launch_service::wire::LAYER_PREPARE_CAPABILITY),
            layer_image_budget: hello
                .capabilities
                .iter()
                .any(|value| value == LAYER_IMAGE_BUDGET_CAPABILITY),
            layer_store: hello
                .capabilities
                .iter()
                .any(|value| value == conjet_launch_service::layer_store::CAPABILITY),
            binary_image_upload: hello
                .capabilities
                .iter()
                .any(|value| value == conjet_launch_service::wire::IMAGE_UPLOAD_CAPABILITY),
            large_image_chunks: hello
                .capabilities
                .iter()
                .any(|value| value == conjet_launch_service::wire::IMAGE_CHUNK_CAPABILITY),
            copy_upload: hello
                .capabilities
                .iter()
                .any(|value| value == COPY_UPLOAD_CAPABILITY),
            service_cache_observation: hello
                .capabilities
                .iter()
                .any(|v| v == conjet_launch_service::wire::SERVICE_CACHE_CAPABILITY),
            health_timeout_output: hello
                .capabilities
                .iter()
                .any(|value| value == HEALTH_TIMEOUT_OUTPUT_CAPABILITY),
            stream,
        })
    }

    pub(super) fn exchange(
        &mut self,
        kind: Kind,
        response: Kind,
        body: &impl Serialize,
        timeout: Duration,
    ) -> Result<Value, WireError> {
        self.stream.deadline(Some(Instant::now() + timeout));
        let id = random()?;
        Frame::write(&mut self.stream, kind, id, body)?;
        Frame::read_reply(&mut self.stream, response, id, "guest RPC reply")
    }

    pub(super) fn prepare_layer_stream(
        &mut self,
        manifest: &str,
        index: usize,
        expected_chain: &str,
        file: &mut impl Read,
        size: u64,
        deadline: Instant,
    ) -> anyhow::Result<Value> {
        ensure!(
            self.streamed_layers,
            "peer has no verified layer stream capability"
        );
        let now = Instant::now();
        let budget_ms = layer_budget(
            deadline.saturating_duration_since(now),
            self.layer_image_budget,
        )?;
        let request = conjet_launch_service::wire::LayerPrepare {
            boot_id: self.boot.clone(),
            manifest: manifest.to_owned(),
            index,
            budget_ms,
            image_budget: budget_ms > LAYER_BUDGET_MS,
            profile: super::docker::timing::profiling(),
        };
        self.stream.deadline(Some(
            deadline.min(now + Duration::from_millis(budget_ms + 1000)),
        ));
        let result = transfer_layer_stream(
            &mut self.stream,
            random()?,
            &request,
            expected_chain,
            file,
            size,
        );
        if result.is_err() {
            self.disconnect();
        }
        result.with_context(|| {
            format!(
                "layer {} ({} bytes, {} ms elapsed, {} ms budget)",
                index + 1,
                size,
                now.elapsed().as_millis(),
                budget_ms
            )
        })
    }

    pub(super) fn upload_image_chunk(
        &mut self,
        transfer: &str,
        offset: u64,
        bytes: &[u8],
    ) -> anyhow::Result<Value> {
        let request = conjet_launch_service::wire::ImageUpload {
            boot_id: self.boot.clone(),
            transfer: transfer.to_owned(),
            offset,
            length: bytes.len(),
            budget_ms: 1000,
        };
        ensure!(
            self.binary_image_upload && request.valid(),
            "unsupported image upload bounds"
        );
        self.stream
            .deadline(Some(Instant::now() + Duration::from_secs(2)));
        transfer_image_chunk(&mut self.stream, random()?, &request, bytes)
    }

    pub(super) fn disconnect(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    pub(super) fn container_archive(
        mut self,
        handle: &Value,
        commit: bool,
    ) -> anyhow::Result<Stream> {
        let deadline = Instant::now() + Duration::from_secs(32);
        let result = self.exchange(
            Kind::ContainerExport,
            Kind::ContainerExport,
            &json!({"handle":handle,"budget_ms":30000,"commit":commit}),
            Duration::from_secs(2),
        )?;
        ensure!(
            result["accepted"] == true,
            "invalid container export acknowledgement"
        );
        self.stream.deadline(Some(deadline));
        Ok(self.stream)
    }

    pub(super) fn copy_download(
        &mut self,
        request: &Value,
        size: u64,
        output: &mut impl Write,
    ) -> anyhow::Result<()> {
        ensure!(
            self.copy_download && size <= COPY_LIMIT,
            "unsupported copy download"
        );
        self.stream
            .deadline(Some(Instant::now() + Duration::from_secs(30)));
        let id = random()?;
        Frame::write(&mut self.stream, Kind::CopyDownload, id, request)?;
        read_copy_download(&mut self.stream, id, size, output)
    }

    pub(super) fn copy_upload(
        &mut self,
        request: &Value,
        size: u64,
        input: impl Read,
    ) -> anyhow::Result<()> {
        ensure!(
            self.copy_upload && size <= COPY_LIMIT,
            "unsupported copy upload"
        );
        self.stream
            .deadline(Some(Instant::now() + Duration::from_secs(30)));
        let id = random()?;
        Frame::write(&mut self.stream, Kind::CopyUpload, id, request)?;
        let ready: Value = Frame::read(&mut self.stream)?.expect(Kind::CopyUpload, id)?;
        ensure!(
            ready["offset"].as_u64() == Some(0),
            "invalid archive upload staging acknowledgement"
        );
        ensure!(
            io::copy(&mut input.take(size), &mut self.stream)? == size,
            "incomplete archive upload source"
        );
        Frame::write(
            &mut self.stream,
            Kind::CopyUpload,
            id,
            &json!({"commit":true}),
        )?;
        let done: Value = Frame::read(&mut self.stream)?.expect(Kind::CopyUpload, id)?;
        ensure!(
            done["offset"].as_u64() == Some(size),
            "invalid archive upload acknowledgement"
        );
        Ok(())
    }

    pub(super) fn inspect(&mut self) -> anyhow::Result<Value> {
        let status = self.exchange(
            Kind::Inspect,
            Kind::Inspect,
            &json!({"budget_ms":1000}),
            Duration::from_secs(2),
        )?;
        ensure!(
            status["boot_id"] == self.boot,
            "native guest generation changed"
        );
        Ok(status)
    }

    pub(super) fn dial(mut self, handle: &Value, port: u16) -> anyhow::Result<Stream> {
        let response = self.exchange(
            Kind::Dial,
            Kind::Dial,
            &json!({"handle":handle, "budget_ms":500, "port":port}),
            Duration::from_secs(2),
        )?;
        ensure!(
            response["connected"] == true,
            "invalid native TCP acknowledgement"
        );
        self.stream.deadline(None);
        Ok(self.stream)
    }

    pub(super) fn dial_datagram(mut self, handle: &Value, port: u16) -> anyhow::Result<Stream> {
        let reply = self.exchange(
            Kind::DialDatagram,
            Kind::DialDatagram,
            &json!({"handle":handle, "budget_ms":500, "port":port}),
            Duration::from_secs(2),
        )?;
        ensure!(
            reply["connected"] == true,
            "invalid native UDP acknowledgement"
        );
        self.stream.deadline(None);
        Ok(self.stream)
    }

    pub(super) fn exec_stream(
        mut self,
        handle: &Value,
        argv: &[String],
        overrides: &ExecOverrides,
        budget_ms: u64,
        console: Option<&ExecConsole>,
    ) -> anyhow::Result<Stream> {
        let deadline = (budget_ms != conjet_launch_service::wire::EXEC_STREAM_NO_DEADLINE)
            .then(|| Instant::now() + Duration::from_millis(budget_ms) + Duration::from_secs(5));
        let mut request = json!({"handle":handle,"argv":argv,"budget_ms":budget_ms});
        if !overrides.is_empty() {
            request["overrides"] = json!(overrides);
        }
        if let Some(console) = console {
            request["console"] = json!(console);
        }
        let response = self.exchange(
            Kind::ExecStream,
            Kind::ExecStream,
            &request,
            Duration::from_secs(2),
        )?;
        ensure!(
            response["attached"] == true,
            "invalid native exec stream acknowledgement"
        );
        self.stream.deadline(deadline);
        Ok(self.stream)
    }

    pub(super) fn bind(mut self, lease: &str, read_only: bool) -> anyhow::Result<Stream> {
        let reply = self.exchange(
            Kind::Bind,
            Kind::Bind,
            &json!({"boot_id":self.boot,"lease":lease,"read_only":read_only}),
            Duration::from_secs(5),
        )?;
        ensure!(
            reply["lease"] == lease,
            "invalid native bind lease acknowledgement"
        );
        self.stream.deadline(None);
        Ok(self.stream)
    }

    fn state(&mut self, kind: Kind, handle: &Handle) -> anyhow::Result<Value> {
        let state = self.exchange(
            kind,
            Kind::State,
            &json!({"handle":handle, "budget_ms":1000}),
            Duration::from_secs(2),
        )?;
        verify_state(&state, handle)?;
        Ok(state)
    }

    fn wait(
        &mut self,
        handle: &Handle,
        mut state: Value,
        ready: bool,
        deadline: Instant,
    ) -> anyhow::Result<Value> {
        loop {
            let phase = state["phase"].as_str().context("missing workload phase")?;
            if matches!(phase, "removed" | "cleanup_failed") || (ready && phase == "prepared_ready")
            {
                return Ok(state);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let budget_ms = remaining.as_millis().min(30_000) as u64;
            ensure!(budget_ms != 0, "operation deadline elapsed");
            let after = state["revision"]
                .as_u64()
                .context("missing workload revision")?;
            state = self.exchange(
                Kind::Wait,
                Kind::State,
                &json!({"handle":handle, "budget_ms":budget_ms, "after_revision":after}),
                remaining + Duration::from_millis(250),
            )?;
            verify_state(&state, handle)?;
        }
    }

    fn collect(&mut self, handle: &Handle, output: &str) -> anyhow::Result<Value> {
        let mut bytes = Vec::new();
        loop {
            let message = self.exchange(Kind::Output, Kind::OutputChunk,
                &json!({"handle":handle, "budget_ms":1000, "stream":output, "offset":bytes.len(), "max_bytes":8192}),
                Duration::from_secs(2))?;
            ensure!(
                message["offset"].as_u64() == Some(bytes.len() as u64),
                "invalid output offset"
            );
            let data = base64::engine::general_purpose::STANDARD
                .decode(message["data"].as_str().context("missing output data")?)?;
            let next = bytes.len() + data.len();
            ensure!(
                data.len() <= 8192
                    && next <= 65536
                    && message["next_offset"].as_u64() == Some(next as u64),
                "native output exceeded the protocol bounds"
            );
            bytes.extend(data);
            if message["eof"] == true {
                return Ok(json!({
                    "base64": base64::engine::general_purpose::STANDARD.encode(bytes),
                    "dropped_bytes": message["dropped_bytes"].as_u64().context("missing output loss count")?,
                }));
            }
            ensure!(
                next > message["offset"].as_u64().unwrap() as usize,
                "output cursor did not advance"
            );
        }
    }
}

fn transient_open(error: &anyhow::Error) -> bool {
    let io = match error.downcast_ref::<WireError>() {
        Some(WireError::Io(io)) => Some(io),
        Some(_) => None,
        None => error.downcast_ref::<io::Error>(),
    };
    io.is_some_and(|io| {
        matches!(
            io.kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::WouldBlock
        )
    })
}

#[cfg(test)]
mod connection_tests {
    use super::*;

    #[test]
    fn archive_download_requires_exact_bytes_and_correlated_completion() {
        let id = [7; 16];
        let payload = b"archive data";
        let size = payload.len() as u64;
        let mut response = Vec::new();
        Frame::write(&mut response, Kind::CopyDownload, id, &json!({"size":size})).unwrap();
        let header_len = response.len();
        response.extend_from_slice(payload);
        for partial in [&response[..header_len + 1], response.as_slice()] {
            assert!(read_copy_download(partial, id, size, &mut Vec::new()).is_err());
        }
        let mut wrong_id = response.clone();
        Frame::write(
            &mut wrong_id,
            Kind::CopyDownload,
            [8; 16],
            &json!({"copied":size}),
        )
        .unwrap();
        assert!(read_copy_download(wrong_id.as_slice(), id, size, &mut Vec::new()).is_err());
        let mut changed = response.clone();
        conjet_launch_service::wire::write_error(
            &mut changed,
            id,
            "archive_rejected",
            "native archive file changed",
        )
        .unwrap();
        let error = read_copy_download(changed.as_slice(), id, size, &mut Vec::new()).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<WireError>(),
            Some(WireError::PeerError(code)) if code == "archive_rejected"
        ));
        Frame::write(
            &mut response,
            Kind::CopyDownload,
            id,
            &json!({"copied":size}),
        )
        .unwrap();
        let mut output = Vec::new();
        read_copy_download(response.as_slice(), id, size, &mut output).unwrap();
        assert_eq!(output, payload);
    }

    #[test]
    fn retries_transport_closure_but_not_rejected_authentication() {
        let eof = WireError::Io(io::Error::from(io::ErrorKind::UnexpectedEof));
        assert!(transient_open(&eof.into()));
        let framed = Frame::read_reply::<Value>(&[][..], Kind::Image, [4; 16], "guest RPC reply")
            .unwrap_err();
        assert!(transient_open(&framed.into()));
        assert!(!transient_open(&WireError::Unauthorized.into()));
        assert!(!transient_open(&WireError::BadHeader.into()));
        assert!(!transient_open(
            &io::Error::from(io::ErrorKind::TimedOut).into()
        ));
    }
}

fn verify_state(state: &Value, expected: &Handle) -> anyhow::Result<()> {
    ensure!(
        state["handle"]["boot_id"] == expected.boot_id
            && state["handle"]["workload_id"] == expected.workload_id,
        "native workload identity changed"
    );
    Ok(())
}

pub(super) fn open_private(path: &Path) -> anyhow::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "invalid private native session file"
    );
    Ok(file)
}

pub(super) fn load(directory: &Path) -> anyhow::Result<(Identity, Key)> {
    let meta = directory.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "invalid private native session directory"
    );
    let identity: Identity =
        serde_json::from_reader(open_private(&directory.join(MANIFEST))?.take(2048))?;
    let key = read_key(&directory.join(KEY))?;
    Ok((identity, key))
}

pub(super) fn stop(directory: &Path) -> anyhow::Result<()> {
    let (identity, key) = load(directory)?;
    stop_with_identity(directory, &identity, &key)
}

pub(super) fn stop_with_identity(
    directory: &Path,
    identity: &Identity,
    key: &Key,
) -> anyhow::Result<()> {
    stop_peer(Connection::open(directory, identity, key)?)
}

pub(super) fn stop_peer(mut peer: Connection) -> anyhow::Result<()> {
    let ack = peer.exchange(
        Kind::Shutdown,
        Kind::ShutdownAck,
        &json!({"budget_ms":5000}),
        Duration::from_secs(6),
    )?;
    ensure!(
        ack["boot_id"] == peer.boot && ack["state"] == "stopped",
        "guest did not acknowledge drain"
    );
    Ok(())
}

pub(super) fn invoke(target: Target, op: Operation) -> anyhow::Result<()> {
    let (identity, key) = load(&target.session)?;
    let mut peer = Connection::open(&target.session, &identity, &key)?;
    let budget = Duration::from_millis(target.timeout_ms);
    match op {
        Operation::Status => {
            let mut status = peer.inspect()?;
            if let Some(handle) = status["workload"]["handle"].as_object() {
                let handle: Handle = serde_json::from_value(Value::Object(handle.clone()))?;
                status["workload"]["token"] = json!(handle.token());
            }
            emit("status", status)
        }
        Operation::Cancel(token) => {
            let handle = Handle::parse(&token)?;
            let state = peer.state(Kind::Cancel, &handle)?;
            let terminal = peer.wait(&handle, state, false, Instant::now() + budget)?;
            emit("cancel", terminal.clone())?;
            ensure!(terminal["cleanup"] == "complete", "guest cleanup failed");
            Ok(())
        }
        Operation::Memory(pressure) => {
            let observation = peer.exchange(
                Kind::Memory,
                Kind::Memory,
                &json!({
                    "boot_id": peer.boot, "budget_ms":target.timeout_ms,
                    "pressure":pressure.map(|value| matches!(value, Pressure::On)),
                }),
                budget,
            )?;
            emit("memory", observation)
        }
        Operation::Run | Operation::Prepare | Operation::Claim(_) => {
            ensure!(
                !peer.oci,
                "OCI launch requires an explicit process spec over the authenticated API"
            );
            let lock = open_private(&target.session.join(LOCK))?;
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::WouldBlock {
                    bail!("native admission busy; no request was sent");
                }
                return Err(error.into());
            }
            execute(&mut peer, &identity, &target, &key, op, budget)
        }
    }
}

fn emit(mode: &str, value: Value) -> anyhow::Result<()> {
    let mut out = std::io::stdout().lock();
    serde_json::to_writer(
        &mut out,
        &json!({"experimental":true, "owner":"native", "mode":mode, "result":value}),
    )?;
    writeln!(&mut out)?;
    Ok(())
}

fn execute(
    peer: &mut Connection,
    identity: &Identity,
    target: &Target,
    key: &Key,
    op: Operation,
    budget: Duration,
) -> anyhow::Result<()> {
    let spec = LaunchSpec {
        retained_layer: None,
        rootfs_read_only: false,
        shm_size_bytes: None,
        container_init: false,
        docker_resource_defaults: false,
        service_cgroup: false,
        docker_default_capabilities: false,
        docker_net_admin: false,
        syscall_denials: Vec::new(),
        memory_swap_disabled: false,
        open_files_limit: None,
        open_stdin: false,
        tty: false,
        redis_bootstrap: false,
        buildkit_worker: false,
        image_digest: identity.image_digest.clone(),
        argv: vec!["/bin/probe".into()],
        cwd: "/work".into(),
        env: vec![],
        uid: WORKLOAD_UID,
        gid: WORKLOAD_GID,
        account: None,
        namespaces: Default::default(),
        network: "none".into(),
        network_alias: None,
        secondary_network_alias: None,
        tertiary_network_alias: None,
        network_alias_project: None,
        bridge_ipam: None,
        additional_networks: Vec::new(),
        volume: None,
        volumes: Vec::new(),
        bind: None,
        binds: Vec::new(),
        tmpfs: Vec::new(),
        device_aliases: Vec::new(),
        build_snapshot: None,
        limits: NATIVE_LIMITS,
    };
    let started = Instant::now();
    let deadline = started + budget;
    let remaining = || -> anyhow::Result<(u64, Duration)> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let millis = remaining.as_millis() as u64;
        ensure!(millis != 0, "operation deadline elapsed before submission");
        Ok((millis, remaining))
    };
    let (mode, state) = match op {
        Operation::Claim(token) => {
            let handle = Handle::parse(&token)?;
            ensure!(
                handle.boot_id == peer.boot,
                "workload token belongs to another boot"
            );
            let (budget_ms, time) = remaining()?;
            let reply = peer.exchange(
                Kind::Claim,
                Kind::State,
                &json!({"handle":handle, "budget_ms":budget_ms, "spec":spec}),
                time,
            );
            ("prepared", admission(reply)?)
        }
        Operation::Run | Operation::Prepare => {
            let status = peer.inspect()?;
            ensure!(
                status["image_digest"] == identity.image_digest,
                "native guest image digest mismatch"
            );
            let sequence = status["last_sequence"]
                .as_u64()
                .and_then(|seq| seq.checked_add(1))
                .context("invalid native admission sequence")?;
            let prepared = matches!(op, Operation::Prepare);
            let (budget_ms, time) = remaining()?;
            let request = LaunchRequest {
                initial_files: Vec::new(),
                boot_id: peer.boot.clone(),
                sequence,
                operation_id: Some(hex(&random::<16>()?)),
                budget_ms,
                spec,
            };
            let reply = peer.exchange(
                if prepared {
                    Kind::Prepare
                } else {
                    Kind::Launch
                },
                Kind::State,
                &request,
                time,
            );
            (
                if prepared { "prepare" } else { "fresh" },
                admission(reply)?,
            )
        }
        _ => unreachable!("only workload operations allocate the admission lock"),
    };
    let handle: Handle = serde_json::from_value(state["handle"].clone())
        .context("missing admitted workload token")?;
    ensure!(
        handle.boot_id == peer.boot,
        "workload response has a different generation"
    );
    let wait = peer.wait(&handle, state, mode == "prepare", deadline);
    let state = match wait {
        Ok(state) => state,
        Err(error) => {
            // A request may have executed. Only inspect or cancel this exact handle.
            drop_recover(target, identity, key, &handle, budget)?;
            return Err(error.context(format!(
                "operation failed; verified cleanup of {}",
                handle.token()
            )));
        }
    };
    let mut result =
        json!({"token":handle.token(), "elapsed_ns":started.elapsed().as_nanos(), "state":state});
    if mode == "prepare" {
        emit(mode, result)?;
        ensure!(
            state["phase"] == "prepared_ready",
            "preparation produced no ready slot"
        );
    } else {
        if state["cleanup"] == "complete" {
            result["stdout"] = peer.collect(&handle, "stdout")?;
            result["stderr"] = peer.collect(&handle, "stderr")?;
        }
        emit(mode, result)?;
        ensure!(
            state["cleanup"] == "complete"
                && state["exec"] == "confirmed"
                && state["helper_failed"] == false
                && state["exit"] == json!({"code":0}),
            "workload did not complete successfully"
        );
    }
    Ok(())
}

fn admission(reply: Result<Value, WireError>) -> anyhow::Result<Value> {
    match reply {
        Ok(state) => Ok(state),
        Err(WireError::PeerError(code)) if code != "claim_indeterminate" => {
            Err(WireError::PeerError(code).into())
        }
        Err(error) => Err(error).context(
            "execution may have begun; inspect session status before taking further action",
        ),
    }
}

fn drop_recover(
    target: &Target,
    identity: &Identity,
    key: &Key,
    handle: &Handle,
    budget: Duration,
) -> anyhow::Result<()> {
    let recover = || -> anyhow::Result<()> {
        let mut recovery = Connection::open(&target.session, identity, key)?;
        ensure!(recovery.boot == handle.boot_id, "guest generation changed");
        let state = recovery.state(Kind::Cancel, handle)?;
        let terminal = recovery.wait(
            handle,
            state,
            false,
            Instant::now() + budget.max(Duration::from_secs(3)),
        )?;
        ensure!(
            terminal["cleanup"] == "complete",
            "cleanup did not complete"
        );
        Ok(())
    };
    recover().with_context(|| {
        format!(
            "execution may have begun; cleanup unverified for {}",
            handle.token()
        )
    })
}
