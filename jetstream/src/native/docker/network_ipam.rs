// Docker API decoding for private, internal, dual-stack bridges.
use anyhow::{ensure, Context};
use conjet_launch_service::bridge_ipam::{
    AddressPlan, BridgeIpam, PrivateIpv4, PrivateIpv6, RequestedAddresses,
};
use serde_json::{Map, Value};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

fn options<'a>(
    value: &'a Value,
    fields: &[&str],
) -> anyhow::Result<Option<&'a Map<String, Value>>> {
    if value.is_null() {
        return Ok(None);
    }
    let options = value
        .as_object()
        .context("invalid private network options")?;
    ensure!(
        options.keys().all(|key| fields.contains(&key.as_str())),
        "unsupported private network option"
    );
    Ok(Some(options))
}

fn toggle(value: &Value, default: bool) -> anyhow::Result<bool> {
    match value {
        Value::Null => Ok(default),
        Value::Bool(value) => Ok(*value),
        _ => anyhow::bail!("invalid IP address family option"),
    }
}

fn address(value: &Value) -> anyhow::Result<Option<IpAddr>> {
    match value {
        Value::Null => Ok(None),
        Value::String(value) if value.is_empty() => Ok(None),
        Value::String(value) => Ok(Some(value.parse()?)),
        _ => anyhow::bail!("invalid configured address"),
    }
}

pub fn plan(
    input: &Value,
    default: PrivateIpv4,
    internal: bool,
) -> anyhow::Result<Option<AddressPlan>> {
    ensure!(
        toggle(&input["EnableIPv4"], true)?,
        "private IPv4 cannot be disabled"
    );
    let v6 = toggle(&input["EnableIPv6"], false)?;
    let ipam = &input["IPAM"];
    if options(ipam, &["Driver", "Config", "Options"])?.is_some() {
        // Docker CLI sends an empty map even when no IPAM options were set.
        options(&ipam["Options"], &[])?;
        ensure!(
            matches!(&ipam["Driver"], Value::Null)
                || ipam["Driver"]
                    .as_str()
                    .is_some_and(|value| value.is_empty() || value == "default"),
            "unsupported private IPAM driver"
        );
    }
    let rows = match &ipam["Config"] {
        Value::Null => &[][..],
        Value::Array(rows) if rows.len() <= 2 => rows.as_slice(),
        _ => anyhow::bail!("invalid private IPAM pool count"),
    };
    if !v6 && rows.is_empty() {
        return Ok(None);
    }
    ensure!(
        internal,
        "custom address pools require an internal private bridge"
    );
    let (mut ipv4, mut ipv6) = (None, None);
    for row in rows {
        options(row, &["Subnet", "Gateway"])?;
        let cidr = row["Subnet"]
            .as_str()
            .context("missing private IPAM subnet")?;
        let (subnet, length) = cidr
            .split_once('/')
            .context("expected an IP address and prefix")?;
        let prefix: u8 = length.parse()?;
        ensure!(prefix.to_string() == length, "invalid private IPAM prefix");
        let gateway = address(&row["Gateway"])?;
        match subnet.parse::<IpAddr>()? {
            IpAddr::V4(subnet) => {
                ensure!(ipv4.is_none(), "duplicate private IPv4 pool");
                let gateway = match gateway {
                    Some(IpAddr::V4(ip)) => ip,
                    None => u32::from(subnet)
                        .checked_add(1)
                        .map(Ipv4Addr::from)
                        .context("invalid private IPv4 gateway")?,
                    Some(_) => anyhow::bail!("IPv4 gateway must use the subnet's address family"),
                };
                ipv4 = Some(PrivateIpv4 {
                    subnet,
                    prefix,
                    gateway,
                });
            }
            IpAddr::V6(subnet) => {
                ensure!(
                    v6 && prefix == PrivateIpv6::PREFIX && ipv6.is_none(),
                    "invalid, disabled or duplicate IPv6 pool"
                );
                let gateway = match gateway {
                    Some(IpAddr::V6(ip)) => ip,
                    None => Ipv6Addr::from(u128::from(subnet) | 1),
                    Some(_) => anyhow::bail!("IPv6 gateway must use the subnet's address family"),
                };
                ipv6 = Some(PrivateIpv6 { subnet, gateway });
            }
        }
    }
    if v6 && ipv6.is_none() {
        let subnet = Ipv6Addr::new(
            0xfd43,
            0x4a65,
            0x7400,
            u16::from(default.subnet.octets()[2]),
            0,
            0,
            0,
            0,
        );
        ipv6 = Some(PrivateIpv6 {
            subnet,
            gateway: Ipv6Addr::from(u128::from(subnet) | 1),
        });
    }
    let plan = AddressPlan {
        ipv4: ipv4.unwrap_or(default),
        ipv6,
    };
    ensure!(plan.valid(), "invalid private IP address plan");
    Ok(Some(plan))
}

pub fn endpoint(value: &Value, plan: Option<AddressPlan>) -> anyhow::Result<Option<BridgeIpam>> {
    options(value, &["IPv4Address", "IPv6Address"])?;
    let ipv4 = match address(&value["IPv4Address"])? {
        None => None,
        Some(IpAddr::V4(ip)) => Some(ip),
        Some(_) => anyhow::bail!("IPv4Address needs an IPv4 value"),
    };
    let ipv6 = match address(&value["IPv6Address"])? {
        None => None,
        Some(IpAddr::V6(ip)) => Some(ip),
        Some(_) => anyhow::bail!("IPv6Address needs an IPv6 value"),
    };
    let Some(plan) = plan else {
        ensure!(
            ipv4.is_none() && ipv6.is_none(),
            "static bridge addresses require a configured private pool"
        );
        return Ok(None);
    };
    let ipam = BridgeIpam {
        plan,
        requested: RequestedAddresses { ipv4, ipv6 },
    };
    ensure!(
        ipam.valid(),
        "requested endpoint is outside the usable private pool"
    );
    Ok(Some(ipam))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DEFAULT: PrivateIpv4 = PrivateIpv4 {
        subnet: Ipv4Addr::new(198, 18, 2, 0),
        gateway: Ipv4Addr::new(198, 18, 2, 1),
        prefix: 28,
    };

    #[test]
    fn default_bridge_accepts_empty_cli_ipam_options_only() {
        let mut input = json!({"IPAM":{"Driver":"default","Options":{},"Config":[]}});
        assert!(plan(&input, DEFAULT, false).unwrap().is_none());
        input["IPAM"]["Options"] = json!({"unsupported":"value"});
        assert!(plan(&input, DEFAULT, false).is_err());
        input["IPAM"]["Options"] = json!([]);
        assert!(plan(&input, DEFAULT, false).is_err());
    }

    #[test]
    fn preserves_custom_family_gateways_and_static_endpoint_intent() {
        let input = json!({"EnableIPv6":true,"IPAM":{"Config":[
            {"Subnet":"198.19.57.0/28","Gateway":"198.19.57.1"},
            {"Subnet":"fd42:434a:1000:58::/64","Gateway":"fd42:434a:1000:58::1"}
        ]}});
        let plan = plan(&input, DEFAULT, true).unwrap().unwrap();
        let ipam = endpoint(
            &json!({"IPv4Address":"198.19.57.3",
                                     "IPv6Address":"fd42:434a:1000:58::3"}),
            Some(plan),
        )
        .unwrap()
        .unwrap();
        assert_eq!(ipam.requested.ipv4, Some(Ipv4Addr::new(198, 19, 57, 3)));
        assert!(endpoint(&json!({"IPv6Address":"fd42:434a:1000:59::3"}), Some(plan)).is_err());
        assert!(endpoint(&json!({"IPv4Address":"198.19.57.1"}), Some(plan)).is_err());
        assert!(endpoint(&json!({"IPv4Address":"198.19.57.3"}), None).is_err());
        assert!(super::plan(&input, DEFAULT, false).is_err());
    }

    #[test]
    fn rejects_duplicate_inconsistent_and_public_pools() {
        for input in [
            json!({"IPAM":{"Config":[{"Subnet":"10.2.0.0/16"},{"Subnet":"10.3.0.0/16"}]}}),
            json!({"IPAM":{"Config":[{"Subnet":"203.0.113.0/28"}]}}),
            json!({"IPAM":{"Config":[{"Subnet":"10.2.0.0/16","Gateway":"fd42::1"}]}}),
            json!({"IPAM":{"Config":[{"Subnet":"fd42::/64"}]}}),
        ] {
            assert!(plan(&input, DEFAULT, true).is_err());
        }
    }
}
