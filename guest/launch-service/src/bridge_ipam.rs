// Static allocations for a private bridge. The bridge number identifies the
// owned links. Address ranges are decoded and verified separately.
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, Ipv6Addr};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateIpv4 {
    pub subnet: Ipv4Addr,
    pub prefix: u8,
    pub gateway: Ipv4Addr,
}

impl PrivateIpv4 {
    fn mask(self) -> Option<u32> {
        (8..=28)
            .contains(&self.prefix)
            .then(|| u32::MAX << (32 - self.prefix))
    }

    pub fn valid(self) -> bool {
        let Some(mask) = self.mask() else {
            return false;
        };
        let subnet = u32::from(self.subnet);
        let last = Ipv4Addr::from(subnet | !mask);
        let private = |address: Ipv4Addr| {
            address.is_private() || matches!(address.octets(), [198, 18 | 19, _, _])
        };
        subnet == subnet & mask && private(self.subnet) && private(last) && self.host(self.gateway)
    }

    fn host(self, address: Ipv4Addr) -> bool {
        let Some(mask) = self.mask() else {
            return false;
        };
        let subnet = u32::from(self.subnet);
        let address = u32::from(address);
        address & mask == subnet && address != subnet && address != subnet | !mask
    }

    pub fn permits(self, address: Ipv4Addr) -> bool {
        self.host(address) && address != self.gateway
    }

    pub fn overlaps(self, other: Self) -> bool {
        match (self.mask(), other.mask()) {
            (Some(first), Some(second)) => {
                let shared = first & second;
                u32::from(self.subnet) & shared == u32::from(other.subnet) & shared
            }
            _ => true,
        }
    }

    pub fn allocate(
        self,
        requested: Option<Ipv4Addr>,
        in_use: impl Fn(Ipv4Addr) -> bool,
    ) -> Option<Ipv4Addr> {
        if let Some(address) = requested {
            return (self.permits(address) && !in_use(address)).then_some(address);
        }
        let base = u32::from(self.subnet);
        (1..=14)
            .filter_map(|offset| base.checked_add(offset))
            .map(Ipv4Addr::from)
            .find(|&address| self.permits(address) && !in_use(address))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateIpv6 {
    pub subnet: Ipv6Addr,
    pub gateway: Ipv6Addr,
}

impl PrivateIpv6 {
    pub const PREFIX: u8 = 64;
    const MASK: u128 = u128::MAX << 64;

    pub fn valid(self) -> bool {
        self.subnet.octets()[0] & 0xfe == 0xfc
            && u128::from(self.subnet) & !Self::MASK == 0
            && self.host(self.gateway)
    }

    fn host(self, address: Ipv6Addr) -> bool {
        let address = u128::from(address);
        let subnet = u128::from(self.subnet);
        address & Self::MASK == subnet && address != subnet
    }

    pub fn permits(self, address: Ipv6Addr) -> bool {
        self.host(address) && address != self.gateway
    }

    pub fn allocate(
        self,
        requested: Option<Ipv6Addr>,
        in_use: impl Fn(Ipv6Addr) -> bool,
    ) -> Option<Ipv6Addr> {
        if let Some(address) = requested {
            return (self.permits(address) && !in_use(address)).then_some(address);
        }
        let base = u128::from(self.subnet);
        (1..=14)
            .map(|offset| Ipv6Addr::from(base | offset))
            .find(|&address| self.permits(address) && !in_use(address))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AddressPlan {
    pub ipv4: PrivateIpv4,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<PrivateIpv6>,
}

impl AddressPlan {
    pub fn valid(self) -> bool {
        self.ipv4.valid() && self.ipv6.is_none_or(PrivateIpv6::valid)
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.ipv4.overlaps(other.ipv4)
            || matches!((self.ipv6, other.ipv6), (Some(left), Some(right)) if left.subnet == right.subnet)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestedAddresses {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4: Option<Ipv4Addr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<Ipv6Addr>,
}

impl RequestedAddresses {
    pub fn conflicts(self, other: Self) -> bool {
        self.ipv4.is_some_and(|address| Some(address) == other.ipv4)
            || self.ipv6.is_some_and(|address| Some(address) == other.ipv6)
    }

    pub fn conflicts_with_assigned(self, other: AssignedAddresses) -> bool {
        self.conflicts(Self {
            ipv4: Some(other.address),
            ipv6: other.ipv6,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AssignedAddresses {
    pub address: Ipv4Addr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<Ipv6Addr>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BridgeIpam {
    pub plan: AddressPlan,
    #[serde(default)]
    pub requested: RequestedAddresses,
}

impl BridgeIpam {
    pub fn valid(self) -> bool {
        self.plan.valid()
            && self
                .requested
                .ipv4
                .is_none_or(|ip| self.plan.ipv4.permits(ip))
            && self
                .requested
                .ipv6
                .is_none_or(|ip| self.plan.ipv6.is_some_and(|prefix| prefix.permits(ip)))
    }

    pub fn accepts_report(self, assigned: AssignedAddresses) -> bool {
        self.plan.ipv4.permits(assigned.address)
            && self.requested.ipv4.is_none_or(|ip| ip == assigned.address)
            && match (self.plan.ipv6, assigned.ipv6) {
                (None, None) => true,
                (Some(prefix), Some(ip)) => {
                    prefix.permits(ip)
                        && self.requested.ipv6.is_none_or(|requested| requested == ip)
                }
                _ => false,
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_allocation_excludes_gateway_broadcast_and_occupied_addresses() {
        let plan = PrivateIpv4 {
            subnet: Ipv4Addr::new(198, 19, 57, 0),
            prefix: 28,
            gateway: Ipv4Addr::new(198, 19, 57, 1),
        };
        let address = Ipv4Addr::new(198, 19, 57, 2);
        assert!(plan.valid());
        assert_eq!(
            plan.allocate(None, |ip| ip == address),
            Some(Ipv4Addr::new(198, 19, 57, 3))
        );
        assert_eq!(plan.allocate(Some(address), |_| true), None);
        assert!(!plan.permits(plan.gateway));
        assert!(!plan.permits(Ipv4Addr::new(198, 19, 57, 15)));
        assert!(!plan.permits(Ipv4Addr::new(198, 19, 58, 2)));
        assert!(!PrivateIpv4 { prefix: 33, ..plan }.valid());
        assert!(
            !PrivateIpv4 {
                subnet: address,
                ..plan
            }
            .valid()
        );
        assert!(plan.overlaps(PrivateIpv4 {
            subnet: Ipv4Addr::new(198, 19, 0, 0),
            gateway: Ipv4Addr::new(198, 19, 0, 1),
            prefix: 16,
        }));
    }

    #[test]
    fn ipv6_allocation_requires_a_distinct_ula_inside_the_configured_prefix() {
        let plan = PrivateIpv6 {
            subnet: "fd42:434a:1000:58::".parse().unwrap(),
            gateway: "fd42:434a:1000:58::1".parse().unwrap(),
        };
        let address = "fd42:434a:1000:58::3".parse().unwrap();
        assert!(plan.valid());
        assert_eq!(plan.allocate(Some(address), |_| false), Some(address));
        assert_eq!(plan.allocate(Some(address), |ip| ip == address), None);
        assert!(!plan.permits("fd42:434a:1000:59::3".parse().unwrap()));
        assert!(!plan.permits(plan.gateway));
        assert!(!plan.permits(plan.subnet));
        assert!(
            !PrivateIpv6 {
                subnet: "2001:db8::".parse().unwrap(),
                gateway: "2001:db8::1".parse().unwrap(),
            }
            .valid()
        );
    }
}
