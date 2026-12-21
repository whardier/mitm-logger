//! Property tests for `NormalizedHost` and `is_plain_dns_name`.
//!
//! Feature: mitm-logger-relay, Property 3 (NormalizedHost part): Authorities round-trip and
//! normalize. The relay spec adds the authority and `Target` parts to its own tests. These tests
//! also support spool Properties 2 and 20, which rely on `NormalizedHost` holding arbitrary bytes.
//!
//! **Validates: Requirements 1.6, 1.7, 1.8, 5.12**

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use mitm_ports::{NormalizedHost, is_plain_dns_name};
use proptest::prelude::*;

const CASES: u32 = 256;

/// Bytes that exercise the port, bracket, dot, and case rules far more often than uniform bytes.
const TRICKY_ALPHABET: &[u8] = b"0123456789abcdefABCDEFgzGZ:.[]%-_ ";

/// Bytes for the "not an IPv6 address" strategy: no brackets, so only the colon rule applies.
const UNBRACKETED_ALPHABET: &[u8] = b"0123456789abcdefABCDEFgzGZ:.%-_";

/// Bytes for the Plain_DNS_Name comparison: mostly legal bytes with a few illegal ones.
const DNS_ALPHABET: &[u8] = b"abcxyz019-.-.A_ ";

fn alphabet_bytes(
    alphabet: &'static [u8],
    len: std::ops::Range<usize>,
) -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(prop::sample::select(alphabet), len)
}

fn any_input() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        prop::collection::vec(any::<u8>(), 0..64),
        alphabet_bytes(TRICKY_ALPHABET, 0..32),
    ]
}

fn any_host() -> impl Strategy<Value = NormalizedHost> {
    prop_oneof![
        any_input().prop_map(|bytes| NormalizedHost::new(&bytes)),
        any_input().prop_map(NormalizedHost::from_normalized),
    ]
}

fn dns_label() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9]([a-zA-Z0-9-]{0,10}[a-zA-Z0-9])?"
}

fn dns_name() -> impl Strategy<Value = String> {
    prop::collection::vec(dns_label(), 1..5).prop_map(|labels| labels.join("."))
}

fn ipv4_text() -> impl Strategy<Value = String> {
    any::<Ipv4Addr>().prop_map(|addr| addr.to_string())
}

fn zone() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9]{1,8}"
}

/// A bracketed IPv6 literal, with a zone identifier about half of the time.
fn bracketed_ipv6_text() -> impl Strategy<Value = String> {
    (any::<Ipv6Addr>(), prop::option::of(zone())).prop_map(|(addr, zone)| match zone {
        Some(zone) => format!("[{addr}%{zone}]"),
        None => format!("[{addr}]"),
    })
}

fn valid_host_text() -> impl Strategy<Value = String> {
    prop_oneof![dns_name(), ipv4_text(), bracketed_ipv6_text()]
}

fn port() -> impl Strategy<Value = u16> {
    1..=u16::MAX
}

/// A byte string with two or more ":" and no "[" or "]" whose part before the first "%" is not
/// an IPv6 address.
fn non_ipv6_with_colons() -> impl Strategy<Value = Vec<u8>> {
    (
        alphabet_bytes(UNBRACKETED_ALPHABET, 0..8),
        alphabet_bytes(UNBRACKETED_ALPHABET, 0..8),
        alphabet_bytes(UNBRACKETED_ALPHABET, 0..8),
    )
        .prop_map(|(a, b, c)| {
            let mut bytes = a;
            bytes.push(b':');
            bytes.extend_from_slice(&b);
            bytes.push(b':');
            bytes.extend_from_slice(&c);
            bytes
        })
        .prop_filter("the part before the first % is an IPv6 address", |bytes| {
            let address = bytes.split(|byte| *byte == b'%').next().unwrap_or_default();
            !std::str::from_utf8(address).is_ok_and(|text| text.parse::<Ipv6Addr>().is_ok())
        })
}

/// An independent check of the glossary rule, as a byte-by-byte state machine instead of a split
/// into labels.
fn reference_plain_dns_name(host: &[u8]) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let mut label_len = 0usize;
    for byte in host {
        match byte {
            b'.' => {
                if label_len == 0 {
                    return false;
                }
                label_len = 0;
            }
            b'a'..=b'z' | b'0'..=b'9' | b'-' => label_len += 1,
            _ => return false,
        }
    }
    label_len > 0
}

fn is_bracketed(bytes: &[u8]) -> bool {
    bytes.first() == Some(&b'[') && bytes.last() == Some(&b']')
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(CASES))]

    #[test]
    fn new_never_panics_and_leaves_no_uppercase(input in any_input()) {
        let host = NormalizedHost::new(&input);
        prop_assert!(!host.as_bytes().iter().any(u8::is_ascii_uppercase));
        // Display is total as well.
        let _ = host.to_string();
    }

    #[test]
    fn port_does_not_change_the_host(text in valid_host_text(), port in port()) {
        let with_port = NormalizedHost::new(format!("{text}:{port}").as_bytes());
        prop_assert_eq!(with_port, NormalizedHost::new(text.as_bytes()));
    }

    #[test]
    fn ipv6_text_gets_its_bracketed_form(
        addr in any::<Ipv6Addr>(),
        zone in prop::option::of(zone()),
        brackets in any::<bool>(),
        upper in any::<bool>(),
    ) {
        let mut inner = addr.to_string();
        if let Some(zone) = &zone {
            inner.push('%');
            inner.push_str(zone);
        }
        let inner = if upper { inner.to_ascii_uppercase() } else { inner };
        let input = if brackets { format!("[{inner}]") } else { inner.clone() };
        let expected = format!("[{}]", inner.to_ascii_lowercase());
        let host = NormalizedHost::new(input.as_bytes());
        prop_assert_eq!(host.as_bytes(), expected.as_bytes());
    }

    #[test]
    fn non_ipv6_with_colons_keeps_its_bytes(input in non_ipv6_with_colons()) {
        let trimmed = input.strip_suffix(b".").unwrap_or(&input);
        let expected = trimmed.to_ascii_lowercase();
        let host = NormalizedHost::new(&input);
        prop_assert_eq!(host.as_bytes(), expected.as_slice());
    }

    #[test]
    fn from_normalized_keeps_every_byte_string(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let host = NormalizedHost::from_normalized(bytes.clone());
        prop_assert_eq!(host.as_bytes(), bytes.as_slice());
    }

    #[test]
    fn from_normalized_round_trips_every_host(host in any_host()) {
        let again = NormalizedHost::from_normalized(host.as_bytes().to_vec());
        prop_assert_eq!(again, host);
    }

    #[test]
    fn from_ip_brackets_exactly_ipv6(ip in any::<IpAddr>()) {
        let host = NormalizedHost::from_ip(ip);
        prop_assert_eq!(is_bracketed(host.as_bytes()), ip.is_ipv6());
        prop_assert_eq!(host.ip_literal(), Some(ip));
    }

    #[test]
    fn from_socket_addr_brackets_exactly_ipv6(addr in any::<SocketAddr>()) {
        let host = NormalizedHost::from_socket_addr(addr);
        prop_assert_eq!(is_bracketed(host.as_bytes()), addr.is_ipv6());
        // The design's `ip_literal` ignores a zone, so the address is returned for any scope id.
        prop_assert_eq!(host.ip_literal(), Some(addr.ip()));
    }

    #[test]
    fn plain_dns_name_matches_the_reference(
        bytes in prop_oneof![
            prop::collection::vec(any::<u8>(), 0..32),
            alphabet_bytes(DNS_ALPHABET, 0..24),
            // Names around the 253-byte limit.
            (120usize..140).prop_map(|n| "a.".repeat(n).into_bytes()),
            (250usize..257).prop_map(|n| vec![b'a'; n]),
        ],
    ) {
        let expected = reference_plain_dns_name(&bytes);
        prop_assert_eq!(is_plain_dns_name(&bytes), expected);
        prop_assert_eq!(NormalizedHost::from_normalized(bytes).is_plain_dns_name(), expected);
    }

    #[test]
    fn plain_dns_name_on_hosts(addr4 in any::<Ipv4Addr>(), addr6 in any::<Ipv6Addr>()) {
        prop_assert!(!NormalizedHost::from_normalized(Vec::new()).is_plain_dns_name());
        prop_assert!(NormalizedHost::from_ip(IpAddr::V4(addr4)).is_plain_dns_name());
        prop_assert!(NormalizedHost::new(addr4.to_string().as_bytes()).is_plain_dns_name());
        prop_assert!(!NormalizedHost::from_ip(IpAddr::V6(addr6)).is_plain_dns_name());
        let bracketed = format!("[{addr6}]");
        prop_assert!(!NormalizedHost::new(bracketed.as_bytes()).is_plain_dns_name());
        prop_assert!(!NormalizedHost::new(addr6.to_string().as_bytes()).is_plain_dns_name());
    }
}
