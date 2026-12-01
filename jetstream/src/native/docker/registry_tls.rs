// A trust bundle approves exact HTTPS authorities. Redirects never delegate
// connection policy or credentials to an endpoint specified by the registry.
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::SocketAddrV4;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};

const HEADERS: u64 = 16 * 1024;
const PROFILE_FILE: &str = "registry-trust.json";
const CONFIG_LIMIT: u64 = 16 * 1024;
const CA_LIMIT: u64 = 64 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryTrust {
    authorities: BTreeMap<String, String>,
    #[serde(default)]
    token_authorities: BTreeMap<String, String>,
    proxy: Option<SocketAddrV4>,
}

fn private_file(root: &Path, name: &str, bound: u64) -> anyhow::Result<Vec<u8>> {
    ensure!(
        !name.is_empty()
            && name.len() <= 100
            && name.as_bytes()[0].is_ascii_alphanumeric()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')),
        "invalid registry trust file name"
    );
    let path = root.join(name);
    let input = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)?;
    let info = input.metadata()?;
    ensure!(
        info.is_file()
            && info.uid() == unsafe { libc::geteuid() }
            && info.mode() & 0o022 == 0
            && (1..=bound).contains(&info.len()),
        "invalid registry trust file"
    );
    let mut bytes = Vec::new();
    input.take(bound + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == info.len(),
        "registry trust file changed"
    );
    Ok(bytes)
}

const ACCEPT: &str = concat!(
    "Accept: application/vnd.oci.image.manifest.v1+json, ",
    "application/vnd.docker.distribution.manifest.v2+json, ",
    "application/vnd.oci.image.index.v1+json, ",
    "application/vnd.docker.distribution.manifest.list.v2+json",
);

pub struct Trust {
    authorities: BTreeMap<String, Vec<u8>>,
    token_authorities: BTreeMap<String, String>,
    proxy: Option<SocketAddrV4>,
}

#[derive(Debug, Eq, PartialEq)]
struct Destination<'a> {
    authority: &'a str,
    path: &'a str,
}

pub fn valid_authority(value: &str) -> bool {
    let host = match value.split_once(':') {
        Some((name, port)) => match port.parse::<u16>() {
            Ok(num) if num != 0 && num.to_string() == port => name,
            _ => return false,
        },
        None => value,
    };
    !host.is_empty()
        && host.len() <= 253
        && host.bytes().all(|part| {
            part.is_ascii_lowercase() || part.is_ascii_digit() || matches!(part, b'.' | b'-')
        })
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

fn valid_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && path.len() <= 2048
        && path
            .bytes()
            .all(|part| (0x21..=0x7e).contains(&part) && !matches!(part, b'\\' | b'#'))
        && path.split('/').all(|part| !matches!(part, "." | ".."))
}

impl<'a> Destination<'a> {
    fn redirect(value: &'a str) -> anyhow::Result<Self> {
        let (authority, tail) = value
            .strip_prefix("https://")
            .and_then(|url| url.split_once('/'))
            .context("registry redirect requires absolute HTTPS")?;
        let path = &value[value.len() - tail.len() - 1..];
        ensure!(
            valid_authority(authority) && valid_path(path),
            "invalid registry redirect target"
        );
        Ok(Self { authority, path })
    }
}

pub struct Reply {
    pub status: u16,
    pub challenge: Option<String>,
    pub bytes: u64,
}

#[derive(Clone, Copy)]
enum RequestData<'a> {
    Get(Option<&'a str>),
    TokenForm(&'a str),
}

impl Trust {
    pub fn load(profile: &Path, file: &Path) -> anyhow::Result<Self> {
        ensure!(
            file == profile.join(PROFILE_FILE),
            "registry trust requires the profile file"
        );
        let directory = std::fs::symlink_metadata(profile)?;
        ensure!(
            profile.canonicalize()? == profile
                && directory.is_dir()
                && directory.uid() == unsafe { libc::geteuid() }
                && directory.mode() & 0o022 == 0,
            "registry trust profile has unsafe ownership"
        );
        let config: RegistryTrust =
            serde_json::from_slice(&private_file(profile, PROFILE_FILE, CONFIG_LIMIT)?)
                .context("invalid registry trust configuration")?;
        ensure!(
            (1..=8).contains(&config.authorities.len()),
            "invalid registry trust authorities"
        );
        let mut authorities = BTreeMap::new();
        for (authority, filename) in config.authorities {
            ensure!(
                filename.ends_with(".pem"),
                "registry trust requires a PEM certificate"
            );
            let certificate = private_file(profile, &filename, CA_LIMIT)?;
            let text = std::str::from_utf8(&certificate).context("invalid registry CA encoding")?;
            ensure!(
                text.contains("-----BEGIN CERTIFICATE-----")
                    && text.contains("-----END CERTIFICATE-----")
                    && !text.contains("PRIVATE KEY-----")
                    && !text.contains('\0'),
                "invalid registry CA bundle"
            );
            authorities.insert(authority, certificate);
        }
        Self::new(authorities, config.token_authorities, config.proxy)
    }

    fn new(
        authorities: BTreeMap<String, Vec<u8>>,
        token_authorities: BTreeMap<String, String>,
        proxy: Option<SocketAddrV4>,
    ) -> anyhow::Result<Self> {
        ensure!(
            (1..=8).contains(&authorities.len())
                && authorities.keys().all(|key| valid_authority(key)),
            "invalid registry trust authorities"
        );
        ensure!(
            token_authorities.iter().all(|(registry, issuer)| {
                authorities.contains_key(registry) && authorities.contains_key(issuer)
            }),
            "registry token authority requires two approved HTTPS authorities"
        );
        ensure!(
            proxy.is_none_or(|proxy| proxy.ip().is_loopback() && proxy.port() != 0),
            "invalid approved registry proxy"
        );
        Ok(Self {
            authorities,
            token_authorities,
            proxy,
        })
    }

    pub fn allows(&self, origin: &str) -> bool {
        self.authorities.contains_key(origin)
    }

    pub fn token_authority<'a>(&'a self, registry: &'a str) -> &'a str {
        self.token_authorities
            .get(registry)
            .map_or(registry, String::as_str)
    }

    pub fn get(
        &self,
        origin: &str,
        path: &str,
        authorization: Option<&str>,
        allow_redirect: bool,
        bound: usize,
        deadline: Instant,
        storage: &Path,
        output: &mut impl Write,
    ) -> anyhow::Result<Reply> {
        ensure!(valid_path(path), "invalid trusted registry path");
        let mut target = Destination {
            authority: origin,
            path,
        };
        let mut authorization = authorization;
        let location;
        let mut response = self.request(
            &target,
            RequestData::Get(authorization),
            bound,
            deadline,
            storage,
        )?;
        if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
            ensure!(allow_redirect, "trusted registry response may not redirect");
            location = response
                .location
                .take()
                .context("registry redirect did not name a destination")?;
            target = Destination::redirect(&location)?;
            ensure!(
                self.allows(target.authority),
                "registry redirect authority is not approved"
            );
            if target.authority != origin {
                authorization = None;
            }
            response = self.request(
                &target,
                RequestData::Get(authorization),
                bound,
                deadline,
                storage,
            )?;
            ensure!(
                !matches!(response.status, 301 | 302 | 303 | 307 | 308),
                "registry redirect limit exceeded"
            );
        }
        let bytes = if response.status == 200 {
            io::copy(&mut response.body.reopen()?.take(bound as u64 + 1), output)?
        } else {
            0
        };
        ensure!(
            bytes <= bound as u64,
            "HTTPS registry response exceeds its byte bound"
        );
        Ok(Reply {
            status: response.status,
            // A blob mirror may serve bytes, but it cannot negotiate
            // credentials for the configured registry.
            challenge: response.challenge.filter(|_| target.authority == origin),
            bytes,
        })
    }

    pub fn post_token(
        &self,
        authority: &str,
        path: &str,
        form: &str,
        deadline: Instant,
        storage: &Path,
    ) -> anyhow::Result<(u16, Vec<u8>)> {
        const LIMIT: usize = 16 * 1024;
        ensure!(valid_path(path), "invalid trusted token path");
        let target = Destination { authority, path };
        let response = self.request(
            &target,
            RequestData::TokenForm(form),
            LIMIT,
            deadline,
            storage,
        )?;
        let mut bytes = Vec::new();
        if response.status == 200 {
            response
                .body
                .reopen()?
                .take(LIMIT as u64 + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() <= LIMIT,
                "HTTPS token response exceeds its byte bound"
            );
        }
        Ok((response.status, bytes))
    }

    fn request(
        &self,
        target: &Destination<'_>,
        data: RequestData<'_>,
        bound: usize,
        deadline: Instant,
        storage: &Path,
    ) -> anyhow::Result<Transfer> {
        let ca = self
            .authorities
            .get(target.authority)
            .context("HTTPS registry authority is not approved")?;
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(30));
        ensure!(!remaining.is_zero(), "HTTPS registry deadline elapsed");
        let headers = tempfile::NamedTempFile::new_in(storage)?;
        let body = tempfile::NamedTempFile::new_in(storage)?;
        let mut cert = tempfile::NamedTempFile::new_in(storage)?;
        cert.write_all(ca)?;
        cert.flush()?;
        let endpoint = format!("https://{}{}", target.authority, target.path);
        let proxy = self
            .proxy
            .map(|proxy| format!("http://{proxy}"))
            .unwrap_or_default();
        let mut command = Command::new("/usr/bin/curl");
        command.env_clear().args([
            "--disable",
            "--silent",
            "--proto",
            "=https",
            "--globoff",
            "--proxy",
            &proxy,
            "--noproxy",
            "",
            "--suppress-connect-headers",
            "--connect-timeout",
            "5",
            "--max-time",
            &format!("{:.3}", remaining.as_secs_f64()),
            "--max-filesize",
            &bound.to_string(),
            "--header",
            ACCEPT,
            "--cacert",
        ]);
        command
            .arg(cert.path())
            .arg("--dump-header")
            .arg(headers.path())
            .arg("--output")
            .arg(body.path())
            .args(["--write-out", "%{http_code}", "--url", &endpoint]);
        match data {
            RequestData::Get(Some(value)) => {
                ensure!(
                    value.len() <= 8192 && value.bytes().all(|part| (0x20..=0x7e).contains(&part)),
                    "invalid private registry authorization"
                );
                command.args(["--header", "@-"]).stdin(Stdio::piped());
            }
            RequestData::TokenForm(form) => {
                ensure!(
                    form.len() <= 8192,
                    "registry token form exceeds its byte bound"
                );
                command
                    .args([
                        "--header",
                        "Content-Type: application/x-www-form-urlencoded",
                        "--data-binary",
                        "@-",
                    ])
                    .stdin(Stdio::piped());
            }
            RequestData::Get(None) => {
                command.stdin(Stdio::null());
            }
        }
        let mut child = command
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        if !matches!(data, RequestData::Get(None)) {
            let sent = child
                .stdin
                .take()
                .context("missing registry request pipe")
                .and_then(|mut pipe| {
                    match data {
                        RequestData::Get(Some(value)) => writeln!(pipe, "Authorization: {value}")?,
                        RequestData::TokenForm(form) => pipe.write_all(form.as_bytes())?,
                        RequestData::Get(None) => unreachable!(),
                    }
                    Ok(())
                });
            if let Err(error) = sent {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
        let status = child.wait()?;
        if matches!(status.code(), Some(60 | 77)) {
            anyhow::bail!("HTTPS registry certificate verification failed");
        }
        ensure!(status.success(), "HTTPS registry transport failed");
        let mut report = Vec::with_capacity(3);
        child
            .stdout
            .take()
            .context("missing registry status pipe")?
            .take(4)
            .read_to_end(&mut report)?;
        ensure!(
            report.len() == 3,
            "HTTPS registry returned an invalid status"
        );
        let status = std::str::from_utf8(&report)?.parse::<u16>()?;
        ensure!(
            (100..=599).contains(&status),
            "HTTPS registry returned an invalid status"
        );
        let mut data = Vec::new();
        headers.reopen()?.take(HEADERS + 1).read_to_end(&mut data)?;
        ensure!(
            data.len() <= HEADERS as usize,
            "HTTPS registry response headers exceed their bound"
        );
        let headers = std::str::from_utf8(&data)?;
        let (location, challenge) = response_fields(headers)?;
        Ok(Transfer {
            status,
            location,
            challenge,
            body,
        })
    }
}

struct Transfer {
    status: u16,
    location: Option<String>,
    challenge: Option<String>,
    body: tempfile::NamedTempFile,
}

fn response_fields(headers: &str) -> anyhow::Result<(Option<String>, Option<String>)> {
    let fields = headers
        .trim_end_matches("\r\n")
        .rsplit("\r\n\r\n")
        .next()
        .context("missing TLS response headers")?;
    ensure!(fields.starts_with("HTTP/"), "invalid TLS response headers");
    let mut location = None;
    let mut challenge = None;
    for line in fields.lines().skip(1) {
        let (field, value) = line
            .split_once(':')
            .context("invalid TLS response header")?;
        let marker = if field.eq_ignore_ascii_case("Location") {
            &mut location
        } else if field.eq_ignore_ascii_case("WWW-Authenticate") {
            &mut challenge
        } else {
            continue;
        };
        ensure!(
            marker.is_none(),
            "multiple registry response control headers"
        );
        *marker = Some(value.trim().to_owned());
    }
    Ok((location, challenge))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_exact_https_url_can_select_an_approved_redirect_authority() {
        let valid =
            Destination::redirect("https://mirror.conjet.test:49152/download/blob").unwrap();
        assert_eq!(valid.authority, "mirror.conjet.test:49152");
        assert_eq!(valid.path, "/download/blob");
        for invalid in [
            "http://mirror.conjet.test/download",
            "https://known.test@other.test/path",
            "https://known.test:0/path",
            "https://known.test:00443/path",
            "https://known.test//other.test",
            "https://known.test/../target",
        ] {
            assert!(Destination::redirect(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn loads_only_owned_profile_certificates_and_rejects_links_and_private_keys() {
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let profile = scratch.path().canonicalize().unwrap();
        let config = profile.join(PROFILE_FILE);
        let write = |name| {
            std::fs::write(
                &config,
                serde_json::to_vec(&serde_json::json!({
                    "authorities":{"registry.example.test:443":name},
                    "proxy":"127.0.0.1:39225"
                }))
                .unwrap(),
            )
            .unwrap();
        };
        let ca = profile.join("registry.pem");
        std::fs::write(
            &ca,
            b"-----BEGIN CERTIFICATE-----\nproof\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        write("registry.pem");
        let trust = Trust::load(&profile, &config).unwrap();
        assert!(trust.allows("registry.example.test:443"));
        assert!(!trust.allows("registry.example.test"));
        assert!(!trust.allows("mirror.example.test:443"));

        symlink(&ca, profile.join("linked.pem")).unwrap();
        write("linked.pem");
        assert!(Trust::load(&profile, &config).is_err());
        write("../registry.pem");
        assert!(Trust::load(&profile, &config).is_err());
        write("registry.pem");
        std::fs::write(&ca, b"-----BEGIN PRIVATE KEY-----\n").unwrap();
        assert!(Trust::load(&profile, &config).is_err());
    }

    #[test]
    fn only_an_explicit_registry_mapping_can_select_a_separate_token_authority() {
        let registry = "registry.example.test:5443";
        let issuer = "auth.example.test:7443";
        let mirror = "mirror.example.test:6443";
        let authorities = BTreeMap::from([
            (registry.into(), vec![]),
            (issuer.into(), vec![]),
            (mirror.into(), vec![]),
        ]);
        let default = Trust::new(authorities.clone(), BTreeMap::new(), None).unwrap();
        assert_eq!(default.token_authority(registry), registry);

        let routing = BTreeMap::from([(registry.into(), issuer.into())]);
        let trust = Trust::new(authorities.clone(), routing, None).unwrap();
        assert_eq!(trust.token_authority(registry), issuer);
        assert_eq!(trust.token_authority(mirror), mirror);

        for (from, to) in [
            ("unknown.example.test:5443", issuer),
            (registry, "auth.example.test"),
            (registry, "auth.example.test:7444"),
        ] {
            let routing = BTreeMap::from([(from.into(), to.into())]);
            assert!(Trust::new(authorities.clone(), routing, None).is_err());
        }
    }

    #[test]
    fn rejects_ambiguous_registry_control_headers() {
        let response =
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://known.test/path\r\n\r\n";
        assert_eq!(
            response_fields(response).unwrap().0.as_deref(),
            Some("https://known.test/path")
        );
        let invalid = "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://known.test/path\r\nlocation: https://other.test/\r\n\r\n";
        assert!(response_fields(invalid).is_err());
    }
}
