//! Shared overlay DNS state, independent of namespace and VXLAN setup.

use std::collections::{BTreeMap, btree_map::Entry};
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub(crate) struct Zone(Arc<Mutex<BTreeMap<Ipv4Addr, Vec<String>>>>);

impl Zone {
    pub(crate) fn contains(&self, address: Ipv4Addr) -> bool {
        self.0
            .lock()
            .expect("owned overlay DNS")
            .contains_key(&address)
    }

    pub(crate) fn attach(&self, address: Ipv4Addr, aliases: Vec<String>) -> bool {
        let mut zone = self.0.lock().expect("owned overlay DNS");
        let Entry::Vacant(endpoint) = zone.entry(address) else {
            return false;
        };
        endpoint.insert(aliases);
        true
    }

    pub(crate) fn detach(&self, address: Ipv4Addr) {
        self.0.lock().expect("owned overlay DNS").remove(&address);
    }

    pub(crate) fn replace_aliases(
        changes: &[(&Self, Ipv4Addr, &[String], &[String])],
    ) -> io::Result<()> {
        let key = |zone: &Self| Arc::as_ptr(&zone.0) as usize;
        let mut zones: Vec<_> = changes.iter().map(|(zone, ..)| *zone).collect();
        zones.sort_by_key(|zone| key(zone));
        zones.dedup_by_key(|zone| key(zone));
        let mut locked: Vec<_> = zones
            .iter()
            .map(|zone| (key(zone), zone.0.lock().expect("owned overlay DNS")))
            .collect();
        for (zone, address, expected, names) in changes {
            let (_, entries) = locked
                .iter()
                .find(|(id, _)| *id == key(zone))
                .expect("locked zone");
            let current = entries.get(address).ok_or(io::ErrorKind::NotFound)?;
            if current.len() != expected.len()
                || current
                    .iter()
                    .zip(*expected)
                    .any(|(a, b)| !a.eq_ignore_ascii_case(b))
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            // Existing shared service aliases remain shared. A newly generated
            // name must not capture another endpoint in the overlay fabric.
            if names
                .iter()
                .filter(|name| !expected.iter().any(|old| old.eq_ignore_ascii_case(name)))
                .any(|name| {
                    entries.iter().any(|(other, aliases)| {
                        !changes.iter().any(|(changed_zone, changed_address, ..)| {
                            key(changed_zone) == key(zone) && changed_address == other
                        }) && aliases.iter().any(|alias| alias.eq_ignore_ascii_case(name))
                    })
                })
            {
                return Err(io::ErrorKind::AddrInUse.into());
            }
        }
        for (zone, address, _, names) in changes {
            let (_, entries) = locked
                .iter_mut()
                .find(|(id, _)| *id == key(zone))
                .expect("locked zone");
            *entries.get_mut(address).expect("verified overlay endpoint") =
                names.iter().map(|name| name.to_ascii_lowercase()).collect();
        }
        Ok(())
    }

    pub(crate) fn resolve(&self, name: &str) -> Vec<Ipv4Addr> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_zone_rename_is_atomic_and_preserves_shared_aliases() {
        let zone = Zone::default();
        let peer = zone.clone();
        let one = Ipv4Addr::new(10, 233, 0, 10);
        let two = Ipv4Addr::new(10, 233, 0, 11);
        let old = vec!["shared".into(), "old".into()];
        let new = vec!["shared".into(), "new".into()];
        let other = vec!["shared".into(), "occupied".into()];
        assert!(zone.attach(one, old.clone()));
        assert!(peer.attach(two, other.clone()));
        assert_eq!(
            Zone::replace_aliases(&[(&zone, one, &old, &other)])
                .unwrap_err()
                .kind(),
            io::ErrorKind::AddrInUse
        );
        assert_eq!(peer.resolve("old"), [one]);
        Zone::replace_aliases(&[(&zone, one, &old, &new)]).unwrap();
        assert!(peer.resolve("old").is_empty());
        assert_eq!(peer.resolve("new"), [one]);
        assert_eq!(peer.resolve("shared"), [one, two]);
        Zone::replace_aliases(&[(&peer, one, &new, &old)]).unwrap();
        assert_eq!(zone.resolve("old"), [one]);
    }

    #[test]
    fn overlay_zone_rename_validates_all_zones_before_commit() {
        let zone = Zone::default();
        let second = Zone::default();
        let address = Ipv4Addr::new(10, 233, 0, 10);
        let old = vec!["old".into()];
        let new = vec!["new".into()];
        assert!(zone.attach(address, old.clone()));
        assert!(second.attach(address, new.clone()));
        assert!(
            Zone::replace_aliases(&[(&zone, address, &old, &new), (&second, address, &old, &new),])
                .is_err()
        );
        assert_eq!(zone.resolve("old"), [address]);
        assert!(zone.resolve("new").is_empty());
        // Multiple endpoints in one shared zone must acquire its mutex once.
        let peer = zone.clone();
        let other = Ipv4Addr::new(10, 233, 0, 11);
        assert!(peer.attach(other, old.clone()));
        Zone::replace_aliases(&[(&zone, address, &old, &new), (&peer, other, &old, &new)]).unwrap();
        assert_eq!(zone.resolve("new"), [address, other]);
    }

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
