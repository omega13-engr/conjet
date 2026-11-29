//! Packet policy for the isolated BuildKit public HTTPS uplink.
use std::net::{IpAddr, Ipv4Addr};

pub fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && (b == 168 || (b == 0 && c == 0) || (b == 0 && c == 2)))
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            segments[0] & 0xe000 == 0x2000
                && segments[0] != 0x2002 // 6to4 embeds an unchecked IPv4 destination.
                && !(segments[0] == 0x2001 && (segments[1] < 0x0200 || segments[1] == 0xdb8))
        }
    }
}

pub(super) fn permitted(frame: &[u8]) -> bool {
    if frame.len() < 14 {
        return false;
    }
    let (ethernet, payload) = frame.split_at(14);
    match &ethernet[12..14] {
        // The helper has no physical Ethernet interface. ARP only discovers
        // the virtual gateway within this private socketpair.
        [8, 6] => payload.len() >= 28 && payload[24..28] == [172, 31, 64, 1],
        [8, 0] => {
            if payload.len() < 24 || payload[0] != 0x45 || payload[6] & 0x3f != 0 || payload[7] != 0
            {
                return false;
            }
            let addr = Ipv4Addr::new(payload[16], payload[17], payload[18], payload[19]);
            let port = u16::from_be_bytes([payload[22], payload[23]]);
            (addr == Ipv4Addr::new(172, 31, 64, 1) && port == 53 && matches!(payload[9], 6 | 17))
                || (payload[9] == 6 && port == 443 && public(addr.into()))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(dst: [u8; 4], protocol: u8, port: u16) -> Vec<u8> {
        let mut frame = vec![0; 54];
        frame[12..14].copy_from_slice(&[8, 0]);
        frame[14] = 0x45;
        frame[23] = protocol;
        frame[30..34].copy_from_slice(&dst);
        frame[36..38].copy_from_slice(&port.to_be_bytes());
        frame
    }

    #[test]
    fn build_uplink_allows_public_https_and_only_its_gateway_resolver() {
        let external = [1, 1, 1, 1];
        let dns = [172, 31, 64, 1];
        assert!(permitted(&packet(external, 6, 443)));
        assert!(permitted(&packet(dns, 17, 53)));
        assert!(permitted(&packet(dns, 6, 53)));
        for (address, protocol, port) in [
            (external, 17, 443),
            (external, 17, 53),
            (external, 6, 80),
            ([127, 0, 0, 1], 6, 443),
            ([172, 31, 64, 254], 6, 443),
            ([169, 254, 169, 254], 6, 443),
            (dns, 6, 443),
        ] {
            assert!(!permitted(&packet(address, protocol, port)));
        }
        let mut fragment = packet(external, 6, 443);
        fragment[20] = 0x20;
        assert!(!permitted(&fragment));
        assert!(!permitted(&fragment[..16]));
    }
}
