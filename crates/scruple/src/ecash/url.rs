//! RFC 3986 gateway URL canonicalization and SSRF protection for SIP-0002 federations.
//!
//! Enforces strict HTTPS on Mainnet (permitting `http://*.onion` only when Tor/SOCKS5 proxy
//! is active, and `http://localhost` / loopback only in explicit dev/test contexts) and rejects
//! embedded credentials, query/fragment/backslash injection, dot-segment traversal, private/local
//! IPv4/IPv6 ranges, IPv4-mapped IPv6 addresses, and cloud metadata endpoints.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use crate::error::{ScrupleError, ScrupleResult};

const MAX_GATEWAY_URL_LEN: usize = 256;

/// Policy controlling which non-HTTPS schemes are permitted during URL validation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GatewayUrlPolicy {
    /// Allow `http://*.onion` (only when a SOCKS5/Tor proxy is active).
    pub allow_onion_http: bool,
    /// Allow plaintext `http://localhost` / `http://127.0.0.1` / `http://[::1]` (tests/devnet only).
    pub allow_loopback_http: bool,
}

impl GatewayUrlPolicy {
    pub const fn strict_mainnet(allow_onion_http: bool) -> Self {
        Self {
            allow_onion_http,
            allow_loopback_http: false,
        }
    }
}

/// Returns `true` if `ip` is NOT globally routable (loopback, RFC1918, CGNAT, link-local,
/// ULA, unspecified, multicast, documentation, benchmarking, or IPv4-mapped non-public).
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_ipv4(v4),
        IpAddr::V6(v6) => is_non_public_ipv6(v6),
    }
}

fn is_non_public_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_unspecified()          // 0.0.0.0/8
        || o[0] == 0
        || v4.is_loopback()      // 127.0.0.0/8
        || v4.is_private()       // 10/8, 172.16/12, 192.168/16
        || v4.is_link_local()    // 169.254.0.0/16 (incl. 169.254.169.254 metadata)
        || v4.is_broadcast()     // 255.255.255.255
        || v4.is_multicast()     // 224.0.0.0/4
        || v4.is_documentation() // 192.0.2/24, 198.51.100/24, 203.0.113/24
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64) // CGNAT 100.64.0.0/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)     // IETF protocol assignments 192.0.0.0/24
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // Benchmarking 198.18.0.0/15
        || o[0] >= 240                                  // Reserved 240.0.0.0/4
}

fn is_non_public_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_non_public_ipv4(mapped);
    }
    if let Some(compat) = v6.to_ipv4() {
        return is_non_public_ipv4(compat);
    }
    let segs = v6.segments();
    // NAT64 well-known prefix (64:ff9b::/96) and local-use NAT64 (64:ff9b:1::/48).
    let is_nat64 = (segs[0] == 0x0064
        && segs[1] == 0xff9b
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0
        && segs[5] == 0)
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001);
    // 6to4 (2002::/16) wrapping a non-public IPv4 address.
    let is_6to4_non_public = segs[0] == 0x2002 && {
        let embedded = Ipv4Addr::new(
            (segs[1] >> 8) as u8,
            segs[1] as u8,
            (segs[2] >> 8) as u8,
            segs[2] as u8,
        );
        is_non_public_ipv4(embedded)
    };
    // Teredo (2001:0000::/32) tunnels arbitrary obfuscated IPv4 endpoints.
    let is_teredo = segs[0] == 0x2001 && segs[1] == 0x0000;

    v6.is_unspecified()                                // ::
        || v6.is_loopback()                            // ::1
        || v6.is_multicast()                           // ff00::/8
        || (segs[0] & 0xfe00) == 0xfc00                // ULA fc00::/7
        || (segs[0] & 0xffc0) == 0xfe80                // Link-local fe80::/10
        || (segs[0] & 0xffc0) == 0xfec0                // Site-local deprecated fec0::/10
        || (segs[0] == 0x2001 && segs[1] == 0x0db8)    // Documentation 2001:db8::/32
        || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0) // Discard 100::/64
        || is_nat64
        || is_6to4_non_public
        || is_teredo
}

/// Strictly validate and canonicalize a federation gateway URL against RFC 3986 and SSRF rules.
pub fn validate_untrusted_gateway_url(raw: &str, policy: GatewayUrlPolicy) -> ScrupleResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_GATEWAY_URL_LEN {
        return Err(ScrupleError::InvalidArgument(
            "gateway URL is empty or exceeds maximum length".into(),
        ));
    }
    if trimmed
        .bytes()
        .any(|b| b <= 0x20 || b >= 0x7f || b == b'\\' || b == b'?' || b == b'#')
    {
        return Err(ScrupleError::InvalidArgument(
            "gateway URL contains disallowed characters, query, or fragment".into(),
        ));
    }

    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| ScrupleError::InvalidArgument("gateway URL missing scheme".into()))?;
    let scheme_lower = scheme.to_ascii_lowercase();
    if scheme_lower != "https" && scheme_lower != "http" {
        return Err(ScrupleError::InvalidArgument(format!(
            "unsupported gateway URL scheme '{scheme_lower}'"
        )));
    }

    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(ScrupleError::InvalidArgument(
            "gateway URL missing host".into(),
        ));
    }
    if authority.contains('@') {
        return Err(ScrupleError::InvalidArgument(
            "gateway URL must not contain userinfo credentials".into(),
        ));
    }

    // Parse host + optional port (supporting bracketed IPv6 literals).
    let (raw_host, port_opt): (&str, Option<u16>) = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']').ok_or_else(|| {
            ScrupleError::InvalidArgument("unclosed IPv6 literal in gateway URL".into())
        })?;
        let ipv6_str = &after_open[..close];
        let trailing = &after_open[close + 1..];
        let port = if trailing.is_empty() {
            None
        } else if let Some(p) = trailing.strip_prefix(':') {
            let parsed = p
                .parse::<u16>()
                .map_err(|_| ScrupleError::InvalidArgument("invalid port in gateway URL".into()))?;
            if parsed == 0 {
                return Err(ScrupleError::InvalidArgument("port 0 is not allowed".into()));
            }
            Some(parsed)
        } else {
            return Err(ScrupleError::InvalidArgument(
                "malformed IPv6 authority in gateway URL".into(),
            ));
        };
        (ipv6_str, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err(ScrupleError::InvalidArgument(
                "unbracketed IPv6 address in gateway URL".into(),
            ));
        }
        let parsed = p
            .parse::<u16>()
            .map_err(|_| ScrupleError::InvalidArgument("invalid port in gateway URL".into()))?;
        if parsed == 0 {
            return Err(ScrupleError::InvalidArgument("port 0 is not allowed".into()));
        }
        (h, Some(parsed))
    } else {
        (authority, None)
    };

    let host_lower = raw_host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower.is_empty() {
        return Err(ScrupleError::InvalidArgument("empty gateway host".into()));
    }

    let is_onion = host_lower.ends_with(".onion") && host_lower.len() > ".onion".len();
    let is_loopback_name = host_lower == "localhost" || host_lower.ends_with(".localhost");

    // Check IP literal (IPv4 or IPv6) vs domain name.
    let canonical_host = if let Ok(v6) = host_lower.parse::<Ipv6Addr>() {
        if v6.is_loopback() {
            if !policy.allow_loopback_http {
                return Err(ScrupleError::InvalidArgument(
                    "loopback gateway IPv6 address is not permitted on mainnet".into(),
                ));
            }
        } else if is_non_public_ipv6(v6) {
            return Err(ScrupleError::InvalidArgument(
                "non-public IPv6 gateway host rejected (SSRF protection)".into(),
            ));
        }
        format!("[{v6}]")
    } else if let Ok(v4) = host_lower.parse::<Ipv4Addr>() {
        if v4.is_loopback() {
            if !policy.allow_loopback_http {
                return Err(ScrupleError::InvalidArgument(
                    "loopback gateway IPv4 address is not permitted on mainnet".into(),
                ));
            }
        } else if is_non_public_ipv4(v4) {
            return Err(ScrupleError::InvalidArgument(
                "non-public IPv4 gateway host rejected (SSRF protection)".into(),
            ));
        }
        v4.to_string()
    } else {
        // Domain name checks.
        if !host_lower
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
            || host_lower.contains("..")
            || host_lower.starts_with('-')
            || host_lower.ends_with('-')
        {
            return Err(ScrupleError::InvalidArgument(
                "invalid hostname characters in gateway URL".into(),
            ));
        }
        if is_loopback_name {
            if !policy.allow_loopback_http {
                return Err(ScrupleError::InvalidArgument(
                    "localhost gateway is not permitted on mainnet".into(),
                ));
            }
        } else {
            if !host_lower.contains('.') {
                return Err(ScrupleError::InvalidArgument(
                    "single-label gateway hostname rejected".into(),
                ));
            }
            if host_lower.ends_with(".local")
                || host_lower.ends_with(".internal")
                || host_lower.ends_with(".home.arpa")
                || host_lower.ends_with(".lan")
                || host_lower.ends_with(".corp")
            {
                return Err(ScrupleError::InvalidArgument(
                    "private/internal domain gateway host rejected (SSRF protection)".into(),
                ));
            }
        }
        host_lower.clone()
    };

    // Enforce scheme rules.
    if scheme_lower == "http" {
        let allowed_onion = is_onion && policy.allow_onion_http;
        let allowed_loopback = policy.allow_loopback_http
            && (is_loopback_name
                || host_lower.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
                || host_lower.parse::<Ipv6Addr>().is_ok_and(|ip| ip.is_loopback()));
        if !allowed_onion && !allowed_loopback {
            return Err(ScrupleError::InvalidArgument(
                "gateway URL must use https:// (or http://*.onion when Tor proxy is active)"
                    .into(),
            ));
        }
    }

    // Canonicalize path: reject dot-segments and percent-encoded traversal, strip trailing slash.
    let canonical_path = canonicalize_path(raw_path)?;

    // Strip default port (443 for https, 80 for http) for RFC 3986 alias deduplication.
    let default_port = if scheme_lower == "https" { 443 } else { 80 };
    let port_suffix = match port_opt {
        Some(p) if p != default_port => format!(":{p}"),
        _ => String::new(),
    };

    Ok(format!("{scheme_lower}://{canonical_host}{port_suffix}{canonical_path}"))
}

fn canonicalize_path(raw_path: &str) -> ScrupleResult<String> {
    if raw_path.is_empty() || raw_path == "/" {
        return Ok(String::new());
    }
    let bytes = raw_path.as_bytes();
    let mut i = 0usize;
    let mut normalized = String::with_capacity(raw_path.len());
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return Err(ScrupleError::InvalidArgument(
                    "malformed percent-encoding in gateway URL path".into(),
                ));
            }
            let hi = (bytes[i + 1] as char).to_digit(16).unwrap_or(0);
            let lo = (bytes[i + 2] as char).to_digit(16).unwrap_or(0);
            let val = ((hi << 4) | lo) as u8;
            // Decode RFC 3986 unreserved characters; reject encoded slashes/dots/nulls.
            if val == b'/' || val == b'\\' || val == 0 {
                return Err(ScrupleError::InvalidArgument(
                    "encoded path separator rejected in gateway URL".into(),
                ));
            }
            if val.is_ascii_alphanumeric() || matches!(val, b'-' | b'.' | b'_' | b'~') {
                normalized.push(val as char);
            } else {
                normalized.push('%');
                normalized.push((bytes[i + 1] as char).to_ascii_uppercase());
                normalized.push((bytes[i + 2] as char).to_ascii_uppercase());
            }
            i += 3;
        } else {
            normalized.push(bytes[i] as char);
            i += 1;
        }
    }

    let mut clean_segments = Vec::new();
    for seg in normalized.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return Err(ScrupleError::InvalidArgument(
                "dot-segment path traversal rejected in gateway URL".into(),
            ));
        }
        clean_segments.push(seg);
    }
    if clean_segments.is_empty() {
        Ok(String::new())
    } else {
        Ok(format!("/{}", clean_segments.join("/")))
    }
}

/// Convenience wrapper for canonicalizing trusted/configured guardian URLs.
/// Permits loopback only in test builds or when `allow_loopback` is true.
pub fn canonicalize_guardian_url(raw: &str, allow_onion_http: bool, allow_loopback: bool) -> Option<String> {
    validate_untrusted_gateway_url(
        raw,
        GatewayUrlPolicy {
            allow_onion_http,
            allow_loopback_http: allow_loopback,
        },
    )
    .ok()
}

/// Extract the clean display host (e.g. `"scruple.grownostr.org"`) from a gateway URL.
pub fn clean_host_label(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_rfc3986_aliases_and_strips_default_ports() {
        let p = GatewayUrlPolicy::strict_mainnet(false);
        assert_eq!(
            validate_untrusted_gateway_url("HTTPS://SCRUPLE.GrowNostr.org:443/", p).unwrap(),
            "https://scruple.grownostr.org"
        );
        assert_eq!(
            validate_untrusted_gateway_url("https://mint.example.com:8443/v1%2Dgw/", p).unwrap(),
            "https://mint.example.com:8443/v1-gw"
        );
    }

    #[test]
    fn rejects_ssrf_and_malformed_gateway_urls() {
        let p = GatewayUrlPolicy::strict_mainnet(false);
        for bad in [
            "http://scruple.grownostr.org",
            "https://127.0.0.1",
            "https://localhost:8080",
            "https://10.0.0.1",
            "https://192.168.1.5",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1",
            "https://[::1]",
            "https://[fc00::1]",
            "https://[::ffff:127.0.0.1]",
            "https://user:pass@scruple.grownostr.org",
            "https://scruple.grownostr.org?foo=bar",
            "https://scruple.grownostr.org/a/../b",
            "https://mint.local",
            "https://intranet",
            "http://example1234567890.onion",
        ] {
            assert!(
                validate_untrusted_gateway_url(bad, p).is_err(),
                "expected SSRF/malformed URL to fail: {bad}"
            );
        }

        // .onion HTTP permitted strictly when allow_onion_http is enabled.
        let p_tor = GatewayUrlPolicy::strict_mainnet(true);
        assert_eq!(
            validate_untrusted_gateway_url("http://example1234567890.onion:80/", p_tor).unwrap(),
            "http://example1234567890.onion"
        );
    }

    #[test]
    fn url_blocks_ipv6_nat64_6to4_and_teredo_ssrf() {
        let p = GatewayUrlPolicy::strict_mainnet(false);
        for bad in [
            "https://[64:ff9b::127.0.0.1]",
            "https://[64:ff9b::169.254.169.254]",
            "https://[64:ff9b:1::10.0.0.1]",
            "https://[2002:7f00:0001::1]",
            "https://[2002:a9fe:a9fe::1]",
            "https://[2002:0a00:0001::1]",
            "https://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]",
        ] {
            assert!(
                validate_untrusted_gateway_url(bad, p).is_err(),
                "expected IPv6 SSRF URL {bad} to be rejected"
            );
        }
        assert!(validate_untrusted_gateway_url("https://[2606:4700:4700::1111]", p).is_ok());
    }
}
