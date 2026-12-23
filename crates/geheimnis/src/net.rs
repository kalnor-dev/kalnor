//! Canonical network authority parsing and SSRF/loopback IP classification.
//!
//! Shared across sandbox egress filtering, provider URL validation, and local
//! UI-check guards so every trust boundary enforces the same parsing and IP
//! blocklist rules.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr};

/// Parsed authority components of an `http` or `https` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authority {
    /// Lowercase URL scheme (`"http"` or `"https"`).
    pub scheme: String,
    /// Lowercase host without surrounding IPv6 brackets.
    pub host: String,
    /// Optional explicit port (`1..=65535`).
    pub port: Option<u16>,
}

/// Errors returned by [`parse_authority`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorityError {
    /// Input contains control characters, whitespace, or backslashes.
    ControlOrWhitespace,
    /// Input is missing a `://` scheme delimiter.
    MissingScheme,
    /// Scheme is neither `http` nor `https`.
    InvalidScheme,
    /// Authority component is empty.
    EmptyAuthority,
    /// Authority component contains userinfo (`@`).
    ContainsUserinfo,
    /// IPv6 literal brackets or trailing characters are malformed.
    InvalidBracketedHost,
    /// Host portion is empty.
    EmptyHost,
    /// Port is not a valid integer in `1..=65535`.
    InvalidPort,
}

impl fmt::Display for AuthorityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ControlOrWhitespace => f.write_str("URL contains control chars or whitespace"),
            Self::MissingScheme => f.write_str("URL is missing scheme"),
            Self::InvalidScheme => f.write_str("URL scheme must be http or https"),
            Self::EmptyAuthority => f.write_str("URL authority is empty"),
            Self::ContainsUserinfo => f.write_str("URL must not contain credentials"),
            Self::InvalidBracketedHost => f.write_str("URL has an invalid bracketed host"),
            Self::EmptyHost => f.write_str("URL host is empty"),
            Self::InvalidPort => f.write_str("URL has an invalid port"),
        }
    }
}

impl std::error::Error for AuthorityError {}

/// Parses and validates the scheme, host, and optional port of an `http`/`https` URL.
///
/// # Errors
///
/// Returns an [`AuthorityError`] if the URL contains control characters,
/// whitespace, backslashes, userinfo (`@`), a non-`http(s)` scheme, an empty or
/// malformed host, or an invalid port (`0` or non-`u16`).
pub fn parse_authority(url: &str) -> Result<Authority, AuthorityError> {
    if url
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err(AuthorityError::ControlOrWhitespace);
    }
    let (scheme_raw, rest) = url.split_once("://").ok_or(AuthorityError::MissingScheme)?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(AuthorityError::InvalidScheme);
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err(AuthorityError::EmptyAuthority);
    }
    if authority.contains('@') {
        return Err(AuthorityError::ContainsUserinfo);
    }
    let (host_raw, port_raw) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, after) = inner
            .split_once(']')
            .ok_or(AuthorityError::InvalidBracketedHost)?;
        if after.is_empty() {
            (host, None)
        } else if let Some(port) = after.strip_prefix(':') {
            (host, Some(port))
        } else {
            return Err(AuthorityError::InvalidBracketedHost);
        }
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if host.contains(':') {
            return Err(AuthorityError::InvalidBracketedHost);
        }
        (host, Some(port))
    } else {
        (authority, None)
    };
    if host_raw.is_empty() {
        return Err(AuthorityError::EmptyHost);
    }
    let port = match port_raw {
        Some(p) => {
            let parsed = p.parse::<u16>().map_err(|_| AuthorityError::InvalidPort)?;
            if parsed == 0 {
                return Err(AuthorityError::InvalidPort);
            }
            Some(parsed)
        }
        None => None,
    };
    Ok(Authority {
        scheme,
        host: host_raw.to_ascii_lowercase(),
        port,
    })
}

/// Returns `true` if `ip` is a loopback address, including IPv4-mapped
/// (`::ffff:127.0.0.1`) and IPv4-compatible (`::127.0.0.1`) IPv6 forms.
#[must_use]
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback();
            }
            let seg = v6.segments();
            if seg[0..6] == [0; 6] {
                return embedded_ipv4(seg[6], seg[7]).is_loopback();
            }
            false
        }
    }
}

/// Returns `true` if `host` refers to `localhost` (ASCII case-insensitive) or
/// parses as a loopback IP address (with or without surrounding brackets).
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    bare.eq_ignore_ascii_case("localhost") || bare.parse::<IpAddr>().is_ok_and(is_loopback_ip)
}

/// Returns `true` if `ip` is non-public (private, loopback, link-local,
/// unspecified, multicast, broadcast, CGNAT, documentation, benchmarking,
/// reserved, or an IPv6 transition/embedded form pointing to one of those).
#[must_use]
pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_ipv4(v4),
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_ipv4(mapped);
            }
            if seg[0..6] == [0; 6] {
                return is_private_ipv4(embedded_ipv4(seg[6], seg[7]));
            }
            if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6] == [0; 4] {
                return is_private_ipv4(embedded_ipv4(seg[6], seg[7]));
            }
            if seg[0] == 0x2002 {
                return is_private_ipv4(embedded_ipv4(seg[1], seg[2]));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg[0] & 0xfe00) == 0xfc00
                || (seg[0] & 0xffc0) == 0xfe80
                || (seg[0] & 0xffc0) == 0xfec0
                || (seg[0] == 0x0100 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0)
                || (seg[0] == 0x2001 && seg[1] == 0x0db8)
                || (seg[0] == 0x2001 && seg[1] == 0x0000)
                || (seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2] == 0x0001)
        }
    }
}

/// Returns `true` if `ip` is an RFC 1918 IPv4 literal or an IPv6 `fd00::/8`
/// ULA literal (used by the external-provider LAN HTTP exception).
#[must_use]
pub fn is_lan_literal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xff00) == 0xfd00,
    }
}

fn is_private_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_multicast()
        || v4.is_broadcast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || o[0] >= 240
}

fn embedded_ipv4(high: u16, low: u16) -> Ipv4Addr {
    let h = high.to_be_bytes();
    let l = low.to_be_bytes();
    Ipv4Addr::new(h[0], h[1], l[0], l[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn parse_authority_valid_and_invalid_matrix() {
        let a = parse_authority("HTTPS://Example.COM:8443/v1?x=1#frag").unwrap();
        assert_eq!(a.scheme, "https");
        assert_eq!(a.host, "example.com");
        assert_eq!(a.port, Some(8443));

        let v6 = parse_authority("http://[::1]:11434/api").unwrap();
        assert_eq!(v6.scheme, "http");
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.port, Some(11434));

        assert_eq!(
            parse_authority("http://127.0.0.1:65535").unwrap().port,
            Some(65535)
        );
        assert_eq!(
            parse_authority("http://127.0.0.1:0"),
            Err(AuthorityError::InvalidPort)
        );
        assert_eq!(
            parse_authority("http://127.0.0.1:65536"),
            Err(AuthorityError::InvalidPort)
        );
        assert_eq!(
            parse_authority("http://127.0.0.1@evil.com/"),
            Err(AuthorityError::ContainsUserinfo)
        );
        assert_eq!(
            parse_authority(r"http://127.0.0.1\@evil.com"),
            Err(AuthorityError::ControlOrWhitespace)
        );
        assert_eq!(
            parse_authority("http://localhost\n/"),
            Err(AuthorityError::ControlOrWhitespace)
        );
        assert_eq!(
            parse_authority("ftp://example.com"),
            Err(AuthorityError::InvalidScheme)
        );
        assert_eq!(
            parse_authority("file:///etc/passwd"),
            Err(AuthorityError::InvalidScheme)
        );
        assert_eq!(
            parse_authority("localhost:8080"),
            Err(AuthorityError::MissingScheme)
        );
        assert_eq!(
            parse_authority("http://[::1"),
            Err(AuthorityError::InvalidBracketedHost)
        );
        assert_eq!(
            parse_authority("http://[::1]extra"),
            Err(AuthorityError::InvalidBracketedHost)
        );
        assert_eq!(
            parse_authority("http://"),
            Err(AuthorityError::EmptyAuthority)
        );
        assert_eq!(
            parse_authority("http://:8080"),
            Err(AuthorityError::EmptyHost)
        );
    }

    #[test]
    fn loopback_checks_ipv4_ipv6_and_names() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("LOCALHOST"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.0.0.2"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("::ffff:127.0.0.1"));
        assert!(is_loopback_host("::127.0.0.1"));
        assert!(!is_loopback_host("128.0.0.1"));
        assert!(!is_loopback_host("localhost.evil.com"));
        assert!(!is_loopback_host("192.168.1.1"));
    }

    #[test]
    fn private_ip_ssrf_matrix() {
        for priv_ip in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.0",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.254",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "ff02::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "fec0::1",
            "100::1",
            "2001:db8::1",
            "2001:0000:4136:e378::1",
            "64:ff9b:1::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "64:ff9b::10.0.0.1",
            "64:ff9b::169.254.169.254",
            "2002:7f00:0001::1",
            "2002:a9fe:a9fe::1",
        ] {
            assert!(is_private_ip(ip(priv_ip)), "expected private: {priv_ip}");
        }

        for pub_ip in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            "64:ff9b::8.8.8.8",
        ] {
            assert!(!is_private_ip(ip(pub_ip)), "expected public: {pub_ip}");
        }
    }

    #[test]
    fn lan_literal_ip_matrix() {
        assert!(is_lan_literal_ip(ip("10.0.0.1")));
        assert!(is_lan_literal_ip(ip("172.16.0.1")));
        assert!(is_lan_literal_ip(ip("192.168.1.10")));
        assert!(is_lan_literal_ip(ip("fd00::1")));
        assert!(!is_lan_literal_ip(ip("127.0.0.1")));
        assert!(!is_lan_literal_ip(ip("169.254.169.254")));
        assert!(!is_lan_literal_ip(ip("fc00::1")));
        assert!(!is_lan_literal_ip(ip("8.8.8.8")));
    }
}
