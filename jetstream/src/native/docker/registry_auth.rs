//! Authentication for an explicitly allowlisted local registry origin.

use std::{fmt::Write, net::SocketAddr};

use anyhow::{ensure, Context};
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use serde::Deserialize;

#[derive(Debug, thiserror::Error)]
#[error("registry authentication failed")]
pub(super) struct Unauthorized;

pub(super) fn is_hub_address(address: &str) -> bool {
    let address = address.strip_suffix('/').unwrap_or(address);
    matches!(
        address,
        "docker.io"
            | "index.docker.io"
            | "registry-1.docker.io"
            | "https://docker.io"
            | "https://index.docker.io"
            | "https://registry-1.docker.io"
            | "https://index.docker.io/v1"
            | "https://registry-1.docker.io/v2"
    )
}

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
        Ok(())
    }

    pub(super) fn identity_token(&self) -> Option<&str> {
        self.identitytoken
            .as_deref()
            .filter(|token| !token.is_empty())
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

    pub(super) fn validate_hub_origin(&self) -> anyhow::Result<()> {
        ensure!(
            self.server_address().is_none_or(is_hub_address),
            "registry credentials are for another origin"
        );
        ensure!(
            self.identity_token().is_none() && self.bearer_header().is_none(),
            "Docker Hub login requires username and access-token credentials"
        );
        self.basic_header()?;
        Ok(())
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
        Self::parse_origin(line, "http://", &address.to_string(), repository)
    }

    pub(super) fn parse_https(
        line: &str,
        authority: &str,
        repository: Option<&str>,
    ) -> anyhow::Result<Self> {
        Self::parse_origin(line, "https://", authority, repository)
    }

    fn parse_origin(
        line: &str,
        scheme_prefix: &str,
        authority: &str,
        repository: Option<&str>,
    ) -> anyhow::Result<Self> {
        let (scheme, mut parameters) = line.split_once(' ').unwrap_or((line, ""));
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
        loop {
            let (name, value) = parameters
                .trim_start()
                .split_once('=')
                .context("invalid registry auth challenge")?;
            let (value, tail) = value
                .trim_start()
                .strip_prefix('"')
                .and_then(|value| value.split_once('"'))
                .context("registry challenge fields require quotes")?;
            let target = match name.trim() {
                "realm" => &mut realm,
                "service" => &mut service,
                "scope" => &mut scope,
                _ => anyhow::bail!("unsupported registry challenge field"),
            };
            ensure!(
                target.replace(value).is_none(),
                "duplicate registry challenge field"
            );
            let tail = tail.trim_start();
            if tail.is_empty() {
                break;
            }
            parameters = tail
                .strip_prefix(',')
                .context("invalid registry auth challenge")?;
        }
        let endpoint = realm
            .and_then(|realm| realm.strip_prefix(scheme_prefix))
            .and_then(|rest| rest.split_once('/'))
            .filter(|(host, _)| *host == authority)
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
                        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-:".contains(&byte))
            })
            .context("invalid registry token service")?;
        let service = service.replace(':', "%3A");
        let mut request_target = format!("/{endpoint}?service={service}");
        if let Some(repository) = repository {
            let expected = format!("repository:{repository}:");
            ensure!(
                scope.is_none_or(|value| {
                    value.strip_prefix(&expected).is_some_and(|actions| {
                        actions.split(',').any(|action| action == "pull")
                            && actions
                                .split(',')
                                .all(|action| matches!(action, "pull" | "push"))
                    })
                }),
                "registry requested a different token scope"
            );
            let encoded_repository = repository.replace('/', "%2F");
            request_target.push_str(&format!("&scope=repository%3A{encoded_repository}%3Apull"));
        }
        Ok(Self::Bearer { request_target })
    }
}

pub(super) fn token_authorization(raw: &[u8]) -> anyhow::Result<String> {
    Ok(token_response(raw)?.authorization)
}

pub(super) struct TokenResponse {
    pub(super) authorization: String,
    pub(super) identity_token: Option<String>,
}

pub(super) fn token_response(raw: &[u8]) -> anyhow::Result<TokenResponse> {
    let document: serde_json::Value = serde_json::from_slice(raw)
        .map_err(|_| anyhow::anyhow!("invalid registry token response"))?;
    let token = ["token", "access_token"]
        .into_iter()
        .filter_map(|key| document[key].as_str())
        .find(|value| valid_token(value))
        .context("registry token response is missing a usable bearer token")?;
    let identity_token = document["refresh_token"]
        .as_str()
        .filter(|token| {
            !token.is_empty() && token.len() <= 2048 && !token.chars().any(char::is_control)
        })
        .map(str::to_owned);
    Ok(TokenResponse {
        authorization: format!("Bearer {token}"),
        identity_token,
    })
}

pub(super) fn refresh_form(parameters: &str, identity_token: &str) -> String {
    let mut form = format!("{parameters}&client_id=docker&grant_type=refresh_token&refresh_token=");
    for byte in identity_token.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            form.push(char::from(byte));
        } else {
            write!(form, "%{byte:02X}").expect("write to string");
        }
    }
    form
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_login_keeps_credentials_at_the_selected_origin_and_requests_no_scope() {
        let authority = "registry.test:5443";
        let parse = |realm, scope| {
            Challenge::parse_https(
                &format!("Bearer realm=\"{realm}\",service=\"registry.test\",scope=\"{scope}\""),
                authority,
                None,
            )
        };
        let scope = "repository:fixture/image:pull,push";
        assert!(
            matches!(parse("https://registry.test:5443/token", scope).unwrap(),
            Challenge::Bearer { request_target } if request_target == "/token?service=registry.test")
        );
        for realm in [
            "http://registry.test:5443/token",
            "https://registry.test/token",
            "https://other.test:5443/token",
            "https://registry.test:5443/../token",
            "https://registry.test:5443/token?redirect=elsewhere",
        ] {
            assert!(parse(realm, scope).is_err(), "{realm}");
        }
        assert_eq!(
            token_authorization(br#"{"access_token":"opaque_fixture"}"#).unwrap(),
            "Bearer opaque_fixture"
        );
        assert!(token_authorization(br#"{"token":"unexpected whitespace"}"#).is_err());
    }

    #[test]
    fn refresh_exchange_preserves_opaque_tokens_as_one_form_value() {
        let raw = "{\"token\":\"access-proof\",\"refresh_token\":\"a+b&c=d %✨\"}";
        let tokens = token_response(raw.as_bytes()).unwrap();
        assert_eq!(tokens.authorization, "Bearer access-proof");
        assert_eq!(
            refresh_form(
                "service=owned&scope=repository%3Afixture%2Fimage%3Apull",
                &tokens.identity_token.unwrap()
            ),
            "service=owned&scope=repository%3Afixture%2Fimage%3Apull&client_id=docker&grant_type=refresh_token&refresh_token=a%2Bb%26c%3Dd%20%25%E2%9C%A8"
        );
        assert!(
            token_response(br#"{"token":"access-proof","refresh_token":"\u000a"}"#)
                .unwrap()
                .identity_token
                .is_none()
        );
    }

    #[test]
    fn https_pull_requests_only_pull_for_the_selected_repository() {
        let parse = |scope| {
            Challenge::parse_https(
                &format!("Bearer realm = \"https://registry.test:5443/token\", service=\"registry.test:5443\", scope=\"{scope}\""),
                "registry.test:5443",
                Some("fixture/image"),
            )
        };
        assert!(matches!(
            parse("repository:fixture/image:push,pull").unwrap(),
            Challenge::Bearer { request_target }
                if request_target == "/token?service=registry.test%3A5443&scope=repository%3Afixture%2Fimage%3Apull"
        ));
        assert!(parse("repository:fixture/image:push").is_err());
        assert!(parse("repository:fixture/other:pull").is_err());
        assert!(parse("repository:fixture/image:pull repository:other/image:pull").is_err());
    }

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
