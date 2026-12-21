//! Host types shared by the Interceptor, the tap, the Capture_Engine, and the Spool_Writer.
//!
//! `NormalizedHost` holds the Normalized_Host of the glossary as arbitrary bytes. It comes from
//! untrusted input, so it is neither required to be UTF-8 nor to be non-empty.

#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use bytes::Bytes;

/// The longest Plain_DNS_Name, in bytes.
const MAX_PLAIN_DNS_NAME_LEN: usize = 253;

/// The most ASCII digits that the port rule accepts after a ":".
const MAX_PORT_DIGITS: usize = 5;

/// The Target host after the normalization of the glossary, held as arbitrary bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NormalizedHost(Bytes);

/// The one error of the host types: a Target needs a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// The host is empty.
    Empty,
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostError::Empty => write!(f, "the host is empty"),
        }
    }
}

impl std::error::Error for HostError {}

impl NormalizedHost {
    /// The constructor for client input. `input` is the host as received, with or without a
    /// port. It cannot fail. It removes the port, brackets an unbracketed IPv6 literal, removes
    /// one trailing ".", and lowercases the ASCII letters, in that order.
    pub fn new(input: &[u8]) -> Self {
        let host = remove_port(input);
        let host = bracket_ipv6(host);
        let host = host.strip_suffix(b".").unwrap_or(&host);
        NormalizedHost(Bytes::from(host.to_ascii_lowercase()))
    }

    /// The lossless constructor for bytes that are already normalized. It takes any bytes and
    /// changes nothing, so `from_normalized(h.as_bytes()) == h` for every host.
    pub fn from_normalized(host: impl Into<Bytes>) -> Self {
        NormalizedHost(host.into())
    }

    /// An IP address as a host. IPv4 is dotted-decimal. IPv6 is the standard text form of the
    /// address between brackets.
    pub fn from_ip(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => NormalizedHost(Bytes::from(v4.to_string())),
            IpAddr::V6(v6) => NormalizedHost(Bytes::from(format!("[{v6}]"))),
        }
    }

    /// The address of `addr` as a host, dropping the port. An IPv6 address with a scope id other
    /// than 0 carries `%` and the decimal scope id inside the brackets.
    pub fn from_socket_addr(addr: SocketAddr) -> Self {
        match addr {
            SocketAddr::V6(v6) if v6.scope_id() != 0 => {
                NormalizedHost(Bytes::from(format!("[{}%{}]", v6.ip(), v6.scope_id())))
            }
            other => Self::from_ip(other.ip()),
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The host as text, when its bytes are valid UTF-8.
    pub fn to_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }

    /// The host as a connect string for the resolver: an IPv6 literal without its brackets.
    /// `None` when the bytes are not valid UTF-8.
    pub fn connect_host(&self) -> Option<&str> {
        let text = self.to_str()?;
        let unbracketed = text
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'));
        Some(unbracketed.unwrap_or(text))
    }

    /// The Plain_DNS_Name test of the glossary on this host.
    pub fn is_plain_dns_name(&self) -> bool {
        is_plain_dns_name(&self.0)
    }

    /// `Some` for an IPv4 dotted-decimal host, and for a bracketed host whose content, up to any
    /// "%", parses as an IPv6 address.
    pub fn ip_literal(&self) -> Option<IpAddr> {
        let text = self.to_str()?;
        if let Some(inner) = text
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
        {
            let address = inner.split('%').next().unwrap_or(inner);
            return address.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
        }
        text.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
    }
}

impl fmt::Display for NormalizedHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0.escape_ascii())
    }
}

/// The Plain_DNS_Name test of the glossary on raw bytes: one or more dot-separated non-empty
/// labels of lowercase ASCII letters, ASCII digits, and hyphens, at most 253 bytes in all.
pub fn is_plain_dns_name(host: &[u8]) -> bool {
    if host.is_empty() || host.len() > MAX_PLAIN_DNS_NAME_LEN {
        return false;
    }
    host.split(|byte| *byte == b'.').all(|label| {
        !label.is_empty()
            && label
                .iter()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    })
}

/// True for one to five ASCII digits.
fn is_port_digits(bytes: &[u8]) -> bool {
    (1..=MAX_PORT_DIGITS).contains(&bytes.len()) && bytes.iter().all(u8::is_ascii_digit)
}

/// Step 1: remove the port. It decides what is removed and never rejects.
fn remove_port(input: &[u8]) -> &[u8] {
    if input.first() == Some(&b'[') {
        let Some(close) = input.iter().position(|byte| *byte == b']') else {
            return input;
        };
        let Some((host, rest)) = input.split_at_checked(close.saturating_add(1)) else {
            return input;
        };
        return match rest.split_first() {
            None => input,
            Some((b':', digits)) if is_port_digits(digits) => host,
            Some(_) => input,
        };
    }
    let mut colons = input.iter().enumerate().filter(|(_, byte)| **byte == b':');
    if let (Some((position, _)), None) = (colons.next(), colons.next())
        && let Some((host, rest)) = input.split_at_checked(position)
        && let Some(digits) = rest.get(1..)
        && is_port_digits(digits)
    {
        return host;
    }
    input
}

/// Step 2: wrap an unbracketed IPv6 literal in brackets.
fn bracket_ipv6(host: &[u8]) -> Vec<u8> {
    let candidate = !host.iter().any(|byte| matches!(byte, b'[' | b']'))
        && host.iter().filter(|byte| **byte == b':').count() >= 2;
    if candidate {
        let mut parts = host.splitn(2, |byte| *byte == b'%');
        let address = parts.next().unwrap_or_default();
        let zone = parts.next();
        let address_ok = std::str::from_utf8(address)
            .ok()
            .is_some_and(|text| text.parse::<Ipv6Addr>().is_ok());
        let zone_ok = zone.is_none_or(|zone| !zone.is_empty());
        if address_ok && zone_ok {
            let mut wrapped = Vec::with_capacity(host.len().saturating_add(2));
            wrapped.push(b'[');
            wrapped.extend_from_slice(host);
            wrapped.push(b']');
            return wrapped;
        }
    }
    host.to_vec()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn norm(input: &str) -> String {
        NormalizedHost::new(input.as_bytes()).to_string()
    }

    #[test]
    fn removes_port_and_normalizes() {
        assert_eq!(norm("Example.COM:443"), "example.com");
        assert_eq!(norm("example.com."), "example.com");
        assert_eq!(norm("a.."), "a.");
        assert_eq!(norm("."), "");
        assert_eq!(norm(":80"), "");
        assert_eq!(norm(""), "");
        assert_eq!(norm("host:123456"), "host:123456");
        assert_eq!(norm("host:"), "host:");
    }

    #[test]
    fn brackets_ipv6_and_keeps_other_colons() {
        assert_eq!(norm("[::1]:443"), "[::1]");
        assert_eq!(norm("[::1]"), "[::1]");
        assert_eq!(norm("::1"), "[::1]");
        assert_eq!(norm("2001:DB8::1"), "[2001:db8::1]");
        assert_eq!(norm("FE80::1%ETH0"), "[fe80::1%eth0]");
        assert_eq!(norm("fe80::1%"), "fe80::1%");
        assert_eq!(norm("a:b:c"), "a:b:c");
        assert_eq!(norm("[abc]"), "[abc]");
        assert_eq!(norm("[::1]x"), "[::1]x");
    }

    #[test]
    fn non_utf8_bytes_survive() {
        let host = NormalizedHost::new(b"\xFF\xC3A");
        assert_eq!(host.as_bytes(), b"\xFF\xC3a");
        assert_eq!(host.to_str(), None);
        assert_eq!(host.connect_host(), None);
        assert_eq!(host.to_string(), "\\xff\\xc3a");
    }

    #[test]
    fn from_normalized_is_lossless() {
        let host = NormalizedHost::from_normalized(&b"a.:80"[..]);
        assert_eq!(host.as_bytes(), b"a.:80");
    }

    #[test]
    fn ip_constructors_and_literals() {
        let v6 = NormalizedHost::from_ip("::1".parse().unwrap());
        assert_eq!(v6.as_bytes(), b"[::1]");
        assert_eq!(v6.connect_host(), Some("::1"));
        assert_eq!(v6.ip_literal(), Some("::1".parse().unwrap()));
        let v4 = NormalizedHost::from_socket_addr("10.0.0.1:80".parse().unwrap());
        assert_eq!(v4.as_bytes(), b"10.0.0.1");
        assert_eq!(v4.ip_literal(), Some("10.0.0.1".parse().unwrap()));
        assert!(v4.is_plain_dns_name());
        assert!(!v6.is_plain_dns_name());
        let scoped = SocketAddr::V6(std::net::SocketAddrV6::new(
            "fe80::1".parse().unwrap(),
            80,
            0,
            3,
        ));
        let scoped = NormalizedHost::from_socket_addr(scoped);
        assert_eq!(scoped.as_bytes(), b"[fe80::1%3]");
        assert_eq!(scoped.ip_literal(), Some("fe80::1".parse().unwrap()));
        assert_eq!(NormalizedHost::new(b"[abc]").ip_literal(), None);
    }

    #[test]
    fn plain_dns_name_rule() {
        assert!(is_plain_dns_name(b"a-b.example.com"));
        assert!(!is_plain_dns_name(b""));
        assert!(!is_plain_dns_name(b"a..b"));
        assert!(!is_plain_dns_name(b"A.b"));
        assert!(!is_plain_dns_name(b"a_b"));
        assert!(is_plain_dns_name(&[b'a'; 253]));
        assert!(!is_plain_dns_name(&[b'a'; 254]));
    }

    #[test]
    fn host_error_displays() {
        assert_eq!(HostError::Empty.to_string(), "the host is empty");
    }
}
