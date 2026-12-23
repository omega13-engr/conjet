//! Bounded anonymous and authenticated pulls from the explicitly enabled Docker Hub source.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::LinuxPlatform;

pub(super) mod metadata;

const ACCEPT: &str = "Accept: application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json, application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json";

pub(super) const FIXTURES: &str =
    include_str!("../../../../benchmarks/scenarios/docker-comparison-v1.json");

#[derive(Default)]
pub(super) struct Pins(BTreeMap<String, String>);

impl Pins {
    pub(super) fn enabled(&self) -> bool {
        !self.0.is_empty()
    }

    pub(super) fn frozen() -> anyhow::Result<Self> {
        let fixture: Value = serde_json::from_str(FIXTURES)?;
        let entries = fixture["images"]
            .as_object()
            .context("missing frozen image pins")?;
        let mut pins = BTreeMap::new();
        for image in entries.values() {
            let (repository, digest) = image["ref"]
                .as_str()
                .and_then(|name| name.strip_prefix("docker.io/"))
                .and_then(|name| name.split_once('@'))
                .context("invalid frozen Docker Hub pin")?;
            ensure!(
                repository.split('/').count() == 2
                    && repository.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || b"._-/".contains(&b))
                    && super::request::digest(digest),
                "invalid frozen public registry pin"
            );
            ensure!(
                pins.insert(repository.to_owned(), digest.to_owned())
                    .is_none(),
                "duplicate frozen registry repository"
            );
        }
        Ok(Self(pins))
    }

    pub(super) fn repository(&self, name: &str, digest: &str) -> Option<&str> {
        let repository = hub_repository(name);
        self.0
            .get_key_value(repository.as_ref())
            .filter(|(_, pinned)| *pinned == digest)
            .map(|(canonical, _)| canonical.as_str())
    }

    pub(super) fn reference_for(&self, manifest: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(_, digest)| digest.as_str() == manifest)
            .map(|(name, _)| format!("docker.io/{name}@{manifest}"))
    }
}

pub(super) fn hub_repository(name: &str) -> Cow<'_, str> {
    let name = name
        .strip_prefix("docker.io/")
        .or_else(|| name.strip_prefix("index.docker.io/"))
        .unwrap_or(name);
    if name.contains('/') {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(format!("library/{name}"))
    }
}

pub(super) fn pinned(reference: &str) -> anyhow::Result<(Cow<'_, str>, &str)> {
    let (name, digest) = reference.rsplit_once('@').context("missing image digest")?;
    ensure!(super::request::digest(digest), "invalid image digest");
    let name = match name.rsplit_once(':') {
        Some((name, tag)) => {
            ensure!(valid_tag(tag), "invalid Docker Hub tag");
            name
        }
        None => name,
    };
    let repository = named(name)?;
    Ok((repository, digest))
}

pub(super) fn named(name: &str) -> anyhow::Result<Cow<'_, str>> {
    let explicit_hub = name.starts_with("docker.io/") || name.starts_with("index.docker.io/");
    let name = name
        .strip_prefix("docker.io/")
        .or_else(|| name.strip_prefix("index.docker.io/"))
        .unwrap_or(name);
    if !explicit_hub {
        if let Some((authority, _)) = name.split_once('/') {
            ensure!(
                !authority.contains(['.', ':']) && authority != "localhost",
                "not a Docker Hub reference"
            );
        }
    }
    let repository = hub_repository(name);
    ensure!(
        repository.len() <= 200
            && repository.split('/').count() == 2
            && repository.split('/').all(|part| !part.is_empty()
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))),
        "invalid Docker Hub repository"
    );
    Ok(repository)
}

pub(super) fn verified_manifest(
    body: &[u8],
    expected: &str,
    platform: LinuxPlatform,
) -> anyhow::Result<ResolvedManifest> {
    let digest = format!("sha256:{:x}", Sha256::digest(body));
    ensure!(digest == expected, "registry manifest digest mismatch");
    parse_manifest(body, digest, platform)
}

pub(super) fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && tag.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

pub(super) const IMAGE_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub(super) const DOCKER_MANIFEST: &str = "application/vnd.docker.distribution.manifest.v2+json";
pub(super) const IMAGE_INDEX: &str = "application/vnd.oci.image.index.v1+json";
pub(super) const DOCKER_LIST: &str = "application/vnd.docker.distribution.manifest.list.v2+json";

#[derive(Debug)]
pub(super) struct ResolvedManifest {
    pub(super) digest: String,
    pub(super) size: usize,
    pub(super) index_digest: Option<String>,
}

impl ResolvedManifest {
    /// Identity of the response, before selecting a platform from an index.
    pub(super) fn source_digest(&self) -> &str {
        self.index_digest.as_deref().unwrap_or(&self.digest)
    }
}

pub(super) fn resolve_manifest(
    body: &[u8],
    platform: LinuxPlatform,
) -> anyhow::Result<ResolvedManifest> {
    parse_manifest(body, format!("sha256:{:x}", Sha256::digest(body)), platform)
}

fn parse_manifest(
    body: &[u8],
    source_digest: String,
    platform: LinuxPlatform,
) -> anyhow::Result<ResolvedManifest> {
    let document: Value = serde_json::from_slice(body)?;
    ensure!(
        document["schemaVersion"] == 2,
        "unsupported registry schema version"
    );
    // Some v2 manifests omit the redundant media type, but still carry
    // the config and layer descriptors of a single image.
    let media_type = document["mediaType"].as_str().or_else(|| {
        (document["mediaType"].is_null()
            && document["config"].is_object()
            && document["layers"].is_array())
        .then_some(DOCKER_MANIFEST)
    });
    match media_type {
        Some(IMAGE_MANIFEST | DOCKER_MANIFEST) => Ok(ResolvedManifest {
            digest: source_digest,
            size: body.len(),
            index_digest: None,
        }),
        Some(IMAGE_INDEX | DOCKER_LIST) => {
            let entry = document["manifests"]
                .as_array()
                .context("registry index lacks manifest descriptors")?
                .iter()
                .find(|entry| platform.matches(&entry["platform"]))
                .with_context(|| {
                    format!(
                        "no matching manifest for {} in registry index",
                        platform.name()
                    )
                })?;
            ensure!(
                matches!(
                    entry["mediaType"].as_str(),
                    Some(IMAGE_MANIFEST | DOCKER_MANIFEST)
                ),
                "selected registry object is not an image manifest"
            );
            let digest = entry["digest"]
                .as_str()
                .filter(|digest| super::request::digest(digest))
                .context("invalid registry manifest digest")?;
            let size = entry["size"]
                .as_u64()
                .filter(|size| (1..=super::super::oci_stage::METADATA_LIMIT as u64).contains(size))
                .context("invalid registry manifest size")?;
            Ok(ResolvedManifest {
                digest: digest.to_owned(),
                size: size as usize,
                index_digest: Some(source_digest),
            })
        }
        _ => anyhow::bail!("unsupported registry manifest media type"),
    }
}

pub(super) struct Token(String);

/// A single anonymous Docker Hub scope for a short sequence of mirror reads.
/// Account credentials and other repositories never participate.
pub(super) struct AnonymousPull {
    repository: String,
    acquired: Instant,
    pub(super) token: Token,
}

impl AnonymousPull {
    pub(super) fn reusable_for(&self, repository: &str) -> bool {
        self.repository == repository && self.acquired.elapsed() < Duration::from_secs(10)
    }
}

impl Token {
    pub(super) fn authenticate(
        credentials: &super::registry_auth::Credentials,
        deadline: Instant,
    ) -> anyhow::Result<()> {
        let token = Self::account_token(None, credentials, deadline)?;
        hub_exchange(
            HubRequest::RegistryCheck,
            &format!("Bearer {}", token.0),
            deadline,
        )?;
        Ok(())
    }

    pub(super) fn account_token(
        repository: Option<&str>,
        credentials: &super::registry_auth::Credentials,
        deadline: Instant,
    ) -> anyhow::Result<Self> {
        credentials.validate_hub_origin()?;
        let body = hub_exchange(
            HubRequest::Token(repository),
            &credentials.basic_header()?,
            deadline,
        )?;
        Self::decode_token(&body)
    }

    fn anonymous_url(repository: &str) -> String {
        format!("https://auth.docker.io/token?service=registry.docker.io&scope=repository:{repository}:pull")
    }

    fn decode_token(body: &[u8]) -> anyhow::Result<Self> {
        let entry: Value = serde_json::from_slice(body)?;
        let token = entry["token"]
            .as_str()
            .or_else(|| entry["access_token"].as_str())
            .context("public registry response lacks a token")?;
        ensure!(
            !token.is_empty()
                && token.len() <= 8192
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
            "invalid public registry token"
        );
        Ok(Self(token.into()))
    }

    pub(super) fn resolve(
        &self,
        repository: &str,
        tag: &str,
        platform: LinuxPlatform,
        deadline: Instant,
    ) -> anyhow::Result<(ResolvedManifest, Vec<u8>)> {
        let mut body = Vec::new();
        self.download(
            repository,
            "manifests",
            tag,
            super::super::oci_stage::METADATA_LIMIT,
            deadline,
            &mut body,
        )
        .with_context(|| format!("could not resolve Docker Hub tag {repository}:{tag}"))?;
        Ok((resolve_manifest(&body, platform)?, body))
    }

    pub(super) fn download(
        &self,
        repository: &str,
        kind: &str,
        digest: &str,
        bound: usize,
        deadline: Instant,
        target: &mut impl Write,
    ) -> anyhow::Result<u64> {
        get(
            &format!("https://registry-1.docker.io/v2/{repository}/{kind}/{digest}"),
            &self.0,
            bound,
            deadline,
            target,
        )
        .with_context(|| format!("fetch Docker Hub {repository}/{kind}/{digest}"))
    }
}

enum HubRequest<'a> {
    Token(Option<&'a str>),
    RegistryCheck,
}

fn hub_command(request: HubRequest<'_>, deadline: Instant) -> anyhow::Result<Command> {
    super::registry::remaining(deadline)?;
    let url = match request {
        HubRequest::RegistryCheck => "https://registry-1.docker.io/v2/".to_owned(),
        HubRequest::Token(repository) => {
            let mut url = "https://auth.docker.io/token?service=registry.docker.io".to_owned();
            if let Some(repository) = repository {
                ensure!(
                    named(repository)?.as_ref() == repository,
                    "invalid canonical Hub repository"
                );
                url.push_str(&format!("&scope=repository:{repository}:pull"));
            }
            url
        }
    };
    let mut command = Command::new("/usr/bin/curl");
    command
        .env_clear()
        .args([
            "--disable",
            "--silent",
            "--proto",
            "=https",
            "--max-redirs",
            "0",
            "--connect-timeout",
            "5",
            "--max-time",
            &format!(
                "{:.3}",
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_secs_f64()
                    .max(0.001)
            ),
            "--max-filesize",
            "65536",
            "--header",
            "@-",
            "--write-out",
            "\n%{http_code}",
        ])
        .arg(url)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // No redirect following, user curl config, ambient proxy or command-line
    // credentials. Only the fixed Hub issuer receives the Basic header.
    Ok(command)
}

fn hub_response(mut bytes: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    let boundary = bytes
        .len()
        .checked_sub(4)
        .context("missing Hub HTTP status")?;
    ensure!(bytes[boundary] == b'\n', "invalid Hub HTTP status");
    match &bytes[boundary + 1..] {
        b"200" => {}
        b"401" | b"403" => return Err(super::registry_auth::Unauthorized.into()),
        _ => anyhow::bail!("Docker Hub authentication exchange failed"),
    }
    bytes.truncate(boundary);
    Ok(bytes)
}

fn hub_exchange(
    request: HubRequest<'_>,
    authorization: &str,
    deadline: Instant,
) -> anyhow::Result<Vec<u8>> {
    let mut child = hub_command(request, deadline)?.spawn()?;
    let result = (|| {
        writeln!(
            child.stdin.take().expect("piped Hub header"),
            "Authorization: {authorization}"
        )?;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .expect("piped Hub body")
            .take(65541)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 65540,
            "Hub authentication response exceeds its bound"
        );
        ensure!(
            child.wait()?.success(),
            "Hub authentication transport failed"
        );
        hub_response(bytes)
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn get(
    url: &str,
    token: &str,
    bound: usize,
    deadline: Instant,
    target: &mut impl Write,
) -> anyhow::Result<u64> {
    ensure!(
        bound != 0,
        "public registry response has no remaining byte budget"
    );
    for retry in 0..=2 {
        let (bytes, status) = attempt(url, token, bound, deadline, target)?;
        if status.success() {
            return Ok(bytes);
        }
        if retry == 2 || !retryable_get(bytes, status.code()) {
            anyhow::bail!("public Docker Hub request failed ({status})");
        }
        let pause = Duration::from_millis(150 * (retry + 1));
        std::thread::sleep(super::registry::remaining(deadline)?.min(pause));
    }
    unreachable!("bounded public registry retry must return")
}

// curl may report an empty reply, truncated stream, timeout, receive error
// or HTTP/2 stream reset. Never append a new response to a partial write.
fn retryable_get(bytes: u64, code: Option<i32>) -> bool {
    bytes == 0 && transient_transfer(code)
}

fn transient_transfer(code: Option<i32>) -> bool {
    matches!(code, Some(18 | 28 | 52 | 56 | 92))
}

fn attempt(
    url: &str,
    token: &str,
    bound: usize,
    deadline: Instant,
    target: &mut impl Write,
) -> anyhow::Result<(u64, ExitStatus)> {
    super::registry::remaining(deadline)?;
    // A Docker Hub edge or its blob CDN can take more than the loopback I/O
    // timeout to respond. Keep both the attempt and the entire pull bounded.
    let attempt_limit = if bound > super::super::oci_stage::LAYER_BUDGET {
        Duration::from_secs(90)
    } else {
        Duration::from_secs(20)
    };
    let time = deadline
        .saturating_duration_since(Instant::now())
        .min(attempt_limit)
        .as_secs_f64();
    let mut command = Command::new("/usr/bin/curl");
    command.env_clear().args([
        "--disable",
        "--fail",
        "--silent",
        "--location",
        "--max-redirs",
        "4",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "5",
        "--max-time",
        &format!("{:.3}", time.max(0.001)),
        "--max-filesize",
        &bound.to_string(),
        "--header",
        ACCEPT,
    ]);
    // curl drops Authorization when a blob redirect changes origin.
    let mut child = command
        .args(["--header", "@-"])
        .stdin(Stdio::piped())
        .arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| {
        writeln!(
            child.stdin.take().expect("piped registry header"),
            "Authorization: Bearer {token}"
        )?;
        let mut body = child
            .stdout
            .take()
            .expect("piped registry body")
            .take(bound as u64 + 1);
        let bytes = io::copy(&mut body, target)?;
        ensure!(
            bytes <= bound as u64,
            "public registry response exceeds its byte bound"
        );
        Ok((bytes, child.wait()?))
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn mirror_scope_is_short_lived_and_repository_specific() {
        use super::*;
        let mut pull = AnonymousPull {
            repository: "library/ubuntu".into(),
            acquired: Instant::now(),
            token: Token(String::new()),
        };
        assert!(pull.reusable_for("library/ubuntu"));
        assert!(!pull.reusable_for("library/alpine"));
        assert!(!pull.reusable_for("ubuntu"));
        pull.acquired -= Duration::from_secs(10);
        assert!(!pull.reusable_for("library/ubuntu"));
    }

    #[test]
    fn only_retry_transient_get_failures_before_the_first_byte() {
        for code in [18, 28, 52, 56, 92] {
            assert!(super::retryable_get(0, Some(code)));
            assert!(!super::retryable_get(1, Some(code)));
        }
        for code in [None, Some(22), Some(60), Some(63)] {
            assert!(!super::retryable_get(0, code));
        }
    }

    #[test]
    fn hub_exchange_is_fixed_origin_bounded_and_does_not_follow_redirects() {
        use super::*;
        let deadline = Instant::now() + Duration::from_secs(1);
        for (request, url) in [
            (
                HubRequest::Token(None),
                "https://auth.docker.io/token?service=registry.docker.io",
            ),
            (
                HubRequest::RegistryCheck,
                "https://registry-1.docker.io/v2/",
            ),
        ] {
            let command = hub_command(request, deadline).unwrap();
            let args: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(args.last(), Some(&url));
            assert!(!args.contains(&"--location"));
            assert!(args.windows(2).any(|a| a == ["--header", "@-"]));
        }
        assert!(hub_command(HubRequest::Token(Some("user/image&scope=evil")), deadline).is_err());
        assert_eq!(hub_response(b"{}\n200".to_vec()).unwrap(), b"{}");
        for status in ["401", "403"] {
            assert!(hub_response(format!("secret\n{status}").into_bytes())
                .unwrap_err()
                .is::<super::super::registry_auth::Unauthorized>());
        }
        for status in ["302", "500"] {
            assert!(!hub_response(format!("secret\n{status}").into_bytes())
                .unwrap_err()
                .to_string()
                .contains("secret"));
        }
        assert!(Token::decode_token(br#"{"access_token":"valid.token-1"}"#).is_ok());
        assert!(Token::decode_token(br#"{"token":"bad\nheader"}"#).is_err());
    }

    use super::*;

    #[test]
    fn pinned_hub_names_normalize_without_accepting_other_registries() {
        let digest = format!("sha256:{}", "a".repeat(64));
        for name in [
            "postgres:16-alpine",
            "postgres",
            "library/postgres",
            "docker.io/library/postgres:16-alpine",
            "index.docker.io/library/postgres",
        ] {
            let reference = format!("{name}@{digest}");
            let (repository, actual) = pinned(&reference).unwrap();
            assert_eq!(repository, "library/postgres");
            assert_eq!(actual, digest);
        }
        for name in [
            "localhost:5000/postgres",
            "example.com/postgres",
            "../postgres",
            "library/../postgres",
            "library/postgres?x",
            "library/Postgres",
            "postgres:bad/tag",
            "user@library/postgres",
        ] {
            assert!(pinned(&format!("{name}@{digest}")).is_err(), "{name}");
        }
    }

    #[test]
    fn pinned_index_verifies_bytes_before_selecting_linux_platform() {
        let child = format!("sha256:{}", "b".repeat(64));
        let intel = format!("sha256:{}", "e".repeat(64));
        let body = serde_json::to_vec(
            &serde_json::json!({"schemaVersion":2,"mediaType":IMAGE_INDEX,
            "manifests":[{"mediaType":IMAGE_MANIFEST,"digest":child,"size":512,
            "platform":{"os":"linux","architecture":"arm64","variant":"v8"}},
            {"mediaType":IMAGE_MANIFEST,"digest":intel,"size":384,
             "platform":{"os":"linux","architecture":"amd64"}}]}),
        )
        .unwrap();
        let digest = format!("sha256:{:x}", Sha256::digest(&body));
        let resolved = verified_manifest(&body, &digest, LinuxPlatform::Arm64).unwrap();
        assert_eq!(resolved.digest, child);
        assert_eq!(resolved.source_digest(), digest);
        let translated = verified_manifest(&body, &digest, LinuxPlatform::Amd64).unwrap();
        assert_eq!(translated.digest, intel);
        assert_eq!(translated.size, 384);
        assert_eq!(translated.source_digest(), digest);
        assert_eq!(
            resolve_manifest(&body, LinuxPlatform::Arm64)
                .unwrap()
                .source_digest(),
            digest
        );
        let mut modified = body.clone();
        modified.push(b' ');
        assert!(verified_manifest(&modified, &digest, LinuxPlatform::Arm64).is_err());
        assert!(verified_manifest(&modified, &digest, LinuxPlatform::Amd64).is_err());
        assert!(verified_manifest(
            &body,
            &format!("sha256:{}", "c".repeat(64)),
            LinuxPlatform::Arm64
        )
        .is_err());
    }

    #[test]
    fn docker_hub_repository_names_validate_before_transport() {
        for (name, repository) in [
            ("alpine", "library/alpine"),
            ("library/alpine", "library/alpine"),
            ("docker.io/alpine", "library/alpine"),
            ("index.docker.io/library/alpine", "library/alpine"),
            ("docker.io/library/busybox", "library/busybox"),
            ("docker.io/library/golang", "library/golang"),
        ] {
            assert_eq!(named(name).unwrap(), repository);
        }
        for name in [
            "alpine:",
            "alpine:.tag",
            "alpine:tag?x",
            "alpine:tag/path",
            "alpine@sha256:dead",
            "http://docker.io/alpine",
            "localhost/alpine",
            "example.com/moby/buildkit",
            "docker.io/library//alpine",
            "docker.io/library/alpine?tag",
        ] {
            assert!(named(name).is_err(), "{name}");
        }
    }

    #[test]
    fn selects_the_verified_arm64_descriptor_and_rejects_other_platforms() {
        let arm_digest = format!("sha256:{}", "ab".repeat(32));
        let index = serde_json::json!({
            "schemaVersion":2, "mediaType": IMAGE_INDEX,
            "manifests": [
                {"platform":{"os":"linux","architecture":"amd64"}},
                {"platform":{"os":"linux","architecture":"arm64","variant":"v9"}},
                {"platform":{"os":"linux","architecture":"arm64","variant":"v8"},
                 "digest":arm_digest, "size":42, "mediaType":IMAGE_MANIFEST}
            ]
        });
        let resolve = |index: &Value| {
            resolve_manifest(&serde_json::to_vec(index).unwrap(), LinuxPlatform::Arm64)
        };
        let descriptor = resolve(&index).unwrap();
        assert_eq!(descriptor.digest, arm_digest);
        assert_eq!(descriptor.size, 42);

        let mut unsupported = index.clone();
        unsupported["manifests"].as_array_mut().unwrap().pop();
        assert!(resolve(&unsupported).is_err());
        for (field, bad) in [
            ("size", serde_json::json!(65537)),
            ("digest", serde_json::json!("sha256:bad")),
            ("mediaType", serde_json::json!(IMAGE_INDEX)),
        ] {
            let mut bad_index = index.clone();
            bad_index["manifests"][2][field] = bad;
            assert!(resolve(&bad_index).is_err());
        }
    }

    #[test]
    fn a_single_manifest_is_content_addressed() {
        let body = br#"{"schemaVersion":2,"mediaType":"application/vnd.docker.distribution.manifest.v2+json"}"#;
        let resolved = resolve_manifest(body, LinuxPlatform::Arm64).unwrap();
        assert_eq!(
            resolved.digest,
            format!("sha256:{:x}", Sha256::digest(body))
        );
        assert_eq!(resolved.size, body.len());
        assert_eq!(
            verified_manifest(body, &resolved.digest, LinuxPlatform::Arm64)
                .unwrap()
                .source_digest(),
            resolved.digest
        );
    }

    #[test]
    fn public_registry_accepts_only_exact_frozen_repository_and_digest() {
        let pins = Pins::frozen().unwrap();
        let (first, digest) = pins.0.first_key_value().unwrap();
        let full = format!("docker.io/{first}");
        assert_eq!(pins.repository(&full, digest), Some(first.as_str()));
        assert!(pins
            .repository(&format!("localhost/{first}"), digest)
            .is_none());
        assert!(pins.repository(&full, "latest").is_none());
        assert!(Pins::default().repository(&full, digest).is_none());
    }
}
