use super::{NetworkOwner, Route, attribute, enter_namespace, interface_index};
use crate::security::checked;
use std::collections::{BTreeMap, btree_map::Entry};
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

const IFLA_VXLAN_ID: u16 = 1;
const IFLA_VXLAN_LINK: u16 = 3;
const IFLA_VXLAN_LOCAL: u16 = 4;
const IFLA_VXLAN_LEARNING: u16 = 7;
const IFLA_VXLAN_PORT: u16 = 15;
const NLM_F_APPEND: u16 = 0x800;
const ENCAPSULATION: u16 = 4789;
pub(super) const MTU: [u8; 4] = 1450u32.to_ne_bytes();
const UNDERLAY: &std::ffi::CStr = c"cjovunderlay";
const TUNNEL: &std::ffi::CStr = c"cjovtunnel";

#[derive(Clone, Default)]
pub(super) struct Zone(Arc<Mutex<BTreeMap<Ipv4Addr, Vec<String>>>>);

impl Zone {
    pub(super) fn contains(&self, address: Ipv4Addr) -> bool {
        self.0
            .lock()
            .expect("owned overlay DNS")
            .contains_key(&address)
    }

    pub(super) fn attach(&self, address: Ipv4Addr, aliases: Vec<String>) -> bool {
        let mut zone = self.0.lock().expect("owned overlay DNS");
        let Entry::Vacant(endpoint) = zone.entry(address) else {
            return false;
        };
        endpoint.insert(aliases);
        true
    }

    pub(super) fn detach(&self, address: Ipv4Addr) {
        self.0.lock().expect("owned overlay DNS").remove(&address);
    }

    pub(super) fn resolve(&self, name: &str) -> Vec<Ipv4Addr> {
        self.0
            .lock()
            .expect("owned overlay DNS")
            .iter()
            .filter_map(|(&address, names)| {
                names.iter().any(|alias| alias == name).then_some(address)
            })
            .collect()
    }
}

pub(crate) struct OverlayFabric {
    _namespace: File,
    route: Route,
    tunnels: Vec<(File, u32)>,
}

impl OverlayFabric {
    pub(crate) fn connect(members: &[NetworkOwner; 3], vni: u32) -> io::Result<Self> {
        if !(4096..(1 << 24)).contains(&vni) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid VXLAN VNI",
            ));
        }
        let initial = File::open("/proc/thread-self/ns/net")?;
        let result = Self::create(&initial, members, vni);
        enter_namespace(&initial)?;
        result
    }

    fn create(initial: &File, members: &[NetworkOwner; 3], vni: u32) -> io::Result<Self> {
        checked(unsafe { libc::unshare(libc::CLONE_NEWNET) })?;
        let namespace = File::open("/proc/thread-self/ns/net")?;
        let mut fabric = Self {
            _namespace: namespace,
            route: Route::open()?,
            tunnels: Vec::with_capacity(members.len()),
        };
        let result = fabric.populate(members, vni);
        enter_namespace(initial)?;
        if let Err(error) = result {
            if let Err(cleanup) = fabric.close() {
                return Err(io::Error::other(format!(
                    "{error}; overlay cleanup: {cleanup}"
                )));
            }
            return Err(error);
        }
        let zone = Zone::default();
        for member in members {
            member
                .links
                .lock()
                .expect("owned overlay links")
                .overlay_dns = Some(zone.clone());
        }
        Ok(fabric)
    }

    fn populate(&mut self, members: &[NetworkOwner; 3], vni: u32) -> io::Result<()> {
        let switch = self.route.create_link(c"cjovswitch", c"bridge", &[])?;
        self.route.configure_link(switch, true, &[])?;
        let addresses = [11, 12, 13].map(|host| Ipv4Addr::new(198, 19, 251, host));
        for (member_index, network) in members.iter().enumerate() {
            let links = network
                .links
                .lock()
                .map_err(|_| io::Error::other("private overlay is unavailable"))?;
            let switch_port = CString::new(format!("cjovport{member_index}")).unwrap();
            let port = self
                .route
                .attach_peer(&switch_port, UNDERLAY, &links.namespace)?;
            self.route
                .configure_link(port, true, &[(libc::IFLA_MASTER, &switch.to_ne_bytes())])?;

            enter_namespace(&links.namespace)?;
            let mut route = Route::open()?;
            let underlay = interface_index(UNDERLAY)?;
            route.configure_link(underlay, true, &[])?;
            route.address_with_prefix(underlay, addresses[member_index], 24)?;

            let mut data = Vec::new();
            attribute(&mut data, IFLA_VXLAN_ID, &vni.to_ne_bytes());
            attribute(&mut data, IFLA_VXLAN_LINK, &underlay.to_ne_bytes());
            attribute(
                &mut data,
                IFLA_VXLAN_LOCAL,
                &addresses[member_index].octets(),
            );
            attribute(&mut data, IFLA_VXLAN_LEARNING, &[0]);
            attribute(&mut data, IFLA_VXLAN_PORT, &ENCAPSULATION.to_be_bytes());

            let namespace = links.namespace.try_clone()?;
            let tunnel = route.create_link(TUNNEL, c"vxlan", &data)?;
            self.tunnels.push((namespace, tunnel));
            route.configure_link(
                tunnel,
                true,
                &[
                    (libc::IFLA_MASTER, &links.bridge.to_ne_bytes()),
                    (libc::IFLA_MTU, &MTU),
                ],
            )?;
            for (index, peer) in addresses.iter().enumerate() {
                if index != member_index {
                    remote_flood(&mut route, tunnel, *peer)?;
                }
            }
            enter_namespace(&self._namespace)?;
        }
        Ok(())
    }

    pub(crate) fn packets(&self) -> io::Result<Vec<(u64, u64)>> {
        let current = File::open("/proc/thread-self/ns/net")?;
        let mut counts = Vec::with_capacity(self.tunnels.len());
        for (namespace, _) in &self.tunnels {
            enter_namespace(namespace)?;
            let data = std::fs::read_to_string("/proc/thread-self/net/dev");
            enter_namespace(&current)?;
            let data = data?;
            let Some((_, line)) = data
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.trim() == "cjovtunnel")
            else {
                return Err(io::Error::other("owned VXLAN tunnel is absent"));
            };
            let mut fields = line.split_ascii_whitespace();
            let rx = fields.nth(1).and_then(|value| value.parse().ok());
            let tx = fields.nth(7).and_then(|value| value.parse().ok());
            let (Some(rx), Some(tx)) = (rx, tx) else {
                return Err(io::Error::other(
                    "owned VXLAN tunnel packet counters are invalid",
                ));
            };
            counts.push((rx, tx));
        }
        Ok(counts)
    }

    pub(crate) fn close(mut self) -> io::Result<()> {
        let initial = File::open("/proc/thread-self/ns/net")?;
        let mut first_error = None;
        for (namespace, index) in self.tunnels.drain(..).rev() {
            let result = enter_namespace(&namespace)
                .and_then(|()| Route::open())
                .and_then(|mut route| route.remove(index));
            enter_namespace(&initial)?;
            if let Err(error) = result {
                first_error.get_or_insert(error);
            }
        }
        if let Err(error) = self.route.remove_owned_group() {
            first_error.get_or_insert(error);
        }
        first_error.map_or(Ok(()), Err)
    }
}

fn remote_flood(route: &mut Route, tunnel: u32, destination: Ipv4Addr) -> io::Result<()> {
    let mut entry = vec![libc::AF_BRIDGE as u8, 0, 0, 0];
    entry.extend_from_slice(&tunnel.to_ne_bytes());
    entry.extend_from_slice(&libc::NUD_PERMANENT.to_ne_bytes());
    entry.extend_from_slice(&[libc::NTF_SELF, 0]);
    attribute(&mut entry, libc::NDA_LLADDR, &[0; 6]);
    attribute(&mut entry, libc::NDA_DST, &destination.octets());
    route.request(
        libc::RTM_NEWNEIGH,
        libc::NLM_F_CREATE as u16 | NLM_F_APPEND,
        &entry,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_zone_rejects_duplicate_address_and_keeps_its_original_aliases() {
        let first = Zone::default();
        let second = first.clone();
        let one = Ipv4Addr::new(10, 246, 23, 3);
        let two = Ipv4Addr::new(10, 246, 23, 4);
        assert!(first.attach(one, vec!["tasks.owned".into()]));
        assert!(!second.attach(one, vec!["alias".into()]));
        assert!(second.resolve("alias").is_empty());
        assert!(second.attach(two, vec!["tasks.owned".into()]));
        assert_eq!(first.resolve("tasks.owned"), [one, two]);
        first.detach(one);
        assert_eq!(second.resolve("tasks.owned"), [two]);
    }
}
