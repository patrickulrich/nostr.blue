//! Validation utilities for common validation patterns across the codebase.
use std::sync::LazyLock;
use regex::Regex;
use url::Url;
/// Check if a string is a valid HTTP or HTTPS URL.
///
/// Uses the `url` crate for proper URL parsing and validates that the scheme
/// is either `http` or `https`. This prevents injection of other URL schemes
/// like `javascript:`, `data:`, or `file:`.
///
/// # Arguments
/// * `url_str` - The URL string to validate
///
/// # Returns
/// * `true` if the URL is valid and uses http/https scheme
/// * `false` otherwise
///
/// # Examples
/// ```
/// use nostrblue_protocol::validation::is_valid_http_url;
/// assert!(is_valid_http_url("https://example.com"));
/// assert!(is_valid_http_url("http://localhost:3000/path"));
/// assert!(!is_valid_http_url("javascript:alert(1)"));
/// assert!(!is_valid_http_url("not a url"));
/// ```
pub fn is_valid_http_url(url_str: &str) -> bool {
    parse_http_url(url_str).is_some()
}
/// Returns `true` iff `s` contains no ASCII control characters (C0 `0x00..=0x1F`
/// including `\t`/`\r`/`\n`, and DEL `0x7F`) and begins with an explicit
/// case-insensitive `http://` or `https://` scheme separator (`://`).
///
/// Enforcing this BEFORE `url::Url::parse` blocks WHATWG quirks that silently
/// strip embedded `\t`/`\r`/`\n` bytes or parse single-slash `https:/foo`
/// (which browsers resolve as same-origin relative URLs).
fn has_explicit_http_scheme_without_controls(s: &str) -> bool {
    if s.bytes().any(|b| b.is_ascii_control()) {
        return false;
    }
    s.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        || s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
}

/// Parse a string as an HTTP/HTTPS URL.
///
/// Returns `Some(Url)` if the string has an explicit `http://` or `https://`
/// scheme prefix, contains no ASCII control characters, and parses as a valid
/// HTTP(S) URL; `None` otherwise.
///
/// # Arguments
/// * `url_str` - The URL string to parse
///
/// # Returns
/// * `Some(Url)` - Valid parsed URL with http/https scheme
/// * `None` - Invalid URL or non-http/https scheme
pub fn parse_http_url(url_str: &str) -> Option<Url> {
    if !has_explicit_http_scheme_without_controls(url_str) {
        return None;
    }
    Url::parse(url_str)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
}
/// A remote-supplied URL may only become a link when it is an absolute
/// `http://` or `https://` URL with no embedded control characters. Returns
/// the canonicalized `parsed.as_str()` href to render, or `None` when the
/// value must not become a link (`javascript:`, `data:`, `vbscript:`, relative
/// paths, single-slash `https:/...`, embedded `\t`/`\r`/`\n`, malformed values).
/// Every anchor built from the result must carry `target: "_blank"` and
/// `rel: "noopener noreferrer"`.
///
/// # Examples
/// ```
/// use nostrblue_protocol::validation::safe_external_href;
/// let href = safe_external_href("https://example.com/a?b=1");
/// assert_eq!(href.as_deref(), Some("https://example.com/a?b=1"));
/// assert_eq!(safe_external_href("javascript:alert(1)"), None);
/// assert_eq!(safe_external_href("/relative"), None);
/// assert_eq!(safe_external_href("https:/settings"), None);
/// ```
pub fn safe_external_href(url: &str) -> Option<String> {
    if url.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = parse_http_url(trimmed)?;
    match parsed.host_str() {
        Some(host) if !host.is_empty() => Some(parsed.as_str().to_string()),
        _ => None,
    }
}

/// Sanitize and validate a Lightning invoice for safe embedding in HTML/JS.
///
/// Lightning invoices (BOLT11) should only contain bech32 characters:
/// alphanumeric (excluding 1, b, i, o) but in practice invoices use
/// a broader alphanumeric set. This function ensures the invoice is safe
/// to embed in JavaScript strings to prevent XSS attacks.
///
/// # Arguments
/// * `invoice` - The Lightning invoice string to validate
///
/// # Returns
/// * `Some(String)` - Sanitized invoice (uppercase) if valid
/// * `None` - If invoice contains invalid characters or format
///
/// # Examples
/// ```ignore
/// // Valid invoice
/// assert!(sanitize_lightning_invoice("lnbc100...").is_some());
///
/// // XSS attempt rejected
/// assert!(sanitize_lightning_invoice("lnbc'; alert('xss')").is_none());
/// ```
pub fn sanitize_lightning_invoice(invoice: &str) -> Option<String> {
    let lower = invoice.to_lowercase();
    if !lower.starts_with("lnbc")
        && !lower.starts_with("lntb")
        && !lower.starts_with("lnbcrt")
        && !lower.starts_with("lnsb")
    {
        return None;
    }
    let valid = invoice.chars().all(|c| c.is_ascii_alphanumeric());
    if !valid {
        return None;
    }
    if invoice.len() < 50 {
        return None;
    }
    Some(invoice.to_uppercase())
}

pub fn validate_blossom_server_url(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("URL cannot be empty".to_string());
    }
    let url_str = if !trimmed.starts_with("https://") {
        if trimmed.starts_with("http://") {
            return Err("Blossom servers must use HTTPS".to_string());
        }
        format!("https://{}", trimmed)
    } else {
        trimmed.to_string()
    };
    let url = url::Url::parse(&url_str).map_err(|e| format!("Invalid URL: {}", e))?;
    if url.scheme() != "https" {
        return Err("Blossom servers must use HTTPS".to_string());
    }
    if url_str.matches("://").count() > 1 {
        return Err("URL must not contain multiple scheme separators".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL must not contain embedded credentials".to_string());
    }
    if url.path() != "/" {
        return Err("Blossom server URLs should not include a path component. Remove the path and try again.".to_string());
    }
    let host = url.host_str().ok_or("URL must have a host")?;
    if host.is_empty() {
        return Err("URL must have a host".to_string());
    }
    if !is_public_host(&url) {
        return Err("Private/local addresses not allowed".to_string());
    }
    let mut normalized = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        normalized.push_str(&format!(":{}", port));
    }
    Ok(normalized)
}

/// Whether a media URL may be loaded: `https` only, no embedded
/// credentials, and a public host. The reader rule for story media, so a
/// story can never point the client at the user's own network.
pub fn is_public_media_url(input: &str) -> bool {
    if !has_explicit_http_scheme_without_controls(input) {
        return false;
    }
    let Ok(url) = url::Url::parse(input) else {
        return false;
    };
    if url.scheme() != "https" {
        return false;
    }
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    is_public_host(&url)
}

/// The canonical host rules behind [`validate_blossom_server_url`],
/// [`is_public_media_url`], `relay::is_public_relay_url` and
/// the outbound-request helpers (LNURL callbacks): rejects loopback,
/// unspecified, private, shared-address (CGNAT), link-local, benchmarking,
/// documentation (TEST-NET), multicast, reserved and broadcast hosts of both
/// families — including IPv4-mapped IPv6 addresses — and the `localhost`,
/// `*.localhost` and `*.local` names.
///
/// This is the union of the two blocklists that used to live here and in
/// `utils::relay.rs`: each had ranges the other lacked (the relay list had no
/// IPv4-mapped IPv6 rule; this one had no TEST-NET, benchmarking, multicast or
/// `.local` rule), so a URL could pass one check and fail the other. A single
/// trailing dot is ignored for the name rules (`localhost.` names the same
/// host as `localhost`). Hostnames are checked by their literal prefix;
/// numeric hosts by address.
///
/// Crate-visible so outbound-request helpers can apply the same rules to
/// remote-controlled URLs instead of hand-rolled blocklists.
/// Returns `true` iff `ip` is globally routable (public unicast IPv4 or IPv6),
/// rejecting loopback, unspecified, private, link-local, CGNAT, IETF protocol
/// assignments (`192.0.0.0/24`), benchmarking, documentation, multicast, reserved
/// (`240.0.0.0/4`), IPv4-mapped/IPv4-compatible/IPv4-translated IPv6, NAT64
/// (`64:ff9b::/96` & `64:ff9b:1::/48`), 6to4 (`2002::/16`), and Teredo (`2001::/32`).
pub fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(addr) => is_public_ipv4(&addr),
        std::net::IpAddr::V6(addr) => {
            if let Some(v4) = addr.to_ipv4_mapped() {
                return is_public_ipv4(&v4);
            }
            #[allow(deprecated)]
            if let Some(v4) = addr.to_ipv4() {
                let _ = v4;
                // Deprecated IPv4-compatible (::/96) is never globally routable.
                return false;
            }
            is_public_ipv6(&addr)
        }
    }
}

/// Negation of [`is_public_ip`] for convenience with SSRF resolvers expecting an
/// `is_non_public` predicate.
pub fn is_non_public_ip(ip: std::net::IpAddr) -> bool {
    !is_public_ip(ip)
}

pub fn is_public_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => is_public_hostname(domain),
        Some(url::Host::Ipv4(addr)) => is_public_ipv4(&addr),
        Some(url::Host::Ipv6(addr)) => is_public_ip(std::net::IpAddr::V6(addr)),
        None => false,
    }
}

/// Loopback by name or by address of either family (IPv4-mapped included).
/// The one classification the "plain http is fine locally" rules need, so
/// they do not hand-roll a host list.
///
/// Gated with its only caller (the Cashu mint modal): the `playstore`
/// feature set compiles neither.
#[cfg(feature = "cashu")]
pub fn is_loopback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(domain)) => {
            domain.strip_suffix('.').unwrap_or(domain).eq_ignore_ascii_case("localhost")
        }
        Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
        Some(url::Host::Ipv6(addr)) => {
            addr.is_loopback() || addr.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        None => false,
    }
}

/// Validate a remote outbound HTTP(S) URL against SSRF and scheme downgrade:
/// - Must parse cleanly as an absolute URL with no embedded userinfo.
/// - Clearnet hosts MUST use `https://`.
/// - `.onion` hosts may use `http://` ONLY when `allow_onion_http` is `true`
///   (i.e. when a native Tor/SOCKS5 proxy is configured).
/// - Host MUST satisfy [`is_public_host`].
pub fn validate_public_outbound_url(raw: &str, allow_onion_http: bool) -> Result<url::Url, String> {
    if raw.bytes().any(|b| b.is_ascii_control()) {
        return Err("URL must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if !has_explicit_http_scheme_without_controls(trimmed) {
        return Err("URL must start with http:// or https://".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Embedded credentials in URL are not allowed".to_string());
    }
    let is_onion = parsed
        .host_str()
        .is_some_and(|h| h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase().ends_with(".onion"));
    match parsed.scheme() {
        "https" => {}
        "http" if allow_onion_http && is_onion => {}
        "http" if is_onion => {
            return Err("HTTP .onion URLs require an active Tor/SOCKS5 proxy".to_string());
        }
        other => {
            return Err(format!("Unsupported URL scheme '{other}': HTTPS is required"));
        }
    }
    if !is_public_host(&parsed) {
        return Err("Private or local addresses are not allowed".to_string());
    }
    Ok(parsed)
}

fn is_link_local_or_unspecified_v4(addr: std::net::Ipv4Addr) -> bool {
    addr.is_link_local() || addr.is_unspecified() || addr.octets()[0] == 0
}

fn is_link_local_or_unspecified(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(addr)) => is_link_local_or_unspecified_v4(addr),
        Some(url::Host::Ipv6(addr)) => {
            if let Some(v4) = addr.to_ipv4_mapped() {
                return is_link_local_or_unspecified_v4(v4);
            }
            #[allow(deprecated)]
            if let Some(v4) = addr.to_ipv4() {
                return is_link_local_or_unspecified_v4(v4);
            }
            let s = addr.segments();
            let is_link_local = (s[0] & 0xffc0) == 0xfe80;
            let is_nat64 = (s[0] == 0x0064
                && s[1] == 0xff9b
                && s[2] == 0
                && s[3] == 0
                && s[4] == 0
                && s[5] == 0)
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001);
            let is_ipv4_translated =
                s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0xffff && s[5] == 0;
            let is_6to4 = s[0] == 0x2002;
            let is_teredo = s[0] == 0x2001 && s[1] == 0x0000;
            if is_nat64 || is_ipv4_translated {
                let embedded = std::net::Ipv4Addr::new(
                    (s[6] >> 8) as u8,
                    s[6] as u8,
                    (s[7] >> 8) as u8,
                    s[7] as u8,
                );
                if is_link_local_or_unspecified_v4(embedded) {
                    return true;
                }
            }
            if is_6to4 {
                let embedded = std::net::Ipv4Addr::new(
                    (s[1] >> 8) as u8,
                    s[1] as u8,
                    (s[2] >> 8) as u8,
                    s[2] as u8,
                );
                if is_link_local_or_unspecified_v4(embedded) {
                    return true;
                }
            }
            addr.is_unspecified() || is_link_local || is_teredo || is_nat64 || is_6to4 || is_ipv4_translated
        }
        Some(url::Host::Domain(_)) => false,
        None => true,
    }
}

/// Validate an **explicitly user-configured** self-hosted HTTP(S) endpoint
/// (e.g., a LAN/localhost LibreWXR radar server):
/// - Must parse cleanly as an absolute URL with a host and no embedded userinfo.
/// - Rejects cloud metadata / link-local (`169.254.0.0/16`, `fe80::/10`) and
///   unspecified (`0.0.0.0`, `::`) addresses.
/// - Public clearnet hosts still MUST use `https://` (or `http://*.onion` when
///   `allow_onion_http` is `true`).
/// - User-configured RFC 1918 LAN, IPv6 ULA, loopback, and `.local` hosts may
///   use `http://` or `https://`.
pub fn validate_user_configured_http_url(
    raw: &str,
    allow_onion_http: bool,
) -> Result<url::Url, String> {
    if raw.bytes().any(|b| b.is_ascii_control()) {
        return Err("URL must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if !has_explicit_http_scheme_without_controls(trimmed) {
        return Err("URL must start with http:// or https://".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Embedded credentials in URL are not allowed".to_string());
    }
    if parsed.host().is_none() {
        return Err("URL must include a host".to_string());
    }
    if is_link_local_or_unspecified(&parsed) {
        return Err("Link-local and unspecified addresses are not allowed".to_string());
    }
    if is_public_host(&parsed) {
        return validate_public_outbound_url(raw, allow_onion_http);
    }
    match parsed.scheme() {
        "https" | "http" => Ok(parsed),
        other => Err(format!(
            "Unsupported URL scheme '{other}': expected http or https"
        )),
    }
}

/// Validate a remote media/feed download URL (podcast RSS feeds, chapters,
/// transcripts, media enclosures) against SSRF and embedded credentials while
/// permitting legitimate public clearnet `http://` podcast feeds & enclosures.
///
/// - Must parse cleanly as an absolute URL with no embedded userinfo.
/// - Scheme must be `https` or `http` (`http://*.onion` requires `allow_onion_http`).
/// - Host MUST satisfy [`is_public_host`] (blocks loopback, link-local/metadata,
///   RFC 1918, CGNAT, IPv6 ULA/link-local/loopback, IPv4-mapped IPv6, `.local`,
///   `.localhost`, `.internal`, `.lan`).
pub fn validate_public_media_download_url(
    raw: &str,
    allow_onion_http: bool,
) -> Result<url::Url, String> {
    if raw.bytes().any(|b| b.is_ascii_control()) {
        return Err("URL must not contain control characters".to_string());
    }
    let trimmed = raw.trim();
    if !has_explicit_http_scheme_without_controls(trimmed) {
        return Err("URL must start with http:// or https://".to_string());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Embedded credentials in URL are not allowed".to_string());
    }
    let is_onion = parsed
        .host_str()
        .is_some_and(|h| h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase().ends_with(".onion"));
    match parsed.scheme() {
        "https" => {}
        "http" if is_onion && !allow_onion_http => {
            return Err("HTTP .onion URLs require an active Tor/SOCKS5 proxy".to_string());
        }
        "http" => {}
        other => {
            return Err(format!("Unsupported URL scheme '{other}': expected http or https"));
        }
    }
    if !is_public_host(&parsed) {
        return Err("Private or local addresses are not allowed".to_string());
    }
    Ok(parsed)
}

/// Validate a bare public hostname (such as the domain part of a NIP-05
/// identifier or Lightning Address) before interpolating it into an HTTPS URL.
///
/// Rejects path/query/userinfo/port injection characters, control/whitespace
/// bytes, IP literals, single-label intranet hosts, and private/local names.
pub fn validate_public_domain(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err("Invalid domain length".to_string());
    }
    if trimmed.bytes().any(|b| {
        b <= 0x20
            || matches!(
                b,
                b'/' | b'\\' | b'@' | b'?' | b'#' | b':' | b'[' | b']' | b'%' | b'<' | b'>'
            )
    }) {
        return Err("Domain contains disallowed characters".to_string());
    }
    let probe = format!("https://{trimmed}/");
    let parsed = url::Url::parse(&probe).map_err(|_| "Invalid domain name".to_string())?;
    let host = match parsed.host() {
        Some(url::Host::Domain(d)) => d.to_ascii_lowercase(),
        _ => return Err("Domain must be a public hostname, not an IP literal".to_string()),
    };
    if !is_public_hostname(&host) {
        return Err("Private or local domain is not allowed".to_string());
    }
    Ok(host)
}

/// The name rules of both former blocklists. Numeric-looking hosts reach
/// [`is_public_ipv4`] instead: the URL parser has already turned every
/// dotted, abbreviated or hexadecimal IPv4 form into an address.
pub fn is_public_hostname(domain: &str) -> bool {
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty() || !domain.contains('.') || domain.split('.').any(|l| l.is_empty()) {
        return false;
    }
    !(domain == "localhost"
        || domain == "0.0.0.0"
        || domain.ends_with(".localhost")
        || domain.ends_with(".local")
        || domain.ends_with(".localdomain")
        || domain.ends_with(".internal")
        || domain.ends_with(".home.arpa")
        || domain.ends_with(".lan")
        || domain.starts_with("127.")
        || domain.starts_with("10.")
        || domain.starts_with("192.168.")
        || domain.starts_with("169.254."))
}

/// Public unicast IPv4: everything except "this network" (0.0.0.0/8), loopback,
/// RFC 1918 private, link-local, shared (100.64.0.0/10), IETF protocol
/// assignments (192.0.0.0/24), benchmarking (198.18.0.0/15), documentation
/// (TEST-NET) ranges, and the reserved/multicast/broadcast block (224.0.0.0+).
fn is_public_ipv4(addr: &std::net::Ipv4Addr) -> bool {
    if addr.is_unspecified()
        || addr.is_loopback()
        || addr.is_private()
        || addr.is_link_local()
        || addr.is_documentation()
    {
        return false;
    }
    let o = addr.octets();
    !(o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        || o[0] >= 224)
}

/// Public unicast IPv6: rejects loopback, unspecified, unique-local (fc00::/7),
/// link-local (fe80::/10), deprecated site-local (fec0::/10), multicast
/// (ff00::/8), documentation (2001:db8::/32), benchmarking (2001:2::/48),
/// discard-only (100::/64), Teredo (2001::/32), 6to4 (2002::/16), NAT64
/// (64:ff9b::/96 and 64:ff9b:1::/48), IPv4-translated (::ffff:0:0:0/96), and
/// deprecated IPv4-compatible (::/96) ranges.
/// IPv4-mapped addresses (::ffff:0:0/96) are classified by their embedded IPv4
/// address in [`is_public_host`].
fn is_public_ipv6(addr: &std::net::Ipv6Addr) -> bool {
    if addr.is_loopback() || addr.is_unspecified() {
        return false;
    }
    let s = addr.segments();
    let is_ula = (s[0] & 0xfe00) == 0xfc00;
    let is_link_local = (s[0] & 0xffc0) == 0xfe80;
    let is_site_local = (s[0] & 0xffc0) == 0xfec0;
    let is_multicast = (s[0] & 0xff00) == 0xff00;
    let is_documentation = s[0] == 0x2001 && s[1] == 0x0db8;
    let is_benchmarking = s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0x0000;
    let is_teredo = s[0] == 0x2001 && s[1] == 0x0000;
    let is_6to4 = s[0] == 0x2002;
    let is_discard = s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0;
    let is_nat64_well_known =
        s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0;
    let is_nat64_local = s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001;
    let is_ipv4_translated =
        s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0xffff && s[5] == 0;
    let is_ipv4_compatible =
        s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0;

    !(is_ula
        || is_link_local
        || is_site_local
        || is_multicast
        || is_documentation
        || is_benchmarking
        || is_teredo
        || is_6to4
        || is_discard
        || is_nat64_well_known
        || is_nat64_local
        || is_ipv4_translated
        || is_ipv4_compatible)
}

static CSS_DIMENSION_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^-?[0-9]*\.?[0-9]+(px|%|vh|vw|em|rem|pt|vmin|vmax)?$")
        .expect("Failed to compile CSS dimension regex")
});
/// Validate a URL for safe embedding in CSS `url()` context.
///
/// This function checks that:
/// 1. The URL is a valid HTTP/HTTPS URL (prevents javascript: etc.)
/// 2. The URL doesn't contain characters that could break out of CSS context
///
/// Use this when embedding user-provided URLs in inline styles.
///
/// # Arguments
/// * `url` - The URL string to validate
///
/// # Returns
/// * `Some(&str)` - The original URL if safe for CSS embedding
/// * `None` - If URL is invalid or contains dangerous characters
///
/// # Examples
/// ```
/// use nostrblue_protocol::validation::css_safe_url;
/// assert!(css_safe_url("https://example.com/image.jpg").is_some());
/// assert!(css_safe_url("'); background: url(javascript:").is_none());
/// ```
pub fn css_safe_url(url: &str) -> Option<&str> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let parsed = parse_http_url(url)?;
    if parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    if url.contains(['\'', '"', ')', '(', '\\']) {
        return None;
    }
    Some(url)
}
/// Validates a CSS dimension value to prevent CSS injection attacks.
///
/// Accepts numeric values with allowed units: px, %, vh, vw, em, rem, pt.
/// Also accepts pure numeric values (treated as pixels).
///
/// # Arguments
/// * `dimension` - The dimension string to validate
///
/// # Returns
/// * `Some(&str)` - The validated dimension if safe
/// * `None` - If the dimension contains potentially dangerous content
///
/// # Examples
/// ```
/// use nostrblue_protocol::validation::validate_css_dimension;
/// assert!(validate_css_dimension("400px").is_some());
/// assert!(validate_css_dimension("100%").is_some());
/// assert!(validate_css_dimension("50vh").is_some());
/// assert!(validate_css_dimension("expression(alert())").is_none());
/// assert!(validate_css_dimension("100px; background: red").is_none());
/// ```
pub fn validate_css_dimension(dimension: &str) -> Option<&str> {
    let trimmed = dimension.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains([';', '{', '}', '(', ')', '\'', '"', '\\', '<', '>']) {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if lower.contains("expression") || lower.contains("javascript") || lower.contains("url") {
        return None;
    }
    if CSS_DIMENSION_PATTERN.is_match(trimmed) {
        Some(trimmed)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_urls_require_https_and_a_public_host() {
        assert!(is_public_media_url("https://cdn.example/abc.jpg"));
        assert!(is_public_media_url("https://cdn.example:8443/abc?x=1"));
        assert!(is_public_media_url("https://[2606:4700::6810:84e5]/abc.jpg"));
        assert!(is_public_media_url("https://93.184.216.34/abc.jpg"));

        // Scheme.
        assert!(!is_public_media_url("http://cdn.example/abc.jpg"));
        assert!(!is_public_media_url("ws://cdn.example/abc.jpg"));
        // Credentials.
        assert!(!is_public_media_url("https://user:pw@cdn.example/abc.jpg"));
        // Garbage.
        assert!(!is_public_media_url("not a url"));
        assert!(!is_public_media_url(""));
    }

    #[test]
    fn media_urls_reject_loopback_unspecified_private_shared_and_link_local_hosts() {
        let rejected = [
            "https://localhost/abc.jpg",
            "https://LOCALHOST/abc.jpg",
            "https://127.0.0.1/abc.jpg",
            "https://127.8.8.8/abc.jpg",
            "https://[::1]/abc.jpg",
            "https://0.0.0.0/abc.jpg",
            "https://[::]/abc.jpg",
            "https://10.1.2.3/abc.jpg",
            "https://172.16.0.1/abc.jpg",
            "https://172.31.255.255/abc.jpg",
            "https://192.168.1.1/abc.jpg",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/abc.jpg",
            "https://0.1.2.3/abc.jpg",
            "https://[64:ff9b::127.0.0.1]/abc.jpg",
            "https://[64:ff9b:1::10.0.0.1]/abc.jpg",
            "https://[2002:7f00:0001::1]/abc.jpg",
            "https://[2001:0::1]/abc.jpg",
            "https://[fec0::1]/abc.jpg",
            "https://[2001:db8::1]/abc.jpg",
            "https://[2001:2::1]/abc.jpg",
            "https://[::ffff:0:127.0.0.1]/abc.jpg",
            "https://[::127.0.0.1]/abc.jpg",
            "https://100.127.255.254/abc.jpg",
            "https://[fe80::1]/abc.jpg",
            "https://[fc00::1]/abc.jpg",
            "https://[fd12:3456:789a::1]/abc.jpg",
            // IPv4-mapped IPv6 forms of the above.
            "https://[::ffff:127.0.0.1]/abc.jpg",
            "https://[::ffff:10.0.0.1]/abc.jpg",
            "https://[::ffff:192.168.0.1]/abc.jpg",
            "https://[::ffff:169.254.1.1]/abc.jpg",
            "https://[::ffff:100.64.1.1]/abc.jpg",
            "https://[::ffff:0.0.0.0]/abc.jpg",
        ];
        for url in rejected {
            assert!(!is_public_media_url(url), "{url} must be rejected");
        }
        // Just outside each private range is public.
        assert!(is_public_media_url("https://172.15.0.1/abc.jpg"));
        assert!(is_public_media_url("https://172.32.0.1/abc.jpg"));
        assert!(is_public_media_url("https://100.63.0.1/abc.jpg"));
        assert!(is_public_media_url("https://100.128.0.1/abc.jpg"));
        assert!(is_public_media_url("https://11.0.0.1/abc.jpg"));
    }

    #[test]
    fn blossom_server_validation_keeps_its_messages_and_gains_the_unspecified_v6_rule() {
        assert_eq!(
            validate_blossom_server_url("https://media.example.com"),
            Ok("https://media.example.com".to_string())
        );
        assert_eq!(
            validate_blossom_server_url("http://media.example.com"),
            Err("Blossom servers must use HTTPS".to_string())
        );
        assert_eq!(
            validate_blossom_server_url("https://127.0.0.1"),
            Err("Private/local addresses not allowed".to_string())
        );
        // The rule the previous implementation missed.
        assert_eq!(
            validate_blossom_server_url("https://[::]"),
            Err("Private/local addresses not allowed".to_string())
        );
        assert_eq!(
            validate_blossom_server_url("https://0.0.0.0"),
            Err("Private/local addresses not allowed".to_string())
        );
    }

    #[test]
    fn host_rules_are_the_union_of_both_former_blocklists() {
        let public = |url: &str| url::Url::parse(url).is_ok_and(|u| is_public_host(&u));

        // Ranges only the relay list had: now enforced for media, blossom and
        // callback URLs too.
        for url in [
            "https://192.0.2.1",
            "https://198.51.100.1",
            "https://203.0.113.1",
            "https://198.18.0.1",
            "https://198.19.255.255",
            "https://224.0.0.1",
            "https://240.0.0.1",
            "https://255.255.255.255",
            "https://[ff02::1]",
            "https://db.localhost",
            "https://printer.local",
            "https://localhost.",
        ] {
            assert!(!public(url), "{url} must be rejected");
            assert!(!is_public_media_url(url), "{url} must be rejected as a media URL");
        }

        // The rule only this file had: now enforced for relay URLs too, over
        // the full IPv4 list.
        for url in [
            "https://[::ffff:127.0.0.1]",
            "https://[::ffff:10.0.0.1]",
            "https://[::ffff:192.0.2.1]",
            "https://[::ffff:198.18.0.1]",
            "https://[::ffff:224.0.0.1]",
        ] {
            assert!(!public(url), "{url} must be rejected");
        }

        // Still public: ordinary names and addresses, and a public IPv4
        // address in mapped form.
        for url in [
            "https://example.com",
            "https://example.com.",
            "https://93.184.216.34",
            "https://[2606:4700::6810:84e5]",
            "https://[::ffff:93.184.216.34]",
            "https://198.20.0.1",
            "https://100.128.0.1",
        ] {
            assert!(public(url), "{url} must be public");
        }
        // A URL without a host, or unparseable, is not public.
        assert!(!public("mailto:someone@example.com"));
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn loopback_host_covers_both_address_families_and_mapped_forms() {
        let loopback = |url: &str| url::Url::parse(url).is_ok_and(|u| is_loopback_host(&u));
        for url in [
            "http://localhost:11434",
            "http://LOCALHOST.:11434",
            "http://127.0.0.1:3338",
            "http://[::1]:3338",
            "http://[::ffff:127.0.0.1]:3338",
        ] {
            assert!(loopback(url), "{url} is loopback");
        }
        for url in [
            "http://10.0.0.1:3338",
            "http://example.com",
            "http://[2606:4700::6810:84e5]",
        ] {
            assert!(!loopback(url), "{url} is not loopback");
        }
    }

    #[test]
    fn safe_external_href_rejects_script_schemes_relative_paths_and_malformed_values() {
        // Script-bearing schemes, in any casing and with leading whitespace
        // or embedded control characters the URL parser strips.
        for rejected in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            " javascript:alert(1)",
            "java\tscript:alert(1)",
            "data:text/html,x",
            "vbscript:x",
            "file:///etc/passwd",
            "blob:https://example.com/id",
        ] {
            assert_eq!(safe_external_href(rejected), None, "{rejected:?} must be rejected");
        }
        // Relative, protocol-relative and host-less values.
        for rejected in [
            "/relative",
            "relative/path",
            "//example.com/x",
            "https://",
            "http://",
            "not a url",
            "",
            "   ",
        ] {
            assert_eq!(safe_external_href(rejected), None, "{rejected:?} must be rejected");
        }
    }

    #[test]
    fn safe_external_href_returns_canonicalized_absolute_http_urls() {
        assert_eq!(
            safe_external_href("https://example.com/a?b=1"),
            Some("https://example.com/a?b=1".to_string())
        );
        assert_eq!(
            safe_external_href("http://example.com"),
            Some("http://example.com/".to_string())
        );
        assert_eq!(
            safe_external_href("  https://example.com  "),
            Some("https://example.com/".to_string())
        );
        // W2-P1-22: Single-slash relative URLs and embedded C0/CR/LF/TAB controls must be rejected.
        for bad in [
            "https:/settings",
            "https:/example.com/path",
            "http:/example.com",
            "https:\\example.com",
            "https:example.com",
            "ht\ttps://example.com",
            "https://example.com\r\n/a",
            "https://example\n.com/a",
            "https://example.com/a\x00b",
            "\thttps://example.com/a",
            "https://example.com/a\n",
        ] {
            assert_eq!(safe_external_href(bad), None, "{bad:?} must be rejected");
            assert_eq!(css_safe_url(bad), None, "css_safe_url({bad:?}) must be rejected");
        }
        assert_eq!(
            css_safe_url("https://example.com/image.jpg"),
            Some("https://example.com/image.jpg")
        );
        assert_eq!(css_safe_url(" https://example.com/image.jpg "), None);
        assert_eq!(css_safe_url("https://example.com/a b.jpg"), None);
    }

    #[test]
    fn public_domain_and_outbound_url_block_ssrf_and_injection() {
        assert_eq!(validate_public_domain("example.com"), Ok("example.com".to_string()));
        assert_eq!(validate_public_domain("Example.COM."), Ok("example.com".to_string()));
        for bad in [
            "",
            "localhost",
            "metadata",
            "127.0.0.1",
            "169.254.169.254",
            "[::1]",
            "foo.local",
            "svc.internal",
            "evil.com/path",
            "evil.com:8080",
            "user@evil.com",
            "evil.com?x=1",
            "evil.com#frag",
        ] {
            assert!(validate_public_domain(bad).is_err(), "{bad:?} must be rejected");
        }

        assert!(validate_public_outbound_url("https://example.com/.well-known/nostr.json", false).is_ok());
        assert!(validate_public_outbound_url("http://example.com/cb", false).is_err());
        assert!(validate_public_outbound_url("http://example.com/cb", true).is_err());
        assert!(validate_public_outbound_url("https://user:pass@example.com/cb", false).is_err());
        assert!(validate_public_outbound_url("https://169.254.169.254/latest", false).is_err());
        assert!(validate_public_outbound_url("http://abcdef123456.onion/cb", false).is_err());
        assert!(validate_public_outbound_url("http://abcdef123456.onion/cb", true).is_ok());

        // Public media/RSS download URLs permit clearnet http:// while still blocking SSRF.
        assert!(validate_public_media_download_url("https://feeds.example.com/rss.xml", false).is_ok());
        assert!(validate_public_media_download_url("http://dts.podtrac.com/ep.mp3", false).is_ok());
        assert!(validate_public_media_download_url("http://127.0.0.1/ep.mp3", false).is_err());
        assert!(validate_public_media_download_url("http://169.254.169.254/latest", false).is_err());
        assert!(validate_public_media_download_url("http://10.0.0.1/feed.xml", false).is_err());
        assert!(validate_public_media_download_url("http://[::ffff:127.0.0.1]/a", false).is_err());
        assert!(validate_public_media_download_url("https://user:pass@feeds.example.com/a", false).is_err());
        assert!(validate_public_media_download_url("file:///etc/passwd", false).is_err());
        assert!(validate_public_media_download_url("http://abcdef123456.onion/rss", false).is_err());
        assert!(validate_public_media_download_url("http://abcdef123456.onion/rss", true).is_ok());
    }

    #[test]
    fn public_ip_and_user_configured_url_block_ipv6_transitional_and_special_ranges() {
        for bad_ip in [
            "192.0.0.1",
            "240.0.0.1",
            "0.1.2.3",
            "::169.254.169.254",
            "::127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:0:169.254.169.254",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::10.0.0.1",
            "2002:a9fe:a9fe::1",
            "2001:0000::1",
        ] {
            let ip: std::net::IpAddr = bad_ip.parse().unwrap();
            assert!(is_non_public_ip(ip), "{bad_ip} must be non-public");
        }
        assert!(is_public_ip("93.184.216.34".parse().unwrap()));
        assert!(is_public_ip("2606:4700::6810:84e5".parse().unwrap()));

        // User-configured LAN URLs still reject link-local/metadata via transitional IPv6.
        for bad_user_url in [
            "http://169.254.169.254/latest/meta-data",
            "http://[::169.254.169.254]/",
            "http://[::ffff:169.254.169.254]/",
            "http://[::ffff:0:169.254.169.254]/",
            "http://[64:ff9b::169.254.169.254]/",
            "http://[64:ff9b:1::169.254.169.254]/",
            "http://[2002:a9fe:a9fe::1]/",
            "http://[2001:0000::1]/",
            "http://0.1.2.3/",
        ] {
            assert!(
                validate_user_configured_http_url(bad_user_url, false).is_err(),
                "{bad_user_url} must be rejected"
            );
        }
        // Legitimate RFC 1918 LAN and loopback user-configured endpoints remain allowed.
        assert!(validate_user_configured_http_url("http://192.168.1.50:8080", false).is_ok());
        assert!(validate_user_configured_http_url("http://127.0.0.1:8080", false).is_ok());
    }
}
