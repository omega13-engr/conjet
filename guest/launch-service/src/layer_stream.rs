//! One-pass verification and extraction into private flat payload files.
//! No archive-controlled path is ever used for a filesystem write here.
use crate::startup_profile::Operation;
use crate::{
    handshake::hex,
    layer_format::{self, Entry},
    oci::packed,
};
use anyhow::{Context, ensure};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

// Streamed layers are hashed in bounded chunks. Their decoded history can
// exceed both the compressed transfer size and the legacy packed file limit.
pub const DECODED_IMAGE_LIMIT: u64 = 16 * 1024 * 1024 * 1024;

struct Verified<'a, R, F> {
    source: R,
    hash: Sha256,
    count: u64,
    limit: u64,
    check: &'a F,
    stage: &'static str,
}
impl<'a, R, F> Verified<'a, R, F> {
    fn new(source: R, limit: u64, check: &'a F, stage: &'static str) -> Self {
        Self {
            source,
            hash: Sha256::new(),
            count: 0,
            limit,
            check,
            stage,
        }
    }
    fn verify(&self, digest: &str) -> anyhow::Result<()> {
        ensure!(
            format!("sha256:{}", hex(&self.hash.clone().finalize())) == digest,
            "stream digest mismatch ({})",
            self.stage
        );
        Ok(())
    }
}
impl<R: Read, F: Fn() -> anyhow::Result<()>> Read for Verified<'_, R, F> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        (self.check)().map_err(io::Error::other)?;
        let length = output
            .len()
            .min((self.limit.saturating_sub(self.count) + 1).min(64 * 1024) as usize);
        let reading = Operation::new(if self.stage == "compressed_sha256" {
            "stream_compressed_read"
        } else {
            "stream_decoded_read"
        });
        let n = self.source.read(&mut output[..length])?;
        reading.success(n as u64);
        self.count += n as u64;
        if self.count > self.limit {
            let kind = if self.stage == "compressed_sha256" {
                "compressed OCI layer"
            } else {
                "decoded OCI image"
            };
            return Err(io::Error::other(format!(
                "{kind} byte budget exceeded ({} bytes available)",
                self.limit
            )));
        }
        let hash = Operation::new(self.stage);
        self.hash.update(&output[..n]);
        hash.success(n as u64);
        Ok(n)
    }
}

pub struct Descriptor<'a> {
    pub blob: &'a str,
    pub diff_id: &'a str,
    pub media_type: &'a str,
    pub size: u64,
    pub depth: usize,
    pub config: &'a str,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn storage_error(error: &anyhow::Error) -> Option<(&'static str, &'static str)> {
    if error.is::<crate::layer_store::QuotaExceeded>() {
        return Some((
            crate::wire::LAYER_STORE_FULL,
            "layer store disk quota exceeded",
        ));
    }
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::StorageFull)
        .then_some((crate::wire::IMAGE_STORAGE_FULL, "no space left on device"))
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn reject(
    stream: &mut crate::socket::Stream,
    id: crate::wire::RequestId,
    error: &anyhow::Error,
    expired: bool,
) -> Result<(), crate::wire::WireError> {
    use std::time::{Duration, Instant};
    // Report only fixed categories. Archive paths and payloads are untrusted.
    let io_kind = error.downcast_ref::<io::Error>().map(io::Error::kind);
    let (code, message) = storage_error(error).unwrap_or_else(|| {
        if expired || io_kind == Some(io::ErrorKind::TimedOut) {
            (
                "layer_prepare_deadline",
                "layer preparation deadline elapsed",
            )
        } else if error.is::<crate::layer_store::MetadataLimit>() {
            (
                "layer_metadata_limit",
                "snapshot metadata exceeds the size limit",
            )
        } else if io_kind.is_some() {
            ("layer_prepare_io", "layer preparation I/O failed")
        } else {
            (
                "layer_prepare_failed",
                "could not verify or prepare the layer",
            )
        }
    });
    // The operation deadline may already have expired. Only the small error
    // frame gets a fresh write deadline. The server then closes this session.
    stream.deadline(Some(Instant::now() + Duration::from_millis(500)));
    crate::wire::write_error(stream, id, code, message)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn receive<T>(
    stream: &mut impl Read,
    size: u64,
    prepare: impl FnOnce(&mut dyn Read) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    ensure!(
        size > 0 && size <= packed::BYTE_LIMIT,
        "invalid layer stream size"
    );
    let mut body = stream.take(size);
    let result = prepare(&mut body);
    if result
        .as_ref()
        .is_err_and(|error| storage_error(error).is_some())
    {
        // Finish only this declared body under the existing socket deadline.
        // Closing mid-write would hide quota failures or ENOSPC behind EPIPE.
        io::copy(&mut body, &mut io::sink())?;
        ensure!(body.limit() == 0, "truncated layer after storage failure");
    }
    result
}

pub(crate) fn extract(
    source: impl Read,
    descriptor: Descriptor<'_>,
    payloads: &Path,
    check: &impl Fn() -> anyhow::Result<()>,
    reserve: &mut impl FnMut(u64) -> anyhow::Result<()>,
) -> anyhow::Result<(BTreeMap<String, Entry>, u64)> {
    let mut buffer = [0; 64 * 1024];
    verify(
        source,
        descriptor,
        DECODED_IMAGE_LIMIT,
        check,
        |entry, reader| {
            check()?;
            let length = entry.data.end - entry.data.start;
            reserve(length)?;
            let mut file = File::create_new(payloads.join(entry.data.start.to_string()))?;
            let operation = Operation::new("stream_payload_file");
            let mut remaining = length;
            while remaining > 0 {
                check()?;
                let chunk = remaining.min(buffer.len() as u64) as usize;
                reader
                    .read_exact(&mut buffer[..chunk])
                    .context("truncated streamed tar payload")?;
                let writing = Operation::new("stream_payload_write");
                file.write_all(&buffer[..chunk])?;
                writing.success(chunk as u64);
                remaining -= chunk as u64;
            }
            operation.success(length);
            Ok(())
        },
    )
}

/// Validate the history for a host receipt without extracting file payloads.
/// The remaining decoded budget is shared across all layers of the image.
pub fn inspect(
    source: impl Read,
    descriptor: Descriptor<'_>,
    budget: u64,
) -> anyhow::Result<(BTreeMap<String, Entry>, u64)> {
    verify(source, descriptor, budget, &|| Ok(()), |_, _| Ok(()))
}

fn verify(
    source: impl Read,
    descriptor: Descriptor<'_>,
    budget: u64,
    check: &impl Fn() -> anyhow::Result<()>,
    payload: impl FnMut(&Entry, &mut dyn Read) -> anyhow::Result<()>,
) -> anyhow::Result<(BTreeMap<String, Entry>, u64)> {
    ensure!(
        budget <= DECODED_IMAGE_LIMIT,
        "invalid decoded stream budget"
    );
    ensure!(
        descriptor.size > 0 && descriptor.size <= packed::BYTE_LIMIT,
        "invalid compressed stream length"
    );
    let mut compressed = Verified::new(source, descriptor.size, check, "compressed_sha256");
    // Keep small tar header reads off the socket and coalesce writes to the
    // guest's retained blob. Verified caps reads at 64 KiB and the declared size.
    let input = BufReader::with_capacity(64 * 1024, &mut compressed);
    let decoder: Box<dyn Read + '_> = match descriptor.media_type {
        "application/vnd.oci.image.layer.v1.tar" => Box::new(input),
        "application/vnd.oci.image.layer.v1.tar+gzip"
        | "application/vnd.docker.image.rootfs.diff.tar.gzip" => {
            Box::new(flate2::bufread::MultiGzDecoder::new(input))
        }
        _ => anyhow::bail!("unsupported layer media type"),
    };
    let mut decoded = Verified::new(decoder, budget, check, "diffid_sha256");
    let (entries, size) = layer_format::archive_stream(
        &mut decoded,
        budget,
        descriptor.depth,
        packed::RECORD_LIMIT,
        descriptor.config,
        payload,
    )?;
    decoded
        .verify(descriptor.diff_id)
        .context("uncompressed OCI diff ID mismatch")?;
    drop(decoded);
    ensure!(
        compressed.count == descriptor.size,
        "truncated compressed stream"
    );
    compressed
        .verify(descriptor.blob)
        .context("OCI blob digest mismatch")?;
    check()?;
    Ok((entries, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_inspection_streams_payloads_and_enforces_remaining_image_budget() {
        use flate2::{Compression, write::GzEncoder};

        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_size(128 * 1024);
        tar.append_data(&mut header, "large", io::repeat(42).take(128 * 1024))
            .unwrap();
        let layer = tar.into_inner().unwrap();
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(&layer).unwrap();
        let bytes = gzip.finish().unwrap();
        let digest = |data: &[u8]| format!("sha256:{:x}", Sha256::digest(data));
        let blob = digest(&bytes);
        let diff = digest(&layer);
        let descriptor = || Descriptor {
            blob: &blob,
            diff_id: &diff,
            media_type: "application/vnd.oci.image.layer.v1.tar+gzip",
            size: bytes.len() as u64,
            depth: 3,
            config: "",
        };
        let budget = layer.len() as u64;
        let mut source = bytes.as_slice();
        let (entries, size) = inspect(&mut source, descriptor(), budget).unwrap();
        assert!(source.is_empty());
        assert_eq!(size, budget);
        assert_eq!(entries["large"].data, 512..512 + 128 * 1024);
        assert_eq!(entries["large"].layer, 3);
        let error = inspect(bytes.as_slice(), descriptor(), budget - 1)
            .err()
            .unwrap();
        assert!(
            error
                .to_string()
                .contains("decoded OCI image byte budget exceeded")
        );
        assert!(inspect(bytes.as_slice(), descriptor(), DECODED_IMAGE_LIMIT).is_ok());
        assert!(inspect(bytes.as_slice(), descriptor(), DECODED_IMAGE_LIMIT + 1).is_err());
        let oversized = Descriptor {
            size: packed::BYTE_LIMIT + 1,
            ..descriptor()
        };
        let error = inspect(bytes.as_slice(), oversized, DECODED_IMAGE_LIMIT)
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "invalid compressed stream length");
        for invalid in [
            Descriptor {
                blob: &diff,
                ..descriptor()
            },
            Descriptor {
                diff_id: &blob,
                ..descriptor()
            },
            Descriptor {
                size: bytes.len() as u64 + 1,
                ..descriptor()
            },
        ] {
            assert!(inspect(bytes.as_slice(), invalid, budget).is_err());
        }
    }

    #[test]
    fn rejected_completion_arrives_even_after_the_guest_deadline() {
        use crate::wire::{Frame, Kind, WireError};
        use std::{
            os::unix::net::UnixStream,
            time::{Duration, Instant},
        };
        for (error, expired, expected) in [
            (
                anyhow::anyhow!("private path"),
                true,
                "layer_prepare_deadline",
            ),
            (
                anyhow::anyhow!("private path"),
                false,
                "layer_prepare_failed",
            ),
            (
                crate::layer_store::MetadataLimit.into(),
                false,
                "layer_metadata_limit",
            ),
            (
                crate::layer_store::QuotaExceeded.into(),
                true,
                crate::wire::LAYER_STORE_FULL,
            ),
            (
                io::Error::from_raw_os_error(libc::EIO).into(),
                false,
                "layer_prepare_io",
            ),
        ] {
            let (guest, host) = UnixStream::pair().unwrap();
            let mut guest = crate::socket::Stream::unix(guest, None).unwrap();
            guest.deadline(Some(Instant::now()));
            host.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            reject(&mut guest, [7; 16], &error, expired).unwrap();
            drop(guest);
            let frame = Frame::read(host).unwrap();
            assert!(
                !frame
                    .decode::<crate::wire::ErrorReply>()
                    .unwrap()
                    .message
                    .contains("private")
            );
            assert!(
                matches!(frame.expect::<serde_json::Value>(Kind::LayerPrepare, [7;16]),
                Err(WireError::PeerError(code)) if code == expected)
            );
        }
    }

    #[test]
    fn path_wrapped_storage_error_preserves_the_reply() {
        // tempfile adds path context with io::Error::new, losing raw_os_error().
        let cause = io::Error::from_raw_os_error(libc::ENOSPC);
        let wrapped = io::Error::new(cause.kind(), cause);
        assert_eq!(wrapped.raw_os_error(), None);
        let mut stream = &b"layernext"[..];
        let result = receive::<()>(&mut stream, 5, |_| Err(wrapped.into()));
        assert_eq!(
            storage_error(&result.unwrap_err()).unwrap().0,
            crate::wire::IMAGE_STORAGE_FULL
        );
        assert_eq!(stream, b"next");
    }

    #[test]
    fn storage_failure_drains_only_the_declared_layer() {
        let fail = |body: &mut dyn Read| -> anyhow::Result<()> {
            body.read_exact(&mut [0; 2])?;
            Err(io::Error::from_raw_os_error(libc::ENOSPC)).context("writing layer")
        };
        let mut stream = &b"abcdefnext"[..];
        assert!(storage_error(&receive(&mut stream, 6, fail).unwrap_err()).is_some());
        assert_eq!(stream, b"next");
        let truncated = receive(&mut &b"abc"[..], 6, fail).unwrap_err();
        assert!(truncated.to_string().contains("truncated layer"));
        let error = receive::<()>(&mut stream, 4, |_| anyhow::bail!("invalid layer")).unwrap_err();
        assert!(storage_error(&error).is_none());
        assert_eq!(stream, b"next");
    }

    #[test]
    fn decoded_limit_stops_expansion_and_read_failure_propagates() {
        let check = || Ok(());
        let mut reader = Verified::new(io::repeat(0), 1024, &check, "test_hash");
        let mut buffer = [0; 4096];
        assert!(reader.read(&mut buffer).is_err());
        assert_eq!(reader.count, 1025);
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "injected EOF"))
            }
        }
        let mut reader = Verified::new(Broken, 1024, &check, "test_hash");
        assert_eq!(
            reader.read(&mut buffer).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
