#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::net::Ipv4Addr;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
const HEADER: usize = 12;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) const MAX_MESSAGE: usize = 512;

fn label(bytes: &[u8]) -> bool {
    (1..=63).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 253 && name.as_bytes().split(|byte| *byte == b'.').all(label)
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn edns_version(record: &[u8]) -> Option<u8> {
    let &[0, 0, 41, _, _, _, version, _, _, hi, lo, ref options @ ..] = record else {
        return None;
    };
    if options.len() != usize::from(u16::from_be_bytes([hi, lo])) {
        return None;
    }
    // Options the local registry does not implement are ignored, but their
    // declared lengths must fit in this single bounded OPT record.
    let mut bytes = options;
    while !bytes.is_empty() {
        let &[_, _, hi, lo, ref rest @ ..] = bytes else {
            return None;
        };
        bytes = rest.get(usize::from(u16::from_be_bytes([hi, lo]))..)?;
    }
    Some(version)
}

/// Answer one uncompressed IN question without forwarding it anywhere.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn answer(
    message: &[u8],
    lookup: impl FnOnce(&str) -> Vec<Ipv4Addr>,
) -> Option<Vec<u8>> {
    let [
        _,
        _,
        flags,
        resolver_flags,
        0,
        1,
        0,
        0,
        0,
        0,
        0,
        additional,
        ..,
    ] = message
    else {
        return None;
    };
    // Recognize the resolver's AD/CD request bits. This local registry
    // does no DNSSEC validation and never sets those response bits.
    if *flags & !1 != 0 || *resolver_flags & !0x30 != 0 || message.len() > MAX_MESSAGE {
        return None;
    }
    let mut cursor = HEADER;
    let mut name = String::new();
    loop {
        let length = *message.get(cursor)? as usize;
        cursor += 1;
        if length == 0 {
            break;
        }
        let segment = message.get(cursor..cursor + length)?;
        // Service-discovery queries such as _grpc_config need a prompt
        // NXDOMAIN when absent. Registration still uses the stricter label rule.
        let service_query = (2..=63).contains(&segment.len())
            && segment[0] == b'_'
            && segment[1..]
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
        if !label(segment) && !service_query {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.extend(
            segment
                .iter()
                .map(|byte| char::from(byte.to_ascii_lowercase())),
        );
        cursor += length;
    }
    if name.is_empty() || name.len() > 253 {
        return None;
    }
    let question_end = cursor + 4;
    let &[kind_hi, kind_lo, 0, 1] = message.get(cursor..question_end)? else {
        return None;
    };
    let kind = u16::from_be_bytes([kind_hi, kind_lo]);
    if matches!(kind, 0 | 41) {
        return None;
    }
    let tail = message.get(question_end..)?;
    let edns = match *additional {
        0 if tail.is_empty() => None,
        1 => Some(edns_version(tail)?),
        _ => return None,
    };
    let bad_version = edns.is_some_and(|version| version != 0);
    let addresses = if bad_version {
        Vec::new()
    } else {
        lookup(&name)
    };
    let mut response = message[..question_end].to_vec();
    response[2] = 0x84 | *flags;
    response[3] = if addresses.is_empty() && !bad_version {
        3
    } else {
        0
    };
    // A known service has no IPv6 addresses. The bridge has at most 8 peers.
    if kind == 1 {
        for ip in addresses.into_iter().take(8) {
            response[7] += 1;
            response.extend_from_slice(b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x00\x00\x04");
            response.extend_from_slice(&ip.octets());
        }
    }
    if edns.is_some() {
        // OPT goes after any answers. Advertise the fixed local UDP budget,
        // omit DNSSEC flags, and use extended RCODE 1 for BADVERS.
        let [high, low] = (MAX_MESSAGE as u16).to_be_bytes();
        response.extend_from_slice(&[0, 0, 41, high, low, u8::from(bad_version), 0, 0, 0, 0, 0]);
    }
    Some(response)
}

/// Preserve local answers; forward only misses from externally routed networks.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn forward_missing(
    query: &[u8],
    mut local: Vec<u8>,
    permitted: bool,
    forward: impl FnOnce(&[u8]) -> std::io::Result<Vec<u8>>,
) -> Vec<u8> {
    if !permitted || local[3] & 15 != 3 {
        return local;
    }
    // The local parser already validated the uncompressed question. Match it
    // exactly as well as the transaction ID before accepting an upstream reply.
    let mut end = HEADER;
    while query[end] != 0 {
        end += usize::from(query[end]) + 1;
    }
    end += 5;
    if let Ok(reply) = forward(query)
        && reply.len() >= end
        && reply.len() <= MAX_MESSAGE
        && reply[..2] == query[..2]
        && reply[2] & 0x80 != 0
        && reply[4..6] == [0, 1]
        && reply[HEADER..end] == query[HEADER..end]
    {
        return reply;
    }
    // Transport failure is not evidence that the requested name is absent.
    local[2] &= !0x04; // Not authoritative.
    local[3] = 0x82; // Recursion available, SERVFAIL.
    local
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUERY: &[u8] =
        b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x03App\x04Test\0\0\x01\0\x01";
    const IP: Ipv4Addr = Ipv4Addr::new(198, 18, 0, 2);

    #[test]
    fn external_miss_uses_upstream_but_local_and_internal_names_do_not() {
        let miss = answer(QUERY, |_| vec![]).unwrap();
        let upstream = answer(QUERY, |_| vec![IP]).unwrap();
        assert_eq!(
            forward_missing(QUERY, miss.clone(), true, |_| Ok(upstream.clone())),
            upstream
        );
        assert_eq!(
            forward_missing(QUERY, miss.clone(), false, |_| panic!(
                "internal DNS leaked"
            )),
            miss
        );
        assert_eq!(
            forward_missing(QUERY, upstream.clone(), true, |_| panic!(
                "local DNS leaked"
            )),
            upstream
        );
    }

    #[test]
    fn upstream_failure_is_servfail_and_negative_answer_is_preserved() {
        let miss = answer(QUERY, |_| vec![]).unwrap();
        let failed = forward_missing(QUERY, miss.clone(), true, |_| {
            Err(std::io::ErrorKind::TimedOut.into())
        });
        assert_eq!(failed[3] & 15, 2);
        assert_eq!(failed[2] & 4, 0);
        assert_eq!(
            forward_missing(QUERY, miss.clone(), true, |_| Ok(miss.clone())),
            miss
        );
        let mut wrong = miss.clone();
        wrong[0] ^= 1;
        assert_eq!(forward_missing(QUERY, miss, true, |_| Ok(wrong))[3] & 15, 2);
    }

    #[test]
    fn authoritative_case_insensitive_a_answer() {
        let mut query = QUERY.to_vec();
        query[3] = 0x20;
        let reply = answer(&query, |name| {
            (name == "app.test").then_some(IP).into_iter().collect()
        })
        .unwrap();
        assert_eq!(&reply[..8], &[0x12, 0x34, 0x85, 0, 0, 1, 0, 1]);
        assert_eq!(&reply[reply.len() - 4..], &IP.octets());
    }

    #[test]
    fn shared_service_returns_each_ipv4_answer() {
        let second = Ipv4Addr::new(198, 18, 0, 7);
        let reply = answer(QUERY, |_| vec![IP, second]).unwrap();
        assert_eq!(reply[7], 2);
        assert_eq!(&reply[QUERY.len() + 12..QUERY.len() + 16], &IP.octets());
        assert_eq!(&reply[reply.len() - 4..], &second.octets());
        assert!(reply.len() <= MAX_MESSAGE);
    }

    #[test]
    fn missing_name_and_known_service_without_ipv6_have_distinct_responses() {
        let mut aaaa = QUERY.to_vec();
        aaaa[QUERY.len() - 3] = 28;
        let reply = answer(&aaaa, |_| vec![IP]).unwrap();
        assert_eq!(&reply[2..8], &[0x85, 0, 0, 1, 0, 0]);
        let reply = answer(QUERY, |_| Vec::new()).unwrap();
        assert_eq!(&reply[2..8], &[0x85, 3, 0, 1, 0, 0]);
    }

    #[test]
    fn edns_query_returns_bounded_opt_after_the_ipv4_answer() {
        let mut query = QUERY.to_vec();
        query[11] = 1;
        query.extend_from_slice(&[0, 0, 41, 4, 208, 0, 0, 128, 0, 0, 5, 0, 12, 0, 1, 0]);
        let reply = answer(&query, |_| vec![IP]).unwrap();
        assert_eq!(reply[7], 1);
        assert_eq!(reply[11], 1);
        assert_eq!(&reply[QUERY.len() + 12..QUERY.len() + 16], &IP.octets());
        assert_eq!(
            &reply[QUERY.len() + 16..],
            &[0, 0, 41, 2, 0, 0, 0, 0, 0, 0, 0]
        );

        let length = query.len();
        assert!(
            answer(&query[..length - 1], |_| panic!(
                "truncated OPT reached lookup"
            ))
            .is_none()
        );
        query[length - 2] = 2;
        assert!(answer(&query, |_| panic!("invalid option reached lookup")).is_none());
        query[length - 2] = 1;
        query[QUERY.len() + 6] = 1;
        let bad_version =
            answer(&query, |_| panic!("unknown EDNS version reached lookup")).unwrap();
        assert_eq!(&bad_version[3..8], &[0, 0, 1, 0, 0]);
        assert_eq!(
            &bad_version[QUERY.len()..],
            &[0, 0, 41, 2, 0, 1, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn txt_and_service_discovery_receive_definite_negative_answers() {
        let mut txt = QUERY.to_vec();
        txt[QUERY.len() - 3] = 16;
        let reply = answer(&txt, |_| vec![IP]).unwrap();
        assert_eq!(&reply[2..8], &[0x85, 0, 0, 1, 0, 0]);

        let query =
            b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x0c_grpc_config\x03app\x04test\0\0\x10\0\x01";
        let reply = answer(query, |name| {
            assert_eq!(name, "_grpc_config.app.test");
            assert!(!valid_name(name));
            Vec::new()
        })
        .unwrap();
        assert_eq!(&reply[2..8], &[0x85, 3, 0, 1, 0, 0]);
    }

    #[test]
    fn malformed_and_unbounded_questions_never_reach_lookup() {
        let mut compressed = QUERY.to_vec();
        compressed[12] = 0xc0;
        let mut two_questions = QUERY.to_vec();
        two_questions[5] = 2;
        for invalid in [
            &QUERY[..QUERY.len() - 1],
            &compressed,
            &two_questions,
            &[0; MAX_MESSAGE + 1],
        ] {
            assert!(answer(invalid, |_| panic!("invalid DNS question reached lookup")).is_none());
        }
        for invalid in [
            "",
            "-alias",
            "alias-",
            "dotted..alias",
            "space alias",
            "alias.",
        ] {
            assert!(!valid_name(invalid));
        }
        assert!(valid_name("api-1.example"));
    }
}
