//! Build the rule transaction for two fixed, guest-only host gateway aliases.
//! Numeric attributes come from Linux 6.12 nf_tables.h and nfnetlink.h.

use std::net::Ipv4Addr;

pub const HOST4: Ipv4Addr = Ipv4Addr::new(198, 18, 1, 10);
pub const HOST6: Ipv4Addr = Ipv4Addr::new(198, 18, 1, 11);
const TABLE: &[u8] = b"conjet_host_gateway\0";
const CHAIN: &[u8] = b"local_tcp_preroute\0";
const FAMILY_IPV4: u8 = 2;
const NFT_SUBSYSTEM: u16 = 10;
const FLAG_REQUEST: u16 = 0x0001;
const FLAG_ACK: u16 = 0x0004;
const FLAG_CREATE: u16 = 0x0400;
const FLAG_EXCL: u16 = 0x0200;
const NLA_NESTED: u16 = 0x8000;

// nf_tables preserves the legacy 16-byte register's wire number.
const REGISTER: u32 = 1;
const META_L4PROTO: u32 = 16;
const NETWORK_HEADER: u32 = 1;
const PREROUTING_HOOK: u32 = 0;
const DESTINATION_NAT_PRIORITY: i32 = -100;

fn attribute(fields: &mut Vec<u8>, kind: u16, value: &[u8]) {
    let size = 4 + value.len();
    let size_on_wire = u16::try_from(size).expect("bounded fixed gateway attribute");
    fields.extend_from_slice(&size_on_wire.to_ne_bytes());
    fields.extend_from_slice(&kind.to_ne_bytes());
    fields.extend_from_slice(value);
    fields.resize(fields.len() + ((4 - size % 4) % 4), 0);
}

fn number(fields: &mut Vec<u8>, kind: u16, value: u32) {
    attribute(fields, kind, &value.to_be_bytes());
}

fn nested(fields: &mut Vec<u8>, kind: u16, build: impl FnOnce(&mut Vec<u8>)) {
    let mut inner = Vec::new();
    build(&mut inner);
    attribute(fields, kind | NLA_NESTED, &inner);
}

fn expression(list: &mut Vec<u8>, name: &[u8], fields: impl FnOnce(&mut Vec<u8>)) {
    nested(list, 1, |entry| {
        attribute(entry, 1, name);
        nested(entry, 2, fields);
    });
}

fn comparison(list: &mut Vec<u8>, expected: &[u8]) {
    expression(list, b"cmp\0", |fields| {
        number(fields, 1, REGISTER);
        number(fields, 2, 0); // equal
        nested(fields, 3, |data| attribute(data, 1, expected));
    });
}

fn nl_message(wire: &mut Vec<u8>, operation: u16, flags: u16, sequence: u32, body: &[u8]) {
    let size = u32::try_from(16 + body.len()).expect("bounded gateway message");
    wire.extend_from_slice(&size.to_ne_bytes());
    wire.extend_from_slice(&operation.to_ne_bytes());
    wire.extend_from_slice(&flags.to_ne_bytes());
    wire.extend_from_slice(&sequence.to_ne_bytes());
    wire.extend_from_slice(&0u32.to_ne_bytes()); // kernel destination
    wire.extend_from_slice(body);
}

fn mutation(wire: &mut Vec<u8>, sequence: u32, operation: u16, build: impl FnOnce(&mut Vec<u8>)) {
    let mut fields = vec![FAMILY_IPV4, 0, 0, 0];
    build(&mut fields);
    nl_message(
        wire,
        (NFT_SUBSYSTEM << 8) | operation,
        FLAG_REQUEST | FLAG_ACK | FLAG_CREATE | FLAG_EXCL,
        sequence,
        &fields,
    );
}

pub fn transaction(listener_port: u16) -> Vec<u8> {
    assert_ne!(listener_port, 0);
    let mut wire = Vec::with_capacity(1024);
    let batch_family = [0, 0, 0, NFT_SUBSYSTEM as u8];
    nl_message(&mut wire, 0x10, FLAG_REQUEST, 1, &batch_family);

    mutation(&mut wire, 2, 0, |fields| attribute(fields, 1, TABLE));
    mutation(&mut wire, 3, 3, |fields| {
        attribute(fields, 1, TABLE);
        attribute(fields, 3, CHAIN);
        nested(fields, 4, |hook| {
            number(hook, 1, PREROUTING_HOOK);
            attribute(hook, 2, &DESTINATION_NAT_PRIORITY.to_be_bytes());
        });
        attribute(fields, 7, b"nat\0");
    });
    for (sequence, address) in [(4, HOST4), (5, HOST6)] {
        mutation(&mut wire, sequence, 6, |fields| {
            attribute(fields, 1, TABLE);
            attribute(fields, 2, CHAIN);
            nested(fields, 4, |list| {
                expression(list, b"meta\0", |fields| {
                    number(fields, 1, REGISTER);
                    number(fields, 2, META_L4PROTO);
                });
                comparison(list, &[6]); // IPPROTO_TCP.
                expression(list, b"payload\0", |fields| {
                    number(fields, 1, REGISTER);
                    number(fields, 2, NETWORK_HEADER);
                    number(fields, 3, 16); // IPv4 destination field.
                    number(fields, 4, 4);
                });
                comparison(list, &address.octets());
                expression(list, b"immediate\0", |fields| {
                    number(fields, 1, REGISTER);
                    nested(fields, 2, |data| {
                        attribute(data, 1, &listener_port.to_be_bytes())
                    });
                });
                expression(list, b"redir\0", |fields| number(fields, 1, REGISTER));
            });
        });
    }
    nl_message(&mut wire, 0x11, FLAG_REQUEST, 6, &batch_family);
    wire
}

pub fn origin(address: Ipv4Addr, port: u16) -> Option<std::net::SocketAddr> {
    use std::net::{IpAddr, Ipv6Addr, SocketAddr};
    if port == 0 {
        return None;
    }
    let host = match address {
        HOST4 => IpAddr::V4(Ipv4Addr::LOCALHOST),
        HOST6 => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => return None,
    };
    Some(SocketAddr::new(host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_embeds_the_two_exact_tcp_redirects() {
        let complete = transaction(47190);
        let mut wire = complete.as_slice();
        let mut operations = Vec::new();
        while !wire.is_empty() {
            let length = u32::from_ne_bytes(wire[..4].try_into().unwrap()) as usize;
            assert!(length >= 20 && length.is_multiple_of(4));
            let (message, remaining) = wire.split_at(length);
            let operation = u16::from_ne_bytes(message[4..6].try_into().unwrap());
            operations.push(operation);
            if operation == (NFT_SUBSYSTEM << 8) | 6 {
                let alias = if operations.len() == 4 { HOST4 } else { HOST6 };
                assert!(message.windows(4).any(|bytes| bytes == alias.octets()));
                assert!(
                    message
                        .windows(2)
                        .any(|bytes| bytes == 47190u16.to_be_bytes())
                );
                assert!(message.windows(6).any(|bytes| bytes == b"redir\0"));
            }
            wire = remaining;
        }
        assert_eq!(operations, [16, 0xa00, 0xa03, 0xa06, 0xa06, 17]);
    }

    #[test]
    fn host_targets_are_only_mac_loopback_addresses() {
        assert_eq!(origin(HOST4, 47190).unwrap().to_string(), "127.0.0.1:47190");
        assert_eq!(origin(HOST6, 47190).unwrap().to_string(), "[::1]:47190");
        assert!(origin(HOST4, 0).is_none());
        assert!(origin(Ipv4Addr::new(198, 18, 1, 1), 47190).is_none());
        assert!(origin(Ipv4Addr::new(192, 168, 0, 1), 47190).is_none());
    }
}
