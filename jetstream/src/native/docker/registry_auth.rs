//! Authentication for an explicitly allowlisted local registry origin.

use std::net::SocketAddr;

use anyhow::{ensure, Context};
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
#[error("registry authentication failed")]
pub(super) struct Unauthorized;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Credentials {
    username: Option<String>,
    password: Option<String>,
    email: Option<String>,
    serveraddress: Option<String>,
    identitytoken: Option<String>,
    registrytoken: Option<String>,
}

impl Credentials {
    pub(super) fn decode(encoded: &str) -> anyhow::Result<Self> {
        if encoded.is_empty() {
            return Ok(Self::default());
        }
        ensure!(
            encoded.len() <= 8192,
            "registry authentication exceeds its bound"
        );
        let data = URL_SAFE
            .decode(encoded)
            .or_else(|_| URL_SAFE_NO_PAD.decode(encoded))
            .map_err(|_| anyhow::anyhow!("invalid registry authentication encoding"))?;
        Self::from_json(&data)
    }

    pub(super) fn from_json(data: &[u8]) -> anyhow::Result<Self> {
        ensure!(
            data.len() <= 8192,
            "registry authentication exceeds its bound"
        );
        let credentials: Self = serde_json::from_slice(data)
            .map_err(|_| anyhow::anyhow!("invalid registry authentication fields"))?;
        let values = [
            &credentials.username,
            &credentials.password,
            &credentials.email,
            &credentials.serveraddress,
            &credentials.identitytoken,
            &credentials.registrytoken,
        ];
        ensure!(
            values
                .into_iter()
                .flatten()
                .all(|value| value.len() <= 2048 && !value.chars().any(char::is_control)),
            "invalid registry authentication fields"
        );
        ensure!(
            credentials
                .username
                .as_deref()
                .is_none_or(|name| !name.contains(':')),
            "invalid registry username"
        );
        if let Some(token) = credentials
            .registrytoken
            .as_deref()
            .filter(|token| !token.is_empty())
        {
            ensure!(valid_token(token), "invalid registry bearer token format");
        }
        Ok(credentials)
    }

    pub(super) fn server_address(&self) -> Option<&str> {
        self.serveraddress
            .as_deref()
            .filter(|value| !value.is_empty())
    }

    pub(super) fn is_anonymous(&self) -> bool {
        [
            &self.username,
            &self.password,
            &self.identitytoken,
            &self.registrytoken,
        ]
        .into_iter()
        .all(|field| field.as_deref().is_none_or(str::is_empty))
    }

    pub(super) fn validate_origin(&self, address: SocketAddr) -> anyhow::Result<()> {
        ensure!(
            address.ip().is_loopback(),
            "registry credentials require a loopback origin"
        );
        if let Some(server) = self.serveraddress.as_deref().filter(|s| !s.is_empty()) {
            let authority = server.strip_prefix("http://").unwrap_or(server);
            let authority = authority.strip_suffix('/').unwrap_or(authority);
            ensure!(
                authority == address.to_string(),
                "registry credentials are for another origin"
            );
        }
        ensure!(
            self.identitytoken.as_deref().is_none_or(str::is_empty),
            "registry refresh tokens are unavailable for local HTTP pulls"
        );
        Ok(())
    }

    pub(super) fn validate_tls_origin(&self, authority: &str) -> anyhow::Result<()> {
        if let Some(server) = self
            .serveraddress
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            let server = server.strip_prefix("https://").unwrap_or(server);
            ensure!(
                server.strip_suffix('/').unwrap_or(server) == authority,
                "registry credentials are for another origin"
            );
        }
        ensure!(
            self.identitytoken.as_deref().is_none_or(str::is_empty),
            "registry refresh tokens are unavailable for scoped HTTPS pulls"
        );
        Ok(())
    }

    pub(super) fn basic_header(&self) -> anyhow::Result<String> {
        let name = self
            .username
            .as_deref()
            .filter(|name| !name.is_empty())
            .context("the registry requested credentials without a username")?;
        let password = self.password.as_deref().unwrap_or_default();
        Ok(format!(
            "Basic {}",
            STANDARD.encode(format!("{name}:{password}"))
        ))
    }

    pub(super) fn bearer_header(&self) -> Option<String> {
        Some(format!(
            "Bearer {}",
            self.registrytoken.as_deref().filter(|s| !s.is_empty())?
        ))
    }
}

pub(super) fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 4096
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~+/=".contains(&byte))
}

pub(super) enum Challenge {
    Basic,
    Bearer { request_target: String },
}

impl Challenge {
    pub(super) fn parse(
        line: &str,
        address: SocketAddr,
        repository: Option<&str>,
    ) -> anyhow::Result<Self> {
        let (scheme, parameters) = line
            .split_once(' ')
            .context("invalid registry auth challenge")?;
        if scheme.eq_ignore_ascii_case("basic") {
            return Ok(Self::Basic);
        }
        ensure!(
            scheme.eq_ignore_ascii_case("bearer"),
            "unsupported registry auth challenge"
        );
        let mut realm = None;
        let mut service = None;
        let mut scope = None;
        for field in parameters.split(',') {
            let (name, value) = field
                .trim()
                .split_once('=')
                .context("invalid registry auth challenge")?;
            let value = value
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .context("registry challenge fields require quotes")?;
            let target = match name {
                "realm" => &mut realm,
                "service" => &mut service,
                "scope" => &mut scope,
                _ => anyhow::bail!("unsupported registry challenge field"),
            };
            ensure!(
                target.replace(value).is_none(),
                "duplicate registry challenge field"
            );
        }
        let endpoint = realm
            .and_then(|realm| realm.strip_prefix("http://"))
            .and_then(|rest| rest.split_once('/'))
            .filter(|(authority, _)| *authority == address.to_string())
            .map(|(_, path)| path)
            .filter(|path| {
                !path.is_empty()
                    && path.len() <= 256
                    && path.split('/').all(|part| {
                        !matches!(part, "" | "." | "..")
                            && part
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                    })
            })
            .context("registry token realm is outside the selected origin")?;
        let service = service
            .filter(|name| {
                !name.is_empty()
                    && name.len() <= 128
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            })
            .context("invalid registry token service")?;
        let mut request_target = format!("/{endpoint}?service={service}");
        if let Some(repository) = repository {
            let expected = format!("repository:{repository}:pull");
            ensure!(
                scope.is_none_or(|value| value == expected),
                "registry requested a different token scope"
            );
            let encoded_repository = repository.replace('/', "%2F");
            request_target.push_str(&format!("&scope=repository%3A{encoded_repository}%3Apull"));
        }
        Ok(Self::Bearer { request_target })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_optional_nulls_and_refuses_mismatched_origin() {
        let data = br#"{"username":"fixture","password":"temporary","identitytoken":null,"registrytoken":null,"email":null,"serveraddress":"127.0.0.1:8123"}"#;
        let auth = Credentials::decode(&URL_SAFE_NO_PAD.encode(data)).unwrap();
        assert!(!auth.is_anonymous());
        assert!(auth
            .validate_origin("127.0.0.1:8123".parse().unwrap())
            .is_ok());
        assert!(auth
            .validate_origin("127.0.0.1:8124".parse().unwrap())
            .is_err());
        assert!(auth.basic_header().unwrap().starts_with("Basic "));
        assert!(Credentials::decode("e30").unwrap().is_anonymous());
    }

    #[test]
    fn login_never_requests_repository_permissions() {
        let address = "127.0.0.1:8123".parse().unwrap();
        let challenge = r#"Bearer realm="http://127.0.0.1:8123/token",service="owned",scope="repository:fixture/image:push""#;
        assert!(matches!(
            Challenge::parse(challenge, address, None).unwrap(),
            Challenge::Bearer { request_target } if request_target == "/token?service=owned"
        ));
        assert!(Challenge::parse(challenge, "127.0.0.1:8124".parse().unwrap(), None).is_err());
    }

    #[test]
    fn token_challenge_is_scoped_to_the_exact_origin_and_repository() {
        let address = "127.0.0.1:8123".parse().unwrap();
        let parse = |realm, scope| {
            Challenge::parse(
                &format!("Bearer realm=\"{realm}\",service=\"example\",scope=\"{scope}\""),
                address,
                Some("owned/canary"),
            )
        };
        assert!(matches!(
            parse("http://127.0.0.1:8123/token", "repository:owned/canary:pull").unwrap(),
            Challenge::Bearer { request_target }
                if request_target == "/token?service=example&scope=repository%3Aowned%2Fcanary%3Apull"
        ));
        for url in [
            "http://127.0.0.1:8124/token",
            "http://127.0.0.1:8123/../token",
            "http://127.0.0.1:8123/token?redirect=elsewhere",
        ] {
            assert!(parse(url, "repository:owned/canary:pull").is_err());
        }
        assert!(parse("http://127.0.0.1:8123/token", "repository:owned/other:pull").is_err());
    }
}
