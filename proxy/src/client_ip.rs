//! Client IP resolution and trusted-IP matching.

use std::net::IpAddr;

use http::HeaderMap;
use ipnet::IpNet;
use serde::{Deserialize, Serialize};

/// Where the proxy reads the client IP from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientIpSource {
    /// Use the peer address of the TCP connection.
    #[default]
    Connection,
    /// Use the first valid IP in the `X-Forwarded-For` header, falling back to
    /// the peer address when the header is absent or invalid.
    XForwardedFor,
}

/// Resolves the client IP from the peer address and request headers.
pub fn resolve(source: ClientIpSource, peer_ip: IpAddr, headers: &HeaderMap) -> IpAddr {
    match source {
        ClientIpSource::Connection => canonical_ip(peer_ip),
        ClientIpSource::XForwardedFor => {
            first_forwarded_for(headers).unwrap_or_else(|| canonical_ip(peer_ip))
        }
    }
}

/// Resolves the client IP from a pre-extracted `X-Forwarded-For` header value.
///
/// The first valid IP wins; malformed and `unknown` entries are skipped. Falls
/// back to `peer_ip` when no valid IP is present.
pub fn resolve_with_forwarded_for(
    source: ClientIpSource,
    peer_ip: IpAddr,
    header: Option<&str>,
) -> IpAddr {
    match source {
        ClientIpSource::Connection => canonical_ip(peer_ip),
        ClientIpSource::XForwardedFor => header
            .and_then(first_valid_ip)
            .map(canonical_ip)
            .unwrap_or_else(|| canonical_ip(peer_ip)),
    }
}

/// Parses the first valid IP from an `X-Forwarded-For` header value.
pub fn first_valid_ip(header: &str) -> Option<IpAddr> {
    header
        .split(',')
        .map(str::trim)
        .find_map(|part| part.parse::<IpAddr>().ok())
}

fn first_forwarded_for(headers: &HeaderMap) -> Option<IpAddr> {
    for value in headers.get_all(http::header::HeaderName::from_static("x-forwarded-for")) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        if let Some(ip) = first_valid_ip(value) {
            return Some(ip);
        }
    }
    None
}

/// Normalises IPv4-mapped IPv6 addresses to their IPv4 form so ban, trusted
/// and rate-limit checks see the same address regardless of socket family.
pub fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        IpAddr::V4(_) => ip,
    }
}

/// Returns true when `ip` matches any trusted network. Linear scan is fine for
/// the documented maximum of 100 entries.
pub fn is_trusted(ip: IpAddr, trusted: &[IpNet]) -> bool {
    let canonical = canonical_ip(ip);
    trusted
        .iter()
        .any(|network| network.contains(&canonical) || network.contains(&ip))
}

/// Parses a bare IP (`/32` or `/128`) or a CIDR range.
pub fn parse_network(value: &str) -> Option<IpNet> {
    if value.contains('/') {
        return value.parse::<IpNet>().ok();
    }
    let ip = value.parse::<IpAddr>().ok()?;
    Some(IpNet::from(ip))
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;

    use super::*;

    #[test]
    fn connection_source_ignores_forwarded_header() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("203.0.113.5"));
        let peer: IpAddr = "198.51.100.9".parse().unwrap();
        assert_eq!(resolve(ClientIpSource::Connection, peer, &headers), peer);
        assert_eq!(
            resolve_with_forwarded_for(ClientIpSource::Connection, peer, Some("203.0.113.5")),
            peer
        );
    }

    #[test]
    fn forwarded_for_uses_first_valid_ip() {
        let peer: IpAddr = "198.51.100.9".parse().unwrap();
        assert_eq!(
            resolve_with_forwarded_for(
                ClientIpSource::XForwardedFor,
                peer,
                Some("203.0.113.5, 10.0.0.1")
            ),
            "203.0.113.5".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            resolve_with_forwarded_for(
                ClientIpSource::XForwardedFor,
                peer,
                Some("unknown, 2001:db8::1, 10.0.0.1")
            ),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            resolve_with_forwarded_for(
                ClientIpSource::XForwardedFor,
                peer,
                Some("  , bogus , 203.0.113.7 ")
            ),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn forwarded_for_falls_back_to_peer_when_invalid_or_missing() {
        let peer: IpAddr = "198.51.100.9".parse().unwrap();
        for header in [
            None,
            Some(""),
            Some("unknown"),
            Some("not-an-ip"),
            Some("203.0.113.5:80"),
        ] {
            assert_eq!(
                resolve_with_forwarded_for(ClientIpSource::XForwardedFor, peer, header),
                peer
            );
        }
    }

    #[test]
    fn reads_forwarded_for_from_headers_across_values() {
        let peer: IpAddr = "198.51.100.9".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.append("x-forwarded-for", HeaderValue::from_static("garbage"));
        headers.append(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.8, 10.0.0.1"),
        );
        assert_eq!(
            resolve(ClientIpSource::XForwardedFor, peer, &headers),
            "203.0.113.8".parse::<IpAddr>().unwrap()
        );

        let mut invalid_bytes = HeaderMap::new();
        invalid_bytes.insert(
            "x-forwarded-for",
            HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap(),
        );
        assert_eq!(
            resolve(ClientIpSource::XForwardedFor, peer, &invalid_bytes),
            peer
        );
    }

    #[test]
    fn canonicalises_ipv4_mapped_ipv6() {
        let mapped: IpAddr = "::ffff:203.0.113.5".parse().unwrap();
        assert_eq!(
            canonical_ip(mapped),
            "203.0.113.5".parse::<IpAddr>().unwrap()
        );
        let plain: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(canonical_ip(plain), plain);
    }

    #[test]
    fn parses_network_values() {
        assert_eq!(
            parse_network("203.0.113.10"),
            Some("203.0.113.10/32".parse().unwrap())
        );
        assert_eq!(
            parse_network("2001:db8::1"),
            Some("2001:db8::1/128".parse().unwrap())
        );
        assert_eq!(
            parse_network("10.0.0.0/24"),
            Some("10.0.0.0/24".parse().unwrap())
        );
        assert_eq!(
            parse_network("2001:db8::/32"),
            Some("2001:db8::/32".parse().unwrap())
        );
        assert_eq!(parse_network("not-a-network"), None);
        assert_eq!(parse_network("10.0.0.0/99"), None);
        assert_eq!(parse_network(""), None);
    }

    #[test]
    fn trusted_matching_covers_single_ips_cidrs_and_ipv4_mapped() {
        let trusted: Vec<IpNet> = [
            parse_network("203.0.113.10").unwrap(),
            parse_network("10.0.0.0/24").unwrap(),
            parse_network("2001:db8::/32").unwrap(),
        ]
        .into();
        assert!(is_trusted("203.0.113.10".parse().unwrap(), &trusted));
        assert!(is_trusted("10.0.0.42".parse().unwrap(), &trusted));
        assert!(is_trusted("2001:db8::abcd".parse().unwrap(), &trusted));
        assert!(is_trusted("::ffff:10.0.0.42".parse().unwrap(), &trusted));
        assert!(!is_trusted("203.0.113.11".parse().unwrap(), &trusted));
        assert!(!is_trusted("10.0.1.1".parse().unwrap(), &trusted));
        assert!(!is_trusted("2001:db9::1".parse().unwrap(), &trusted));
        assert!(!is_trusted("203.0.113.10".parse().unwrap(), &[]));
    }

    #[test]
    fn source_serializes_as_documented() {
        assert_eq!(
            serde_json::to_string(&ClientIpSource::Connection).unwrap(),
            "\"connection\""
        );
        assert_eq!(
            serde_json::to_string(&ClientIpSource::XForwardedFor).unwrap(),
            "\"x_forwarded_for\""
        );
    }
}
