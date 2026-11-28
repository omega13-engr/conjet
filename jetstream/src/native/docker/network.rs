use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use anyhow::{ensure, Context};
use conjet_launch_service::handshake::hex;
use conjet_launch_service::spec::{valid_service_alias, BridgeScope};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::request::{falsey, name, object, options};
use super::{container_store, Owner, Rejected};

const FILE: &str = "networks.json";
const LIMIT: usize = 2 * 1024 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Network {
    pub id: String,
    pub name: String,
    pub scope: BridgeScope,
    pub(super) labels: Value,
}

#[derive(Clone)]
pub(super) struct Attachment {
    pub network: Network,
    pub aliases: Vec<String>,
    pub alias_project: Option<String>,
}

impl Network {
    pub(super) fn built_in(boot: &str) -> Self {
        Self {
            id: hex(&Sha256::digest(format!("conjet-docker-bridge/{boot}"))),
            name: "bridge".into(),
            scope: BridgeScope::BuiltIn,
            labels: json!({}),
        }
    }

    pub(super) fn new(data: &Value, id: String, subnet: u8) -> Result<Self, Rejected> {
        let fields = object(data, "network creation body")?
            .ok_or_else(|| Rejected::bad("expected network creation body"))?;
        options(
            fields,
            &[
                "Name",
                "Driver",
                "Internal",
                "Labels",
                "CheckDuplicate",
                "IPAM",
            ],
            "network ",
        )?;
        let name = data["Name"]
            .as_str()
            .filter(|value| valid_custom_name(value))
            .ok_or_else(|| Rejected::bad("invalid private bridge name"))?;
        if !data["Driver"].is_null() && data["Driver"] != "" && data["Driver"] != "bridge" {
            return Err(Rejected::bad(
                "native networking requires the bridge driver",
            ));
        }
        let routed = match &data["Internal"] {
            Value::Bool(true) => false,
            Value::Null | Value::Bool(false) => true,
            _ => return Err(Rejected::bad("invalid bridge Internal option")),
        };
        let scope = BridgeScope::custom(subnet, routed)
            .ok_or_else(|| Rejected::internal("invalid private bridge subnet"))?;
        if let Some(ipam) = object(&data["IPAM"], "IPAM")? {
            options(ipam, &["Driver"], "IPAM ")?;
            if !matches!(data["IPAM"]["Driver"].as_str(), None | Some("" | "default")) {
                return Err(Rejected::bad("custom IPAM drivers are unsupported"));
            }
        }
        let mut labels = json!({});
        if let Some(configured) = object(&data["Labels"], "network labels")? {
            if !configured.values().all(Value::is_string) {
                return Err(Rejected::bad("network label values must be strings"));
            }
            labels = data["Labels"].clone();
        }
        Ok(Self {
            id,
            name: name.to_owned(),
            scope,
            labels,
        })
    }

    pub(super) fn matches(&self, reference: &str) -> bool {
        reference == self.name || reference == self.id || reference == &self.id[..12]
    }

    pub(super) fn inspect(&self, endpoints: Value) -> Value {
        json!({
            "Name": self.name, "Id": self.id, "Scope":"local", "Driver":"bridge",
            "EnableIPv4":true, "EnableIPv6":false,
            "Internal":self.scope == BridgeScope::BuiltIn || !self.scope.has_default_route(), "Attachable":false,
            "IPAM":{"Driver":"default","Config":[
                {"Subnet":format!("198.18.{}.0/28", self.scope.subnet()),"Gateway":self.scope.gateway().to_string()}]},
            "Labels":self.labels, "Containers":endpoints
        })
    }
}

fn valid_custom_name(value: &str) -> bool {
    name(value) && !matches!(value, "none" | "host" | "bridge" | "default")
}

fn validate_custom(networks: &[Network]) -> anyhow::Result<()> {
    let mut names = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut subnets = BTreeSet::new();
    for network in networks {
        ensure!(
            valid_custom_name(&network.name) && names.insert(&network.name),
            "invalid or duplicate saved bridge name"
        );
        ensure!(
            conjet_launch_service::spec::valid_retained_layer_id(&network.id)
                && ids.insert(&network.id[..12]),
            "invalid or duplicate saved bridge identity"
        );
        ensure!(
            network.scope != BridgeScope::BuiltIn && subnets.insert(network.scope.subnet()),
            "invalid or duplicate saved bridge scope"
        );
        ensure!(
            network
                .labels
                .as_object()
                .is_some_and(|labels| labels.values().all(Value::is_string)),
            "invalid saved bridge labels"
        );
    }
    Ok(())
}

pub(super) fn load(root: &Path) -> anyhow::Result<Vec<Network>> {
    let path = root.join(FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        result => result?,
    };
    let bytes = super::super::oci_stage::read_bounded(root, &path, LIMIT)?;
    let networks = serde_json::from_slice::<Vec<Network>>(&bytes)
        .context("invalid saved private bridge file")?;
    validate_custom(&networks)?;
    Ok(networks)
}

pub(super) fn save(root: &Path, networks: &[Network]) -> anyhow::Result<()> {
    validate_custom(networks)?;
    let bytes = serde_json::to_vec(networks)?;
    ensure!(
        bytes.len() <= LIMIT,
        "private bridge records exceed capacity"
    );
    container_store::atomic_write(root, FILE, &bytes)
}

impl Attachment {
    pub(super) fn new(
        network: &Network,
        endpoint: &Value,
        default: &str,
    ) -> Result<Self, Rejected> {
        if let Some(fields) = object(endpoint, "network endpoint")? {
            options(fields, &["Aliases", "NetworkID"], "endpoint ")?;
            if !falsey(&endpoint["NetworkID"]) && endpoint["NetworkID"] != network.id {
                return Err(Rejected::bad("network identity mismatch"));
            }
        }
        let aliases = match &endpoint["Aliases"] {
            Value::Null => vec![default.to_owned()],
            Value::Array(names) if names.is_empty() => vec![default.to_owned()],
            Value::Array(names) if names.len() <= 2 => names
                .iter()
                .map(|name| {
                    name.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| Rejected::bad("invalid endpoint alias"))
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => {
                return Err(Rejected::bad(
                    "at most two private DNS aliases per endpoint are supported",
                ))
            }
        };
        if aliases.iter().enumerate().any(|(index, alias)| {
            !conjet_launch_service::spec::valid_network_alias(alias)
                || aliases[..index]
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(alias))
        }) {
            return Err(Rejected::bad("invalid private DNS alias"));
        }
        Ok(Self {
            network: network.clone(),
            aliases,
            alias_project: None,
        })
    }

    pub(super) fn inspect(&self, address: Option<&str>) -> Value {
        json!({"NetworkID":self.network.id, "Aliases":self.aliases,
               "Gateway":address.map(|_| self.network.scope.gateway().to_string()).unwrap_or_default(),
               "IPAddress":address.unwrap_or(""),
               "IPPrefixLen":address.map_or(0, |_| 28)})
    }
}

pub(super) fn record_attachment(config: &mut Value, attachment: Option<&Attachment>) {
    let (mode, networking) = attachment.map_or_else(
        || ("none", Value::Null),
        |entry| {
            let name = entry.network.name.as_str();
            (
                name,
                json!({"EndpointsConfig":{(name):{"Aliases":entry.aliases}}}),
            )
        },
    );
    config["HostConfig"]["NetworkMode"] = json!(mode);
    config["NetworkingConfig"] = networking;
}

pub(super) fn configured(
    data: &Value,
    built_in: &Network,
    custom: &[Network],
    name: &str,
) -> Result<Option<Attachment>, Rejected> {
    let explicit = match &data["HostConfig"]["NetworkMode"] {
        Value::Null => None,
        Value::String(mode) if matches!(mode.as_str(), "" | "default") => None,
        Value::String(mode) => Some(mode.as_str()),
        _ => return Err(Rejected::bad("invalid Docker network mode")),
    };
    if explicit == Some("none") {
        return Ok(None);
    }
    let config = &data["NetworkingConfig"];
    if let Some(fields) = object(config, "networking configuration")? {
        options(fields, &["EndpointsConfig"], "networking ")?;
    }
    let endpoints = object(&config["EndpointsConfig"], "network endpoints")?;
    let single_endpoint = if let Some(endpoints) = endpoints {
        if endpoints.len() > 1 {
            return Err(Rejected::bad(
                "only one private bridge endpoint is supported",
            ));
        }
        endpoints.iter().next()
    } else {
        None
    };
    let mode = explicit
        .or_else(|| single_endpoint.map(|(reference, _)| reference.as_str()))
        .filter(|mode| *mode != "default")
        .unwrap_or("bridge");
    let network = std::iter::once(built_in)
        .chain(custom)
        .find(|network| network.matches(mode))
        .ok_or_else(|| Rejected::bad("unknown private bridge or unsupported network mode"))?;
    let endpoint = if let Some((reference, data)) = single_endpoint {
        if !network.matches(reference)
            && !(network.scope == BridgeScope::BuiltIn && reference == "default")
        {
            return Err(Rejected::bad(
                "only one private bridge endpoint is supported",
            ));
        }
        data
    } else {
        &Value::Null
    };
    let mut attachment = Attachment::new(network, endpoint, name)?;
    let labels = &data["Labels"];
    attachment.alias_project = match (
        attachment.aliases.as_slice(),
        labels["com.docker.compose.project"].as_str(),
        labels["com.docker.compose.container-number"].as_str(),
    ) {
        ([primary, alias], Some(project), Some(number))
            if network.scope != BridgeScope::BuiltIn
                && network.labels["com.docker.compose.project"] == project
                && labels["com.docker.compose.service"] == alias.as_str()
                && primary == &format!("{project}-{alias}-{number}")
                && valid_service_alias(project, primary, alias) =>
        {
            Some(project.into())
        }
        _ => None,
    };
    Ok(Some(attachment))
}

pub(super) fn change(
    owner: &Owner,
    reference: &str,
    body: &Value,
    connect: bool,
) -> Result<(), Rejected> {
    let fields = object(body, "network change body")?
        .ok_or_else(|| Rejected::bad("expected network change body"))?;
    options(
        fields,
        if connect {
            &["Container", "EndpointConfig"]
        } else {
            &["Container"]
        },
        "network change ",
    )?;
    let container = body["Container"]
        .as_str()
        .filter(|value| name(value))
        .ok_or_else(|| Rejected::bad("invalid Docker container name or ID"))?;
    let item = owner.lookup(container)?;
    owner.change_network(reference, &item, connect.then_some(&body["EndpointConfig"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_one_internal_default_ipam_bridge() {
        let body = json!({"Name":"isolated","Driver":"bridge","Internal":true,"IPAM":{"Driver":"default"}});
        let id = "a".repeat(64);
        let network = Network::new(&body, id.clone(), 0).unwrap();
        assert!(network.matches(&id[..12]));
        let routed =
            Network::new(&json!({"Name":"isolated","Internal":false}), id.clone(), 0).unwrap();
        assert_eq!(routed.scope, BridgeScope::CustomRouted);
        assert_eq!(routed.inspect(json!({}))["Internal"], false);
        for invalid in [
            json!({"Name":"none","Internal":true}),
            json!({"Name":"isolated","Driver":"host","Internal":true}),
            json!({"Name":"isolated","Internal":true,"IPAM":{"Config":[{"Subnet":"192.0.2.0/24"}]}}),
            json!({"Name":"isolated","Internal":"false"}),
        ] {
            assert!(Network::new(&invalid, id.clone(), 0).is_err());
        }
    }

    #[test]
    fn sole_sdk_endpoint_selects_owned_bridge_when_network_mode_is_implicit() {
        let built_in = Network::built_in("test");
        let id = "a".repeat(64);
        let network =
            Network::new(&json!({"Name":"fixture","Internal":true}), id.clone(), 0).unwrap();
        let custom = std::slice::from_ref(&network);
        for mode in [Value::Null, json!(""), json!("default")] {
            let data = json!({"HostConfig":{"NetworkMode":mode},
            "NetworkingConfig":{"EndpointsConfig":{"fixture":{
                "NetworkID":id, "Aliases":["peer"]
            }}}});
            let attached = configured(&data, &built_in, custom, "default")
                .unwrap()
                .unwrap();
            assert_eq!(attached.network.id, id);
            assert_eq!(attached.aliases, ["peer"]);
        }
        let wrong = json!({"NetworkingConfig":{"EndpointsConfig":{"fixture":{
            "NetworkID":built_in.id, "Aliases":["peer"]
        }}}});
        assert!(configured(&wrong, &built_in, custom, "default").is_err());
    }

    #[test]
    fn rejects_wrong_network_and_duplicate_endpoint_selectors() {
        let id = "a".repeat(64);
        let network =
            Network::new(&json!({"Name":"isolated","Internal":true}), id.clone(), 0).unwrap();
        let mut request = json!({
            "HostConfig":{"NetworkMode":"isolated"},
            "NetworkingConfig":{"EndpointsConfig":{"isolated":{"Aliases":["service"]}}}
        });
        let built_in = Network::built_in("test");
        let entry = configured(
            &request,
            &built_in,
            std::slice::from_ref(&network),
            "default",
        )
        .unwrap()
        .unwrap();
        assert_eq!(entry.aliases, ["service"]);
        assert!(configured(&request, &built_in, &[], "default").is_err());
        request["NetworkingConfig"]["EndpointsConfig"][&id] = json!({});
        assert!(configured(
            &request,
            &built_in,
            std::slice::from_ref(&network),
            "default"
        )
        .is_err());
        let two =
            Attachment::new(&network, &json!({"Aliases":["first","second"]}), "default").unwrap();
        assert_eq!(two.aliases, ["first", "second"]);
        for names in [
            json!(["first", "FIRST"]),
            json!(["first", "second", "third"]),
        ] {
            assert!(Attachment::new(&network, &json!({"Aliases":names}), "default").is_err());
        }
        assert!(Attachment::new(&network, &json!({"Aliases":["../outside"]}), "default").is_err());
    }

    #[test]
    fn saved_private_bridges_recover_identity_and_reject_overlapping_scopes() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        assert!(load(&root).unwrap().is_empty());
        let private = Network::new(
            &json!({"Name":"private","Internal":true,"Labels":{"case":"isolated"}}),
            "a".repeat(64),
            0,
        )
        .unwrap();
        let routed = Network::new(
            &json!({"Name":"routed","Internal":false}),
            "b".repeat(64),
            5,
        )
        .unwrap();
        save(&root, &[private.clone(), routed.clone()]).unwrap();
        let restored = load(&root).unwrap();
        assert_eq!(restored.len(), 2);
        for (before, after) in [private, routed].iter().zip(&restored) {
            assert_eq!(before.inspect(json!({})), after.inspect(json!({})));
        }
        let conflicting =
            Network::new(&json!({"Name":"other","Internal":true}), "c".repeat(64), 5).unwrap();
        let mut invalid = restored.clone();
        invalid.push(conflicting);
        assert!(save(&root, &invalid).is_err());
        assert_eq!(load(&root).unwrap().len(), 2);
        save(&root, &[]).unwrap();
        assert!(load(&root).unwrap().is_empty());
    }

    #[test]
    fn retained_builtin_attachment_uses_name_across_boots() {
        let prior = Network::built_in("prior");
        let mut request = json!({
            "HostConfig":{"NetworkMode":prior.id},
            "NetworkingConfig":{"EndpointsConfig":{(prior.id.as_str()):{
                "NetworkID":prior.id,"Aliases":["peer"]}}}
        });
        let entry = configured(&request, &prior, &[], "workload").unwrap();
        record_attachment(&mut request, entry.as_ref());
        let current = Network::built_in("current");
        let recovered = configured(&request, &current, &[], "workload")
            .unwrap()
            .unwrap();
        assert_ne!(prior.id, recovered.network.id);
        assert_eq!(current.id, recovered.network.id);
        assert_eq!(recovered.aliases, ["peer"]);
        record_attachment(&mut request, None);
        assert!(configured(&request, &current, &[], "workload")
            .unwrap()
            .is_none());
    }

    #[test]
    fn resolves_default_modes_only_to_the_built_in_bridge() {
        let built_in = Network::built_in("test");
        let custom = Network::new(
            &json!({"Name":"private","Internal":true}),
            "a".repeat(64),
            0,
        )
        .unwrap();
        for mode in [
            Value::Null,
            json!(""),
            json!("default"),
            json!("bridge"),
            json!(built_in.id),
        ] {
            let data = json!({"HostConfig":{"NetworkMode":mode}});
            let attached = configured(&data, &built_in, std::slice::from_ref(&custom), "workload")
                .unwrap()
                .unwrap();
            assert_eq!(attached.network.scope, BridgeScope::BuiltIn);
        }
        let data = json!({"HostConfig":{"NetworkMode":"bridge"},
            "NetworkingConfig":{"EndpointsConfig":{"private":{}}}});
        assert!(configured(&data, &built_in, std::slice::from_ref(&custom), "workload").is_err());
    }
}
