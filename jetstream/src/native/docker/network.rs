use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use anyhow::{ensure, Context};
use conjet_launch_service::bridge_ipam::{
    AddressPlan, AssignedAddresses, BridgeIpam, PrivateIpv4, PrivateIpv6,
};
use conjet_launch_service::handshake::hex;
use conjet_launch_service::spec::{valid_service_alias, BridgeAttachment, BridgeScope};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipam: Option<AddressPlan>,
    #[serde(skip)]
    pub overlay: Option<u32>,
    pub(super) labels: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) created: Option<super::archive::ImageTimestamp>,
}

#[derive(Clone)]
pub(super) struct Attachment {
    pub network: Network,
    pub aliases: Vec<String>,
    pub implicit_name_alias: bool,
    pub container_name: String,
    pub alias_project: Option<String>,
    pub ipam: Option<BridgeIpam>,
}

impl Network {
    pub(super) fn built_in(boot: &str) -> Self {
        Self {
            id: hex(&Sha256::digest(format!("conjet-docker-bridge/{boot}"))),
            name: "bridge".into(),
            scope: BridgeScope::BuiltIn,
            ipam: None,
            overlay: None,
            labels: json!({}),
            created: None,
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
                "EnableIPv4",
                "EnableIPv6",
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
        let ipam = super::network_ipam::plan(data, Self::default_pool(scope), !routed)
            .map_err(|error| Rejected::bad(error.to_string()))?;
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
            ipam,
            overlay: None,
            created: Some(super::image_time::from_system_time(
                std::time::SystemTime::now(),
            )),
            labels,
        })
    }

    fn default_pool(scope: BridgeScope) -> PrivateIpv4 {
        PrivateIpv4 {
            subnet: std::net::Ipv4Addr::new(198, 18, scope.subnet(), 0),
            gateway: scope.gateway(),
            prefix: 28,
        }
    }

    pub(super) fn address_plan(&self) -> AddressPlan {
        self.ipam.unwrap_or_else(|| AddressPlan {
            ipv4: Self::default_pool(self.scope),
            ipv6: None,
        })
    }

    pub(super) fn matches(&self, reference: &str) -> bool {
        reference == self.name || reference == self.id || reference == &self.id[..12]
    }

    pub(super) fn inspect(&self, endpoints: Value) -> Value {
        let plan = self.address_plan();
        let ipv4 = plan.ipv4;
        let mut pools = vec![json!({"Subnet":format!("{}/{}", ipv4.subnet, ipv4.prefix),
                                   "Gateway":ipv4.gateway})];
        if let Some(ipv6) = plan.ipv6 {
            pools.push(
                json!({"Subnet":format!("{}/{}", ipv6.subnet, PrivateIpv6::PREFIX),
                              "Gateway":ipv6.gateway}),
            );
        }
        json!({
            "Name": self.name, "Id": self.id, "Scope":"local", "Driver":"bridge",
            "EnableIPv4":true, "EnableIPv6":plan.ipv6.is_some(),
            "Internal":self.scope == BridgeScope::BuiltIn || !self.scope.has_default_route(), "Attachable":false,
            "IPAM":{"Driver":"default","Config":pools},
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
    let mut pools = vec![Network::built_in("validation").address_plan()];
    for network in networks {
        let plan = network.address_plan();
        ensure!(
            plan.valid()
                && (!network.scope.has_default_route() || network.ipam.is_none())
                && pools.iter().all(|&existing| !existing.overlaps(plan)),
            "invalid or overlapping saved bridge address pools"
        );
        pools.push(plan);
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
    let saved: Vec<_> = networks
        .iter()
        .filter(|network| network.overlay.is_none())
        .cloned()
        .collect();
    validate_custom(&saved)?;
    let bytes = serde_json::to_vec(&saved)?;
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
            options(fields, &["Aliases", "NetworkID", "IPAMConfig"], "endpoint ")?;
            if !falsey(&endpoint["NetworkID"]) && endpoint["NetworkID"] != network.id {
                return Err(Rejected::bad("network identity mismatch"));
            }
        }
        let implicit_name_alias = match &endpoint["Aliases"] {
            Value::Null => true,
            Value::Array(names) => names.is_empty(),
            _ => false,
        };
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
                ));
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
        let ipam = super::network_ipam::endpoint(&endpoint["IPAMConfig"], network.ipam)
            .map_err(|error| Rejected::bad(error.to_string()))?;
        Ok(Self {
            network: network.clone(),
            aliases,
            implicit_name_alias,
            container_name: default.to_owned(),
            alias_project: None,
            ipam,
        })
    }

    pub(super) fn inspect(&self, address: Option<&AssignedAddresses>) -> Value {
        let ipv6 = address.and_then(|endpoint| endpoint.ipv6);
        let plan = self.network.address_plan();
        let configured_gateway = address
            .filter(|_| self.network.ipam.is_none())
            .map(|_| plan.ipv4.gateway.to_string())
            .unwrap_or_default();
        json!({"NetworkID":self.network.id, "Aliases":self.aliases,
               "Gateway":configured_gateway,"IPv6Gateway":"",
               "IPAddress":address.map(|assigned| assigned.address.to_string()).unwrap_or_default(),
               "IPPrefixLen":address.map_or(0, |_| plan.ipv4.prefix),
               "GlobalIPv6Address":ipv6.map(|ip| ip.to_string()).unwrap_or_default(),
               "GlobalIPv6PrefixLen":ipv6.map_or(0, |_| PrivateIpv6::PREFIX)})
    }

    pub(super) fn dns_names(&self) -> Vec<String> {
        let mut names = self.aliases.clone();
        if self.network.scope != BridgeScope::BuiltIn
            && conjet_launch_service::spec::valid_network_alias(&self.container_name)
            && !names
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&self.container_name))
        {
            names.push(self.container_name.clone());
        }
        names
    }

    pub(super) fn guest(&self) -> BridgeAttachment {
        BridgeAttachment {
            scope: self.network.scope,
            aliases: self.dns_names(),
            alias_project: self.alias_project.clone(),
            ipam: self.ipam,
        }
    }
}

pub(super) fn record_attachments(config: &mut Value, attachments: &[Attachment]) {
    let mode = attachments
        .first()
        .map_or("none", |entry| entry.network.name.as_str());
    let endpoints: serde_json::Map<String, Value> = attachments
        .iter()
        .map(|entry| {
            // The owner name is regenerated when a retained record is loaded.
            let aliases: &[String] = if entry.implicit_name_alias {
                &[]
            } else {
                &entry.aliases
            };
            let mut config = json!({"Aliases":aliases});
            if let Some(ipam) = entry.ipam {
                config["IPAMConfig"] = json!({
                    "IPv4Address":ipam.requested.ipv4,
                    "IPv6Address":ipam.requested.ipv6,
                });
            }
            (entry.network.name.clone(), config)
        })
        .collect();
    config["HostConfig"]["NetworkMode"] = json!(mode);
    config["NetworkingConfig"] = if endpoints.is_empty() {
        Value::Null
    } else {
        json!({"EndpointsConfig":endpoints})
    };
}

pub(super) fn configured(
    data: &Value,
    built_in: &Network,
    custom: &[Network],
    name: &str,
) -> Result<Vec<Attachment>, Rejected> {
    let explicit = match &data["HostConfig"]["NetworkMode"] {
        Value::Null => None,
        Value::String(mode) if matches!(mode.as_str(), "" | "default") => None,
        Value::String(mode) => Some(mode.as_str()),
        _ => return Err(Rejected::bad("invalid Docker network mode")),
    };
    if explicit == Some("none") {
        return Ok(Vec::new());
    }
    let config = &data["NetworkingConfig"];
    if let Some(fields) = object(config, "networking configuration")? {
        options(fields, &["EndpointsConfig"], "networking ")?;
    }
    let endpoints = object(&config["EndpointsConfig"], "network endpoints")?;
    let lookup = |reference: &str| {
        let reference = if reference == "default" {
            "bridge"
        } else {
            reference
        };
        std::iter::once(built_in)
            .chain(custom)
            .find(|network| network.matches(reference))
            .ok_or_else(|| Rejected::bad("unknown private bridge or unsupported network mode"))
    };
    let mode =
        explicit.or_else(|| endpoints.and_then(|values| values.keys().next().map(String::as_str)));
    let primary = lookup(mode.unwrap_or("bridge"))?;
    let Some(endpoints) = endpoints.filter(|entries| !entries.is_empty()) else {
        return Ok(vec![configured_endpoint(
            primary,
            &Value::Null,
            name,
            &data["Labels"],
        )?]);
    };
    if endpoints.len() > usize::from(BridgeScope::SUBNET_COUNT) {
        return Err(Rejected::bad("too many private bridge endpoints"));
    }
    let mut scopes = BTreeSet::new();
    let mut attachments = Vec::with_capacity(endpoints.len());
    for (selector, endpoint) in endpoints {
        let network = lookup(selector)?;
        if !scopes.insert(network.scope.subnet()) {
            return Err(Rejected::bad("duplicate private bridge endpoint"));
        }
        let attachment = configured_endpoint(network, endpoint, name, &data["Labels"])?;
        if network.id == primary.id {
            attachments.insert(0, attachment);
        } else {
            attachments.push(attachment);
        }
    }
    if attachments
        .first()
        .is_none_or(|entry| entry.network.id != primary.id)
    {
        return Err(Rejected::bad("primary bridge has no configured endpoint"));
    }
    Ok(attachments)
}

pub(super) fn configured_endpoint(
    network: &Network,
    endpoint: &Value,
    name: &str,
    labels: &Value,
) -> Result<Attachment, Rejected> {
    let mut attachment = Attachment::new(network, endpoint, name)?;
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
    Ok(attachment)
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
                .pop()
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
        .pop()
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
    fn overlay_generated_names_do_not_replace_explicit_aliases() {
        let mut network = Network::new(
            &json!({"Name":"overlay-member","Internal":true}),
            "a".repeat(64),
            0,
        )
        .unwrap();
        network.overlay = Some(12345);
        let mut endpoint =
            Attachment::new(&network, &json!({"Aliases":["explicit"]}), "old-name").unwrap();
        assert_eq!(endpoint.dns_names(), ["explicit", "old-name"]);
        endpoint.container_name = "new-name".into();
        assert_eq!(endpoint.aliases, ["explicit"]);
        assert_eq!(endpoint.dns_names(), ["explicit", "new-name"]);
    }

    #[test]
    fn retained_bridge_distinguishes_implicit_and_explicit_names() {
        let network = Network::new(
            &json!({"Name":"private","Internal":true}),
            "a".repeat(64),
            0,
        )
        .unwrap();
        let built_in = Network::built_in("test");
        for (input, implicit, expected) in [
            (json!({}), true, "new-name"),
            (json!({"Aliases":["old-name"]}), false, "old-name"),
        ] {
            let endpoint = Attachment::new(&network, &input, "old-name").unwrap();
            assert_eq!(endpoint.implicit_name_alias, implicit);
            let mut saved = json!({});
            record_attachments(&mut saved, &[endpoint]);
            let restored = configured(
                &saved,
                &built_in,
                std::slice::from_ref(&network),
                "new-name",
            )
            .unwrap()
            .pop()
            .unwrap();
            assert_eq!(restored.implicit_name_alias, implicit);
            assert_eq!(restored.aliases, [expected]);
            assert_eq!(
                restored.dns_names(),
                if implicit {
                    vec!["new-name"]
                } else {
                    vec!["old-name", "new-name"]
                },
            );
        }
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
        record_attachments(&mut request, &entry);
        let current = Network::built_in("current");
        let recovered = configured(&request, &current, &[], "workload")
            .unwrap()
            .pop()
            .unwrap();
        assert_ne!(prior.id, recovered.network.id);
        assert_eq!(current.id, recovered.network.id);
        assert_eq!(recovered.aliases, ["peer"]);
        record_attachments(&mut request, &[]);
        assert!(configured(&request, &current, &[], "workload")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn retains_multiple_endpoints_in_primary_order_across_boots() {
        let before = Network::built_in("before");
        let after = Network::built_in("after");
        let private = Network::new(
            &json!({"Name":"private","Internal":true}),
            "a".repeat(64),
            0,
        )
        .unwrap();
        let networks = std::slice::from_ref(&private);
        let mut data = json!({
            "HostConfig":{"NetworkMode": "private"},
            "NetworkingConfig":{"EndpointsConfig":{
                (before.id.as_str()): {"Aliases":["public-peer"]},
                "private": {"Aliases":["private-peer"]},
            }},
        });
        let entries = configured(&data, &before, networks, "workload").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].network.id, private.id);
        assert_eq!(entries[1].network.id, before.id);
        record_attachments(&mut data, &entries);
        let restored = configured(&data, &after, networks, "workload").unwrap();
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].network.id, private.id);
        assert_eq!(restored[1].network.id, after.id);
        assert_eq!(restored[0].aliases, ["private-peer"]);
        assert_eq!(restored[1].aliases, ["public-peer"]);
    }

    #[test]
    fn initial_reports_require_every_expected_bridge_and_its_own_addresses() {
        let built_in = Network::built_in("test");
        let custom = Network::new(&json!({"Name": "test-network"}), "b".repeat(64), 0).unwrap();
        let endpoints = [
            Attachment::new(&built_in, &Value::Null, "peer").unwrap(),
            Attachment::new(&custom, &Value::Null, "peer").unwrap(),
        ];
        let valid = json!([
            {"scope":built_in.scope, "address":"198.18.1.2"},
            {"scope":custom.scope, "address":"198.18.0.8"},
        ]);
        let reports =
            super::super::registered_network_addresses(&endpoints, valid.clone()).unwrap();
        assert_eq!(
            reports[&built_in.id].address,
            "198.18.1.2".parse::<std::net::Ipv4Addr>().unwrap()
        );
        assert_eq!(
            reports[&custom.id].address,
            "198.18.0.8".parse::<std::net::Ipv4Addr>().unwrap()
        );

        let mut wrong_address = valid.clone();
        wrong_address[1]["address"] = "198.18.1.9".into();
        assert!(super::super::registered_network_addresses(&endpoints, wrong_address).is_err());
        let mut duplicate = valid.clone();
        duplicate[1] = duplicate[0].clone();
        assert!(super::super::registered_network_addresses(&endpoints, duplicate).is_err());
        assert!(super::super::registered_network_addresses(&endpoints, json!([valid[0]])).is_err());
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
                .pop()
                .unwrap();
            assert_eq!(attached.network.scope, BridgeScope::BuiltIn);
        }
        let data = json!({"HostConfig":{"NetworkMode":"bridge"},
            "NetworkingConfig":{"EndpointsConfig":{"private":{}}}});
        assert!(configured(&data, &built_in, std::slice::from_ref(&custom), "workload").is_err());
    }
}
