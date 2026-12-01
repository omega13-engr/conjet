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
            return Err(io::Error::other("stream exceeds byte limit"));
        }
        let hash = Operation::new(self.stage);
        self.hash.update(&output[..n]);
        hash.success(n as u64);
        Ok(n)
    }
}

pub(crate) struct Descriptor<'a> {
    pub blob: &'a str,
    pub diff_id: &'a str,
    pub media_type: &'a str,
    pub size: u64,
    pub depth: usize,
    pub config: &'a str,
}

pub(crate) fn extract(
    source: impl Read,
    descriptor: Descriptor<'_>,
    payloads: &Path,
    check: &impl Fn() -> anyhow::Result<()>,
    reserve: &mut impl FnMut(u64) -> anyhow::Result<()>,
) -> anyhow::Result<(BTreeMap<String, Entry>, u64)> {
    ensure!(
        descriptor.size > 0 && descriptor.size <= packed::BYTE_LIMIT,
        "invalid compressed stream length"
    );
    let mut compressed = Verified::new(source, descriptor.size, check, "compressed_sha256");
    let decoder: Box<dyn Read + '_> = match descriptor.media_type {
        "application/vnd.oci.image.layer.v1.tar" => Box::new(&mut compressed),
        "application/vnd.oci.image.layer.v1.tar+gzip"
        | "application/vnd.docker.image.rootfs.diff.tar.gzip" => Box::new(
            flate2::read::MultiGzDecoder::new(BufReader::new(&mut compressed)),
        ),
        _ => anyhow::bail!("unsupported layer media type"),
    };
    let mut decoded = Verified::new(decoder, packed::BYTE_LIMIT, check, "diffid_sha256");
    let (entries, size) = layer_format::archive_stream(
        &mut decoded,
        packed::BYTE_LIMIT,
        descriptor.depth,
        packed::RECORD_LIMIT,
        descriptor.config,
        |entry, reader| {
            check()?;
            let length = entry.data.end - entry.data.start;
            reserve(length)?;
            let mut file = File::create_new(payloads.join(entry.data.start.to_string()))?;
            let operation = Operation::new("stream_payload_file");
            let mut remaining = length;
            let mut buffer = [0; 64 * 1024];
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
    )?;
    decoded.verify(descriptor.diff_id)?;
    drop(decoded);
    ensure!(
        compressed.count == descriptor.size,
        "truncated compressed stream"
    );
    compressed.verify(descriptor.blob)?;
    check()?;
    Ok((entries, size))
}

#[cfg(test)]
mod tests {
    use super::*;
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
