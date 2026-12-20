use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;

pub const VERSION: u8 = 1;
pub const MAX_PAYLOAD: usize = 16_384;
// Leave space for base64 expansion and the authenticated Image JSON envelope.
// Peers without this capability continue using the original 8 KiB writes.
pub const IMAGE_CHUNK_CAPABILITY: &str = "native_image_chunk_11k_v1";
pub const IMAGE_CHUNK_BYTES: usize = 11 * 1024;
// v2 assigns ImageUpload to 44; v1 used 41, now the released ProcessList ID.
// Negotiate the new capability so either older peer uses bounded JSON writes.
pub const IMAGE_UPLOAD_CAPABILITY: &str = "native_image_binary_4m_v2";
pub const IMAGE_UPLOAD_LIMIT: usize = 4 * 1024 * 1024;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageUpload {
    pub boot_id: String,
    pub transfer: String,
    pub offset: u64,
    pub length: usize,
    pub budget_ms: u64,
}

impl ImageUpload {
    pub fn valid(&self) -> bool {
        (1..=IMAGE_UPLOAD_LIMIT).contains(&self.length)
            && (1..=1000).contains(&self.budget_ms)
            && self.offset.checked_add(self.length as u64).is_some()
    }
}
pub const LAYER_PREPARE_CAPABILITY: &str = "native_verified_layer_stream_v1";
pub const LAYER_IMAGE_BUDGET_CAPABILITY: &str = "native_layer_image_budget_v1";
pub const LAYER_BUDGET_MS: u64 = 30_000;
pub const IMAGE_BUDGET_MS: u64 = 180_000;
pub const LAYER_STREAM_BUFFER: usize = 64 * 1024;
// Includes decoder history, bounded gzip optional headers, and payload scratch.
pub const LAYER_STREAM_RESERVATION: usize = 512 * 1024;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerPrepare {
    pub boot_id: String,
    pub manifest: String,
    pub index: usize,
    pub budget_ms: u64,
    // Omit the extension entirely for peers that only understand v1.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub image_budget: bool,
    pub profile: bool,
}
impl LayerPrepare {
    pub fn valid(&self) -> bool {
        let limit = if self.image_budget {
            IMAGE_BUDGET_MS
        } else {
            LAYER_BUDGET_MS
        };
        self.index < 64
            && (1..=limit).contains(&self.budget_ms)
            && self
                .manifest
                .strip_prefix("sha256:")
                .is_some_and(|value| crate::handshake::unhex::<32>(value).is_ok())
    }
}

pub const EXEC_OUTPUT_LIMIT: usize = 256 * 1024;
pub const EXEC_STDIN_LIMIT: usize = 4096;
pub const EXEC_STREAM_CHUNK: usize = 8192;
pub const EXEC_STREAM_BUDGET_MS: u64 = 30_000;
pub const EXEC_STREAM_NO_DEADLINE: u64 = 0;
// Only the verified BuildKit control command may request this session budget.
// Streamed execs with a PTY may instead run until the process exits.
pub const BUILDKIT_EXEC_BUDGET_MS: u64 = 3_600_000;
pub const EXEC_STREAM_INPUT: usize = 4096;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExecConsole {
    pub id: String,
    pub size: Option<[u16; 2]>,
}

#[derive(Deserialize, Serialize)]
pub struct TopProcess {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub command: String,
    pub arguments: String,
    pub state: String,
    pub cpu: u64,
    pub started: u64,
    pub cpu_seconds: u64,
    pub terminal: String,
}

#[derive(Deserialize, Serialize)]
pub struct CgroupUsage {
    pub cpu_ns: u64,
    pub system_ns: u64,
    pub cpus: u64,
    #[serde(default)]
    pub cpu_periods: u64,
    #[serde(default)]
    pub cpu_throttled_periods: u64,
    #[serde(default)]
    pub cpu_throttled_ns: u64,
    pub memory_bytes: u64,
    pub memory_limit: u64,
    pub inactive_file: u64,
    pub tasks: u64,
}
#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkloadControl {
    ReclaimBuildCache,
    ReclaimServiceCache,
    ReclaimIdleServiceCache,
    Freeze {
        frozen: bool,
    },
    Limits {
        limits: crate::spec::ResourceLimits,
        disable_swap: bool,
    },
}

pub const IMAGE_STORAGE_FULL: &str = "image_storage_full";
pub const LAYER_STORE_FULL: &str = "layer_store_full";
pub const COPY_LIMIT: u64 = 16 * 1024 * 1024;
pub const COPY_DOWNLOAD_CAPABILITY: &str = "native_copy_download_v1";
pub const COPY_UPLOAD_CAPABILITY: &str = "native_copy_upload_v1";
pub const SERVICE_CACHE_CAPABILITY: &str = "native_service_cache_observation_v1";
pub const HEALTH_TIMEOUT_OUTPUT_CAPABILITY: &str = "native_health_timeout_output_v1";
const HEADER_SIZE: usize = 28;
const MAGIC: [u8; 4] = *b"CJLS";

pub type RequestId = [u8; 16];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Kind {
    Hello = 1,
    Challenge = 2,
    Authenticate = 3,
    HelloAck = 4,
    Ping = 5,
    Pong = 6,
    Shutdown = 7,
    Launch = 8,
    Status = 9,
    Wait = 10,
    Cancel = 11,
    Output = 12,
    State = 13,
    OutputChunk = 14,
    Error = 15,
    ShutdownAck = 16,
    Prepare = 17,
    Claim = 18,
    Memory = 19,
    Inspect = 20,
    Image = 21,
    Exec = 22,
    Network = 23,
    Dial = 24,
    Volume = 25,
    BuildSnapshot = 26,
    BuildRuntime = 27,
    ExecOutput = 28,
    Copy = 29,
    Input = 30,
    Bind = 31,
    Account = 32,
    ExecStream = 33,
    BuildRegistry = 34,
    CopyDownload = 35,
    CopyUpload = 36,
    WorkloadControl = 37,
    ExecResize = 38,
    DialDatagram = 39,
    HostGateway = 40,
    ProcessList = 41,
    ContainerExport = 42,
    ImageCopy = 43,
    ImageUpload = 44,
    LayerPrepare = 45,
}

impl TryFrom<u8> for Kind {
    type Error = WireError;

    fn try_from(value: u8) -> Result<Self, WireError> {
        use Kind::*;
        match value {
            1 => Ok(Hello),
            2 => Ok(Challenge),
            3 => Ok(Authenticate),
            4 => Ok(HelloAck),
            5 => Ok(Ping),
            6 => Ok(Pong),
            7 => Ok(Shutdown),
            8 => Ok(Launch),
            9 => Ok(Status),
            10 => Ok(Wait),
            11 => Ok(Cancel),
            12 => Ok(Output),
            13 => Ok(State),
            14 => Ok(OutputChunk),
            15 => Ok(Kind::Error),
            16 => Ok(ShutdownAck),
            17 => Ok(Prepare),
            18 => Ok(Claim),
            19 => Ok(Memory),
            20 => Ok(Inspect),
            21 => Ok(Image),
            22 => Ok(Exec),
            23 => Ok(Network),
            24 => Ok(Dial),
            25 => Ok(Volume),
            26 => Ok(BuildSnapshot),
            27 => Ok(BuildRuntime),
            28 => Ok(ExecOutput),
            29 => Ok(Copy),
            30 => Ok(Input),
            31 => Ok(Bind),
            32 => Ok(Account),
            33 => Ok(ExecStream),
            34 => Ok(BuildRegistry),
            35 => Ok(CopyDownload),
            36 => Ok(CopyUpload),
            37 => Ok(WorkloadControl),
            38 => Ok(ExecResize),
            39 => Ok(DialDatagram),
            40 => Ok(HostGateway),
            41 => Ok(ProcessList),
            42 => Ok(ContainerExport),
            43 => Ok(ImageCopy),
            44 => Ok(ImageUpload),
            45 => Ok(LayerPrepare),
            _ => Err(WireError::BadHeader),
        }
    }
}

pub fn write_exec_stream(mut output: impl Write, stream: u8, data: &[u8]) -> io::Result<()> {
    if !valid_exec_stream(stream, data.len()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid exec stream chunk",
        ));
    }
    // Exec traffic crosses a packetized transport. Submit each validated
    // header and payload together so the receiver need not wake for both.
    let mut frame = [0; 8 + EXEC_STREAM_CHUNK];
    frame[0] = stream;
    frame[4..8].copy_from_slice(&(data.len() as u32).to_be_bytes());
    let length = 8 + data.len();
    frame[8..length].copy_from_slice(data);
    output.write_all(&frame[..length])
}

pub fn read_exec_stream(
    mut input: impl Read,
    data: &mut [u8; EXEC_STREAM_CHUNK],
) -> io::Result<(u8, usize)> {
    let mut header = [0; 8];
    input.read_exact(&mut header)?;
    let [stream, r1, r2, r3, a, b, c, d] = header;
    let count = u32::from_be_bytes([a, b, c, d]) as usize;
    if [r1, r2, r3] != [0; 3] || !valid_exec_stream(stream, count) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid exec stream chunk",
        ));
    }
    input.read_exact(&mut data[..count])?;
    Ok((stream, count))
}

fn valid_exec_stream(stream: u8, count: usize) -> bool {
    match stream {
        1..=3 => (1..=EXEC_STREAM_CHUNK).contains(&count),
        4 => count == 1,
        _ => false,
    }
}

/// Forward one bounded stdin chunk. A zero-length chunk closes the owned
/// pipe while leaving the authenticated socket open to observe disconnects.
pub fn write_exec_input(mut output: impl Write, data: &[u8]) -> io::Result<()> {
    if data.len() > EXEC_STREAM_INPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid exec input chunk",
        ));
    }
    output.write_all(&(data.len() as u32).to_be_bytes())?;
    output.write_all(data)
}

pub fn read_exec_input(
    mut input: impl Read,
    data: &mut [u8; EXEC_STREAM_INPUT],
) -> io::Result<usize> {
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    let count = u32::from_be_bytes(header) as usize;
    if count > EXEC_STREAM_INPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid exec input chunk",
        ));
    }
    input.read_exact(&mut data[..count])?;
    Ok(count)
}

#[derive(Debug, Error)]
pub enum WireError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("invalid frame header")]
    BadHeader,
    #[error("frame payload exceeds {MAX_PAYLOAD} bytes")]
    TooLarge,
    #[error("unexpected message or correlation ID")]
    UnexpectedMessage,
    #[error("invalid message payload")]
    InvalidPayload,
    #[error("no mutually supported protocol version")]
    UnsupportedVersion,
    #[error("authentication failed")]
    Unauthorized,
    #[error("secure randomness unavailable")]
    RandomUnavailable,
    #[error("peer rejected request: {0}")]
    PeerError(String),
}

#[derive(Debug, Error)]
#[error("{phase} read stopped after {received}/{expected} bytes: {source}")]
struct ReadProgress {
    phase: &'static str,
    received: usize,
    expected: usize,
    #[source]
    source: io::Error,
}

#[derive(Debug, Error)]
#[error("{phase} kind={kind:?} request={request}: {source}")]
struct RequestIo {
    phase: &'static str,
    kind: Kind,
    request: String,
    #[source]
    source: io::Error,
}

impl WireError {
    /// Keep transport classification intact; never include request payloads.
    pub fn at_request(self, phase: &'static str, kind: Kind, id: RequestId) -> Self {
        match self {
            Self::Io(source) => Self::Io(io::Error::new(
                source.kind(),
                RequestIo {
                    phase,
                    kind,
                    request: crate::handshake::hex(&id),
                    source,
                },
            )),
            other => other,
        }
    }

    pub(crate) fn clean_frame_eof(&self) -> bool {
        matches!(self, Self::Io(error) if error.kind() == io::ErrorKind::UnexpectedEof
            && error.get_ref().and_then(|e| e.downcast_ref::<ReadProgress>())
                .is_some_and(|p| p.phase == "frame header" && p.received == 0))
    }
}

pub(crate) fn read_counted(
    reader: &mut impl Read,
    output: &mut [u8],
    phase: &'static str,
) -> Result<(), WireError> {
    let mut received = 0;
    while received < output.len() {
        let source = match reader.read(&mut output[received..]) {
            Ok(0) => io::Error::from(io::ErrorKind::UnexpectedEof),
            Ok(count) => {
                received += count;
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => error,
        };
        return Err(WireError::Io(io::Error::new(
            source.kind(),
            ReadProgress {
                phase,
                received,
                expected: output.len(),
                source,
            },
        )));
    }
    Ok(())
}

#[derive(Debug)]
pub struct Frame {
    pub kind: Kind,
    pub id: RequestId,
    payload: Vec<u8>,
}

impl Frame {
    pub fn read(mut reader: impl Read) -> Result<Self, WireError> {
        let mut header = [0; HEADER_SIZE];
        read_counted(&mut reader, &mut header, "frame header")?;
        if header[..4] != MAGIC
            || header[4] != VERSION
            || header[6..8] != [0, 0]
            || header[12..] == [0; 16]
        {
            return Err(WireError::BadHeader);
        }
        let kind = Kind::try_from(header[5])?;
        let size = u32::from_be_bytes(header[8..12].try_into().unwrap()) as usize;
        if size > MAX_PAYLOAD {
            return Err(WireError::TooLarge);
        }
        let mut payload = vec![0; size];
        read_counted(&mut reader, &mut payload, "frame payload").map_err(|error| {
            error.at_request("frame payload", kind, header[12..].try_into().unwrap())
        })?;
        Ok(Self {
            kind,
            id: header[12..].try_into().unwrap(),
            payload,
        })
    }

    /// Correlate transport failures without altering peer rejection codes.
    pub fn read_reply<T: DeserializeOwned>(
        reader: impl Read,
        kind: Kind,
        id: RequestId,
        phase: &'static str,
    ) -> Result<T, WireError> {
        Self::read(reader)
            .map_err(|error| error.at_request(phase, kind, id))?
            .expect(kind, id)
    }

    pub fn write(
        mut writer: impl Write,
        kind: Kind,
        id: RequestId,
        message: &impl Serialize,
    ) -> Result<(), WireError> {
        let payload = serde_json::to_vec(message).map_err(|_| WireError::InvalidPayload)?;
        if payload.len() > MAX_PAYLOAD {
            return Err(WireError::TooLarge);
        }
        if payload.first() != Some(&b'{') {
            return Err(WireError::InvalidPayload);
        }
        if id == [0; 16] {
            return Err(WireError::BadHeader);
        }
        let mut header = [0; HEADER_SIZE];
        header[..4].copy_from_slice(&MAGIC);
        header[4] = VERSION;
        header[5] = kind as u8;
        header[8..12].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        header[12..].copy_from_slice(&id);
        writer.write_all(&header)?;
        writer.write_all(&payload)?;
        Ok(())
    }

    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, WireError> {
        if self.payload.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            return Err(WireError::InvalidPayload);
        }
        serde_json::from_slice(&self.payload).map_err(|_| WireError::InvalidPayload)
    }

    pub fn expect<T: DeserializeOwned>(&self, kind: Kind, id: RequestId) -> Result<T, WireError> {
        if self.id != id {
            return Err(WireError::UnexpectedMessage);
        }
        if self.kind == Kind::Error {
            let error: ErrorReply = self.decode()?;
            if error.code.is_empty()
                || error.code.len() > 64
                || !error
                    .code
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
                || error.message.len() > 256
            {
                return Err(WireError::InvalidPayload);
            }
            return Err(WireError::PeerError(error.code));
        }
        if self.kind != kind {
            return Err(WireError::UnexpectedMessage);
        }
        self.decode()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorReply {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u32>,
}

pub fn write_error(
    writer: impl Write,
    id: RequestId,
    code: &str,
    message: &str,
) -> Result<(), WireError> {
    let mut bounded = String::new();
    for char in message.chars() {
        if bounded.len() + char.len_utf8() > 256 {
            break;
        }
        bounded.push(char);
    }
    Frame::write(
        writer,
        Kind::Error,
        id,
        &ErrorReply {
            code: code.into(),
            message: bounded,
            retry_after_ms: None,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Ping {
        budget_ms: u16,
    }

    #[test]
    fn exec_output_submits_a_complete_bounded_frame() {
        #[derive(Default)]
        struct Output {
            writes: usize,
            bytes: Vec<u8>,
        }

        impl Write for Output {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                self.bytes.extend_from_slice(data);
                Ok(data.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let source = [0x91; EXEC_STREAM_CHUNK];
        let mut output = Output::default();
        write_exec_stream(&mut output, 2, &source).unwrap();
        assert_eq!(output.writes, 1);
        assert_eq!(output.bytes.len(), 8 + source.len());
        let mut data = [0; EXEC_STREAM_CHUNK];
        assert_eq!(
            read_exec_stream(output.bytes.as_slice(), &mut data).unwrap(),
            (2, source.len())
        );
        assert_eq!(data, source);
        assert!(write_exec_stream(&mut output, 4, &source).is_err());
        write_exec_stream(&mut output, 4, &[23]).unwrap();
        assert_eq!(
            &output.bytes[8 + source.len()..],
            &[4, 0, 0, 0, 0, 0, 0, 1, 23]
        );
    }

    #[test]
    fn truncated_frames_report_exact_progress_without_payloads() {
        let id = [9; 16];
        let mut bytes = Vec::new();
        Frame::write(
            &mut bytes,
            Kind::Image,
            id,
            &serde_json::json!({"secret":"DO_NOT_LOG"}),
        )
        .unwrap();
        for length in 0..bytes.len() {
            let error = Frame::read(&bytes[..length]).unwrap_err();
            assert!(matches!(&error, WireError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof));
            assert_eq!(error.clean_frame_eof(), length == 0);
            let message = error.to_string();
            let (received, expected) = if length < HEADER_SIZE {
                (length, HEADER_SIZE)
            } else {
                (length - HEADER_SIZE, bytes.len() - HEADER_SIZE)
            };
            assert!(
                message.contains(&format!("{received}/{expected} bytes")),
                "{message}"
            );
            assert!(!message.contains("DO_NOT_LOG"));
            assert!(message.len() < 300);
        }
        let error = Frame::read_reply::<serde_json::Value>(
            &[][..],
            Kind::ImageUpload,
            id,
            "image upload completion",
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("image upload completion"));
        assert!(message.contains("request=09090909090909090909090909090909"));
        assert!(message.contains("0/28 bytes"));
        // Rejected application requests keep the existing caller classification.
        let mut bytes = Vec::new();
        write_error(&mut bytes, id, "capacity", "bounded test").unwrap();
        assert!(
            matches!(Frame::read_reply::<serde_json::Value>(&bytes[..], Kind::Image, id, "reply"), Err(WireError::PeerError(code)) if code == "capacity")
        );
    }

    #[test]
    fn counted_reads_retry_interruptions_and_preserve_the_next_frame() {
        struct Fragmented<'a> {
            bytes: &'a [u8],
            interrupted: bool,
        }
        impl Read for Fragmented<'_> {
            fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
                if !self.interrupted {
                    self.interrupted = true;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let length = output.len().min(3);
                self.bytes.read(&mut output[..length])
            }
        }
        let mut bytes = Vec::new();
        Frame::write(&mut bytes, Kind::Ping, [7; 16], &Ping { budget_ms: 15 }).unwrap();
        let frame_size = bytes.len();
        Frame::write(&mut bytes, Kind::Ping, [8; 16], &Ping { budget_ms: 16 }).unwrap();
        let mut source = Fragmented {
            bytes: &bytes,
            interrupted: false,
        };
        assert_eq!(Frame::read(&mut source).unwrap().id, [7; 16]);
        assert_eq!(source.bytes.len(), bytes.len() - frame_size);
        assert_eq!(Frame::read(&mut source).unwrap().id, [8; 16]);
    }

    #[test]
    fn expired_reply_deadline_remains_a_timeout_and_missing_reply_is_correlated() {
        use crate::socket::Stream;
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};
        let (host, guest) = UnixStream::pair().unwrap();
        let mut host = Stream::unix(host, None).unwrap();
        let mut guest = Stream::unix(guest, None).unwrap();
        host.deadline(Some(Instant::now() + Duration::from_secs(1)));
        guest.deadline(Some(Instant::now() - Duration::from_millis(1)));
        let error = Frame::write(
            &mut guest,
            Kind::ImageUpload,
            [6; 16],
            &serde_json::json!({"offset":4}),
        )
        .unwrap_err()
        .at_request("image upload completion write", Kind::ImageUpload, [6; 16]);
        assert!(matches!(&error, WireError::Io(e) if e.kind() == io::ErrorKind::TimedOut));
        assert!(error.to_string().contains("image upload completion write"));
        drop(guest);
        let error = Frame::read_reply::<serde_json::Value>(
            &mut host,
            Kind::ImageUpload,
            [6; 16],
            "image upload completion",
        )
        .unwrap_err();
        assert!(matches!(&error, WireError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof));
        assert!(error.to_string().contains("0/28 bytes"));
        assert!(
            error
                .to_string()
                .contains("request=06060606060606060606060606060606")
        );
    }

    #[test]
    fn frame_round_trips_and_correlates() {
        let mut bytes = Vec::new();
        Frame::write(&mut bytes, Kind::Ping, [8; 16], &Ping { budget_ms: 255 }).unwrap();
        let frame = Frame::read(bytes.as_slice()).unwrap();
        assert_eq!(
            frame.expect::<Ping>(Kind::Ping, [8; 16]).unwrap().budget_ms,
            255
        );
        assert!(matches!(
            frame.expect::<Ping>(Kind::Ping, [9; 16]),
            Err(WireError::UnexpectedMessage)
        ));
    }

    #[test]
    fn size_is_validated_before_payload_read() {
        let mut bytes = Vec::new();
        Frame::write(&mut bytes, Kind::Ping, [7; 16], &Ping { budget_ms: 123 }).unwrap();
        bytes[8..12].copy_from_slice(&((MAX_PAYLOAD + 1) as u32).to_be_bytes());
        assert!(matches!(
            Frame::read(&bytes[..HEADER_SIZE]),
            Err(WireError::TooLarge)
        ));
    }

    #[test]
    fn malformed_flags_and_truncated_bodies_are_rejected() {
        let mut bytes = Vec::new();
        Frame::write(&mut bytes, Kind::Ping, [4; 16], &Ping { budget_ms: 123 }).unwrap();
        assert!(matches!(
            Frame::read(&bytes[..HEADER_SIZE]),
            Err(WireError::Io(_))
        ));
        bytes[7] = 1;
        assert!(matches!(
            Frame::read(bytes.as_slice()),
            Err(WireError::BadHeader)
        ));
    }
}

#[cfg(test)]
mod image_upload_bounds_tests {
    use super::*;
    #[test]
    fn layer_stream_headers_keep_frame_bound_and_validate_identity_index_deadline() {
        assert_eq!(Kind::try_from(45).unwrap(), Kind::LayerPrepare);
        assert_eq!(MAX_PAYLOAD, 16_384);
        let mut request = LayerPrepare {
            boot_id: "b".repeat(32),
            manifest: format!("sha256:{}", "a".repeat(64)),
            index: 63,
            budget_ms: 30_000,
            image_budget: false,
            profile: false,
        };
        assert!(request.valid());
        request.index = 64;
        assert!(!request.valid());
        request.index = 0;
        request.budget_ms = 30_001;
        assert!(!request.valid());
        let legacy = serde_json::to_value(&request).unwrap();
        assert!(legacy.get("image_budget").is_none());
        assert!(
            !serde_json::from_value::<LayerPrepare>(legacy)
                .unwrap()
                .valid()
        );
        request.image_budget = true;
        assert!(request.valid());
        request.budget_ms = IMAGE_BUDGET_MS;
        assert!(request.valid());
        request.budget_ms += 1;
        assert!(!request.valid());
        request.budget_ms = 0;
        assert!(!request.valid());
        request.budget_ms = 1;
        request.manifest = "sha256:bad".into();
        assert!(!request.valid());
    }

    #[test]
    fn binary_image_kind_preserves_released_ids_and_versions_its_capability() {
        assert_eq!(Kind::try_from(41).unwrap(), Kind::ProcessList);
        assert_eq!(Kind::try_from(42).unwrap(), Kind::ContainerExport);
        assert_eq!(Kind::try_from(43).unwrap(), Kind::ImageCopy);
        assert_eq!(Kind::try_from(44).unwrap(), Kind::ImageUpload);
        assert_eq!(IMAGE_UPLOAD_CAPABILITY, "native_image_binary_4m_v2");
    }

    #[test]
    fn binary_image_headers_bound_allocations_offsets_and_deadlines() {
        let mut request = ImageUpload {
            boot_id: String::new(),
            transfer: String::new(),
            offset: 0,
            length: IMAGE_UPLOAD_LIMIT,
            budget_ms: 1000,
        };
        assert!(request.valid());
        request.length += 1;
        assert!(!request.valid());
        request.length = 0;
        assert!(!request.valid());
        request.length = 1;
        request.offset = u64::MAX;
        assert!(!request.valid());
        request.offset = 0;
        request.budget_ms = 1001;
        assert!(!request.valid());
        request.budget_ms = 0;
        assert!(!request.valid());
        request.budget_ms = 1;
        assert!(request.valid());
    }
}
