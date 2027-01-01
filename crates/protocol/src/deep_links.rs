//! Pure protocol parsers for OS deep links (`nostr:`, `web+nostr:`, verified
//! `https://nostr.blue/...` App Links) and incoming share text/URL payloads.
//!
//! Zero Dioxus or platform dependencies so Android, Web PWA, and Desktop share
//! one audited implementation.

use base64::Engine as _;
use nostr::nips::nip19::{FromBech32, Nip19};
use std::collections::HashMap;
use std::fmt;

/// Prefix marking a URL-safe base64 (no-padding) query parameter payload that
/// bypasses `dioxus-router`'s premature `%26`/`%3D` decoding and unescaped
/// `Route::Display` formatting.
pub const ROUTER_QUERY_B64U_PREFIX: &str = "b64u:";

/// Encode a query parameter value so it survives `dioxus-router` 0.7's
/// pre-split percent-decoding and unescaped `Display` round-trips without
/// truncation.
///
/// Plain safe values (alphanumeric, `-`, `_`, `.`, `:`, `/`, `@`, etc.) stay
/// human-readable and use standard percent-encoding; values containing `&`,
/// `=`, `%`, `#`, `+`, `?`, or control/whitespace characters — or already
/// beginning with `b64u:` — are encoded as `b64u:<base64url-no-pad>`.
pub fn encode_router_query_param(raw: &str) -> String {
    let needs_b64u = raw.starts_with(ROUTER_QUERY_B64U_PREFIX)
        || raw.bytes().any(|b| {
            matches!(b, b'&' | b'=' | b'%' | b'#' | b'+' | b'?' | b'\r' | b'\n')
                || b.is_ascii_control()
        });
    if needs_b64u {
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.as_bytes());
        format!("{ROUTER_QUERY_B64U_PREFIX}{encoded}")
    } else {
        urlencoding::encode(raw).into_owned()
    }
}

/// Encode a query parameter value for placing directly into a typed `Route`
/// struct field (where `dioxus-router`'s `Display` emits the string verbatim
/// without percent-encoding).
pub fn encode_route_field_param(raw: &str) -> String {
    let needs_b64u = raw.starts_with(ROUTER_QUERY_B64U_PREFIX)
        || raw.bytes().any(|b| {
            matches!(
                b,
                b'&' | b'=' | b'%' | b'#' | b'+' | b'?' | b' ' | b'\r' | b'\n'
            ) || b.is_ascii_control()
        });
    if needs_b64u {
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw.as_bytes());
        format!("{ROUTER_QUERY_B64U_PREFIX}{encoded}")
    } else {
        raw.to_string()
    }
}

/// Decode a query parameter previously encoded with [`encode_router_query_param`]
/// or [`encode_route_field_param`], returning non-`b64u:` inputs unchanged.
pub fn decode_router_query_param(raw: &str) -> String {
    if let Some(payload) = raw.strip_prefix(ROUTER_QUERY_B64U_PREFIX)
        && let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload)
        && let Ok(decoded) = String::from_utf8(bytes)
    {
        return decoded;
    }
    raw.to_string()
}

/// Parse a raw HTTP query string (`?a=1&b=2` or `a=1&b=2`) by splitting on `&`
/// FIRST and percent-decoding each key and value independently (treating `+` as
/// space per `application/x-www-form-urlencoded` when decoding query fields, or
/// keeping literal decoded bytes).
pub fn parse_raw_query_string(raw_search: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let trimmed = raw_search.trim().trim_start_matches('?');
    if trimmed.is_empty() {
        return map;
    }
    for pair in trimmed.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = pair.split_once('=').unwrap_or((pair, ""));
        let key = urlencoding::decode(&raw_k.replace('+', " "))
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| raw_k.to_string());
        let val = urlencoding::decode(&raw_v.replace('+', " "))
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| raw_v.to_string());
        if !key.is_empty() {
            map.insert(key, val);
        }
    }
    map
}

/// Split an internal deep-link path like `/naddr1...?invite=code` into
/// `(clean_path_without_invite, Some((address_segment, invite_code)))`.
///
/// Only extracts `invite` when the base path is a single-segment root address
/// (matching `Route::AddressViewer { address }`), leaving multi-segment routes
/// untouched.
pub fn split_address_invite_from_path(path: &str) -> (String, Option<(String, String)>) {
    let before_frag = path.split('#').next().unwrap_or(path);
    let Some((base, query)) = before_frag.split_once('?') else {
        return (path.to_string(), None);
    };
    let trimmed_base = base.trim_end_matches('/');
    let seg = trimmed_base.strip_prefix('/').unwrap_or(trimmed_base);
    if seg.is_empty() || seg.contains('/') {
        return (path.to_string(), None);
    }
    let mut invite: Option<String> = None;
    let mut remaining_pairs: Vec<&str> = Vec::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=')
            && k.eq_ignore_ascii_case("invite")
        {
            let decoded = urlencoding::decode(v)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| v.to_string());
            let clean_code = decoded.trim();
            if invite.is_none() && is_valid_invite_code(clean_code) {
                invite = Some(clean_code.to_string());
                continue;
            }
        }
        remaining_pairs.push(pair);
    }
    let Some(code) = invite else {
        return (path.to_string(), None);
    };
    let clean_path = if remaining_pairs.is_empty() {
        format!("/{seg}")
    } else {
        format!("/{seg}?{}", remaining_pairs.join("&"))
    };
    (clean_path, Some((seg.to_string(), code)))
}

/// Maximum accepted length for a raw incoming URI or URL.
pub const MAX_DEEP_LINK_LEN: usize = 4096;
/// Maximum accepted length for an extracted internal app path + query + fragment.
pub const MAX_APP_LINK_PATH_LEN: usize = 2048;

/// Semantic kind of a decoded NIP-19 entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NostrEntityKind {
    Profile {
        pubkey_hex: String,
    },
    Event {
        event_id_hex: String,
    },
    Coordinate {
        kind: u16,
        pubkey_hex: String,
        identifier: String,
    },
}

impl NostrEntityKind {
    /// Whether this entity can be bookmarked directly into NIP-51 `kind 10003`.
    pub fn is_bookmarkable(&self) -> bool {
        matches!(self, Self::Event { .. } | Self::Coordinate { .. })
    }

    /// Whether this entity makes sense as a quoted note/event in `/notes/new?quote=...`.
    pub fn is_quotable(&self) -> bool {
        matches!(self, Self::Event { .. } | Self::Coordinate { .. })
    }
}

/// Decoded destination for a `nostr:` or `web+nostr:` deep link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NostrDeepLink {
    /// Valid NIP-19 entity routed through `/:address` (`AddressViewer`).
    Address {
        address: String,
        invite: Option<String>,
        entity_kind: NostrEntityKind,
    },
    /// NIP-19 `nrelay1…` URI (recognized but unsupported as a direct viewer route).
    UnsupportedRelay(String),
}

impl NostrDeepLink {
    /// Canonical internal route path (`/<address>` with optional `?invite=<code>`).
    pub fn to_internal_path(&self) -> Option<String> {
        match self {
            Self::Address {
                address, invite, ..
            } => Some(match invite {
                Some(code) => format!("/{address}?invite={}", urlencoding::encode(code)),
                None => format!("/{address}"),
            }),
            Self::UnsupportedRelay(_) => None,
        }
    }

    /// Bare NIP-19 bech32 address (without scheme or query string), when applicable.
    pub fn address(&self) -> Option<&str> {
        match self {
            Self::Address { address, .. } => Some(address.as_str()),
            Self::UnsupportedRelay(_) => None,
        }
    }
}

/// Errors produced when parsing untrusted deep links or App Links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeepLinkError {
    Empty,
    TooLong,
    ControlCharacters,
    UnsupportedScheme,
    UntrustedHost,
    ForbiddenPath,
    PrivateKeyRejected,
    InvalidEntity(String),
}

impl fmt::Display for DeepLinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "No link was provided."),
            Self::TooLong => write!(f, "This link is too long to open safely."),
            Self::ControlCharacters => write!(f, "This link contains invalid control characters."),
            Self::UnsupportedScheme => {
                write!(f, "Unsupported link scheme. Expected nostr: or web+nostr:.")
            }
            Self::UntrustedHost => write!(f, "Only https://nostr.blue links are supported."),
            Self::ForbiddenPath => write!(f, "This path cannot be opened inside the app."),
            Self::PrivateKeyRejected => write!(
                f,
                "Private key URIs (nsec / ncryptsec) are blocked for your safety. Never share or open private keys as links."
            ),
            Self::InvalidEntity(reason) => write!(f, "Invalid Nostr link: {reason}"),
        }
    }
}

impl std::error::Error for DeepLinkError {}

fn has_control_chars(s: &str) -> bool {
    s.chars().any(|c| c.is_control())
}

/// Strip an optional leading `nostr:` or `web+nostr:` scheme (case-insensitive),
/// along with any optional `//` authority prefix some browsers/apps emit.
pub fn strip_nostr_scheme(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let rest = if trimmed
        .get(..10)
        .is_some_and(|p| p.eq_ignore_ascii_case("web+nostr:"))
    {
        &trimmed[10..]
    } else if trimmed
        .get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("nostr:"))
    {
        &trimmed[6..]
    } else {
        return None;
    };
    Some(rest.strip_prefix("//").unwrap_or(rest))
}

/// Strip an optional `nostr:` or `web+nostr:` scheme, returning the input unchanged
/// when no scheme prefix is present.
pub fn without_any_nostr_scheme(raw: &str) -> &str {
    strip_nostr_scheme(raw).unwrap_or_else(|| raw.trim())
}

fn is_valid_invite_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 128
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Parse a `nostr:<entity>` or `web+nostr:<entity>` URI (including percent-encoded
/// payloads from browser `protocol_handlers` and `nostr://` slash variants).
pub fn parse_nostr_uri(raw: &str) -> Result<NostrDeepLink, DeepLinkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DeepLinkError::Empty);
    }
    if trimmed.len() > MAX_DEEP_LINK_LEN {
        return Err(DeepLinkError::TooLong);
    }
    if has_control_chars(trimmed) {
        return Err(DeepLinkError::ControlCharacters);
    }

    // Browser `protocol_handlers` URL-encodes the entire URI into `?uri=%s`.
    // Decode once when the scheme itself was percent-encoded (or contains `%`).
    let decoded_cow = if trimmed.contains('%') {
        urlencoding::decode(trimmed).map_err(|_| {
            DeepLinkError::InvalidEntity("malformed percent-encoding".to_string())
        })?
    } else {
        std::borrow::Cow::Borrowed(trimmed)
    };
    let candidate = decoded_cow.trim();
    if candidate.is_empty() {
        return Err(DeepLinkError::Empty);
    }
    if candidate.len() > MAX_DEEP_LINK_LEN {
        return Err(DeepLinkError::TooLong);
    }
    if has_control_chars(candidate) {
        return Err(DeepLinkError::ControlCharacters);
    }

    // Block bare or scheme-prefixed private keys immediately before checking
    // the URI scheme so `/open?uri=nsec1...` never falls through to a generic
    // scheme error that echoes the raw URI on-screen.
    let bare_check = without_any_nostr_scheme(candidate)
        .trim_start_matches('/')
        .to_ascii_lowercase();
    if bare_check.starts_with("nsec1") || bare_check.starts_with("ncryptsec1") {
        return Err(DeepLinkError::PrivateKeyRejected);
    }

    let Some(after_scheme) = strip_nostr_scheme(candidate) else {
        return Err(DeepLinkError::UnsupportedScheme);
    };
    let after_scheme = after_scheme.trim_start_matches('/');
    if after_scheme.is_empty() {
        return Err(DeepLinkError::Empty);
    }

    // Reject path traversal or backslashes before touching the payload.
    if after_scheme.contains("..") || after_scheme.contains('\\') {
        return Err(DeepLinkError::ForbiddenPath);
    }

    // Drop `#fragment` and split optional `?query`.
    let before_frag = after_scheme.split('#').next().unwrap_or(after_scheme);
    let (entity_part, query_part) = match before_frag.split_once('?') {
        Some((e, q)) => (e.trim_end_matches('/'), Some(q)),
        None => (before_frag.trim_end_matches('/'), None),
    };

    if entity_part.is_empty() {
        return Err(DeepLinkError::Empty);
    }
    if entity_part.contains('/') || entity_part.contains(':') {
        return Err(DeepLinkError::InvalidEntity(
            "expected a single NIP-19 identifier".to_string(),
        ));
    }

    let lower = entity_part.to_ascii_lowercase();

    // Block private keys immediately and never echo them back.
    if lower.starts_with("nsec1") || lower.starts_with("ncryptsec1") {
        return Err(DeepLinkError::PrivateKeyRejected);
    }

    if lower.starts_with("nrelay1") {
        return Ok(NostrDeepLink::UnsupportedRelay(lower));
    }

    let mut invite: Option<String> = None;
    if let Some(q) = query_part {
        for pair in q.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k.eq_ignore_ascii_case("invite")
            {
                let v = v.trim();
                if is_valid_invite_code(v) {
                    invite = Some(v.to_string());
                    break;
                }
            }
        }
    }

    parse_nip19_entity(&lower, invite)
}

/// Returns `true` if `raw` contains Nostr private key material (`nsec1` or
/// NIP-49 `ncryptsec1`, case-insensitively, including single or double
/// percent-encoded inputs). Safe against false positives on valid public
/// bech32 entities because `1` is not in the bech32 data alphabet.
pub fn contains_private_key_material(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower_raw = trimmed.to_ascii_lowercase();
    if lower_raw.contains("nsec1") || lower_raw.contains("ncryptsec1") {
        return true;
    }
    let mut current = std::borrow::Cow::Borrowed(trimmed);
    for _ in 0..2 {
        if !current.contains('%') {
            break;
        }
        let Ok(decoded) = urlencoding::decode(&current) else {
            break;
        };
        let lower = decoded.to_ascii_lowercase();
        if lower.contains("nsec1") || lower.contains("ncryptsec1") {
            return true;
        }
        if decoded.as_ref() == current.as_ref() {
            break;
        }
        current = std::borrow::Cow::Owned(decoded.into_owned());
    }
    false
}

fn parse_nip19_entity(lower: &str, invite: Option<String>) -> Result<NostrDeepLink, DeepLinkError> {
    if lower.starts_with("nsec1") || lower.starts_with("ncryptsec1") {
        return Err(DeepLinkError::PrivateKeyRejected);
    }
    if lower.starts_with("nrelay1") {
        return Ok(NostrDeepLink::UnsupportedRelay(lower.to_string()));
    }

    match Nip19::from_bech32(lower) {
        Ok(Nip19::Pubkey(pk)) => Ok(NostrDeepLink::Address {
            address: lower.to_string(),
            invite: None,
            entity_kind: NostrEntityKind::Profile {
                pubkey_hex: pk.to_hex(),
            },
        }),
        Ok(Nip19::Profile(profile)) => Ok(NostrDeepLink::Address {
            address: lower.to_string(),
            invite: None,
            entity_kind: NostrEntityKind::Profile {
                pubkey_hex: profile.public_key.to_hex(),
            },
        }),
        Ok(Nip19::EventId(ev_id)) => Ok(NostrDeepLink::Address {
            address: lower.to_string(),
            invite,
            entity_kind: NostrEntityKind::Event {
                event_id_hex: ev_id.to_hex(),
            },
        }),
        Ok(Nip19::Event(nevent)) => Ok(NostrDeepLink::Address {
            address: lower.to_string(),
            invite,
            entity_kind: NostrEntityKind::Event {
                event_id_hex: nevent.event_id.to_hex(),
            },
        }),
        Ok(Nip19::Coordinate(coord)) => Ok(NostrDeepLink::Address {
            address: lower.to_string(),
            invite,
            entity_kind: NostrEntityKind::Coordinate {
                kind: coord.coordinate.kind.as_u16(),
                pubkey_hex: coord.coordinate.public_key.to_hex(),
                identifier: coord.coordinate.identifier,
            },
        }),
        Ok(Nip19::Secret(_)) | Ok(Nip19::EncryptedSecret(_)) => {
            Err(DeepLinkError::PrivateKeyRejected)
        }
        Err(_) => Err(DeepLinkError::InvalidEntity(
            "expected npub, nprofile, note, nevent, or naddr".to_string(),
        )),
    }
}

fn is_forbidden_app_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower.starts_with("/__nsite__/")
        || lower == "/__nsite__"
        || lower.starts_with("/.well-known/")
        || lower == "/.well-known"
        || lower.starts_with("/__share__/")
        || lower == "/__share__"
    {
        return true;
    }
    if lower.contains('\\') || lower.starts_with("//") {
        return true;
    }
    lower.split('/').any(|seg| seg == "..")
}

/// Validate a verified `https://nostr.blue/...` App Link and return a safe
/// root-relative internal route path (`/<path>[?query][#fragment]`).
pub fn parse_app_link_url(raw: &str) -> Result<String, DeepLinkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DeepLinkError::Empty);
    }
    if trimmed.len() > MAX_DEEP_LINK_LEN {
        return Err(DeepLinkError::TooLong);
    }
    if has_control_chars(trimmed) {
        return Err(DeepLinkError::ControlCharacters);
    }
    // P2-18: Reject any private key material anywhere in the URL (single/nested
    // path segments, query parameters, fragments, or percent-encoded forms)
    // before it can ever enter browser/router history.
    if contains_private_key_material(trimmed) {
        return Err(DeepLinkError::PrivateKeyRejected);
    }
    if !trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        return Err(DeepLinkError::UnsupportedScheme);
    }

    let parsed = url::Url::parse(trimmed)
        .map_err(|_| DeepLinkError::InvalidEntity("malformed URL".to_string()))?;

    if !parsed.scheme().eq_ignore_ascii_case("https") {
        return Err(DeepLinkError::UnsupportedScheme);
    }
    let Some(host) = parsed.host_str() else {
        return Err(DeepLinkError::UntrustedHost);
    };
    if !host.eq_ignore_ascii_case("nostr.blue")
        || parsed.port().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(DeepLinkError::UntrustedHost);
    }

    let raw_path = parsed.path();
    let decoded_path = urlencoding::decode(raw_path)
        .map_err(|_| DeepLinkError::ForbiddenPath)?;
    if contains_private_key_material(raw_path) || contains_private_key_material(&decoded_path) {
        return Err(DeepLinkError::PrivateKeyRejected);
    }
    if has_control_chars(&decoded_path)
        || is_forbidden_app_path(raw_path)
        || is_forbidden_app_path(&decoded_path)
    {
        return Err(DeepLinkError::ForbiddenPath);
    }

    // Normalize `https://nostr.blue/nostr:npub1...` or `/web+nostr:...` into `/<entity>`
    // (and block `/nsec1...` / `/ncryptsec1...` right at the gate).
    let trimmed_seg = decoded_path.trim_start_matches('/').trim_end_matches('/');
    if !trimmed_seg.contains('/') {
        let lower_seg = trimmed_seg.to_ascii_lowercase();
        if lower_seg.starts_with("nsec1") || lower_seg.starts_with("ncryptsec1") {
            return Err(DeepLinkError::PrivateKeyRejected);
        }
        if strip_nostr_scheme(trimmed_seg).is_some() {
            let with_query = match parsed.query() {
                Some(q) => format!("{trimmed_seg}?{q}"),
                None => trimmed_seg.to_string(),
            };
            let deep = parse_nostr_uri(&with_query)?;
            return deep
                .to_internal_path()
                .ok_or_else(|| DeepLinkError::InvalidEntity("unsupported nrelay URI".to_string()));
        }
    }

    let mut out = if raw_path.is_empty() {
        "/".to_string()
    } else {
        raw_path.to_string()
    };
    if let Some(q) = parsed.query() {
        let decoded_q = urlencoding::decode(q)
            .map_err(|_| DeepLinkError::ControlCharacters)?;
        if has_control_chars(q) || has_control_chars(&decoded_q) {
            return Err(DeepLinkError::ControlCharacters);
        }
        if contains_private_key_material(q) || contains_private_key_material(&decoded_q) {
            return Err(DeepLinkError::PrivateKeyRejected);
        }
        out.push('?');
        out.push_str(q);
    }
    if let Some(frag) = parsed.fragment() {
        let decoded_frag = urlencoding::decode(frag)
            .map_err(|_| DeepLinkError::ControlCharacters)?;
        if has_control_chars(frag) || has_control_chars(&decoded_frag) {
            return Err(DeepLinkError::ControlCharacters);
        }
        if contains_private_key_material(frag) || contains_private_key_material(&decoded_frag) {
            return Err(DeepLinkError::PrivateKeyRejected);
        }
        out.push('#');
        out.push_str(frag);
    }

    if out.len() > MAX_APP_LINK_PATH_LEN {
        return Err(DeepLinkError::TooLong);
    }

    Ok(out)
}

/// Parse an incoming Android/Desktop deep link that may be either a `nostr:` /
/// `web+nostr:` URI or a verified `https://nostr.blue/...` App Link.
pub fn resolve_incoming_deep_link(raw: &str) -> Result<String, DeepLinkError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DeepLinkError::Empty);
    }
    if strip_nostr_scheme(trimmed).is_some() {
        let parsed = parse_nostr_uri(trimmed)?;
        return parsed
            .to_internal_path()
            .ok_or_else(|| DeepLinkError::InvalidEntity("nrelay URIs are not yet supported".to_string()));
    }
    if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        return parse_app_link_url(trimmed);
    }
    Err(DeepLinkError::UnsupportedScheme)
}

/// Normalized text/URL fields extracted from an Android `ACTION_SEND` or PWA
/// `share_target` payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NormalizedShareText {
    /// Cleaned title (when present and distinct from the URL).
    pub title: Option<String>,
    /// Cleaned body text.
    pub text: Option<String>,
    /// First valid public `http(s)://` URL found in `url` or `text`.
    pub extracted_url: Option<String>,
    /// Valid NIP-19 entity detected from a `nostr:`/`web+nostr:` URI or `https://nostr.blue/<entity>` URL.
    pub detected_nostr_uri: Option<NostrDeepLink>,
    /// Deduplicated, ready-to-edit body for Note Composer / DM Composer.
    pub composed_note_body: String,
    /// Suggested title for NIP-B0 Web Bookmark modal.
    pub bookmark_title: Option<String>,
    /// Suggested description/notes for NIP-B0 Web Bookmark modal (text minus bare URL).
    pub bookmark_description: Option<String>,
}

fn sanitize_share_field(raw: Option<&str>, allow_newlines: bool) -> Option<String> {
    let s = raw?;
    let cleaned: String = s
        .chars()
        .filter(|&c| {
            if allow_newlines && (c == '\n' || c == '\t') {
                true
            } else {
                !c.is_control()
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn trim_url_punctuation(token: &str) -> &str {
    token
        .trim_matches(['<', '>', '"', '\'', '(', ')'])
        .trim_end_matches(['.', ',', ';', '!', '?', ':'])
}

fn extract_first_http_url(text: &str) -> Option<String> {
    for raw_tok in text.split_whitespace() {
        let tok = trim_url_punctuation(raw_tok);
        if (tok.starts_with("https://") || tok.starts_with("http://"))
            && crate::validation::is_valid_http_url(tok)
        {
            return Some(tok.to_string());
        }
    }
    None
}

fn detect_nostr_link_in_token(raw_tok: &str) -> Option<NostrDeepLink> {
    let tok = trim_url_punctuation(raw_tok);
    if strip_nostr_scheme(tok).is_some() {
        return parse_nostr_uri(tok).ok();
    }
    if tok
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
        && let Ok(parsed) = url::Url::parse(tok)
        && parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("nostr.blue"))
    {
        let seg = parsed.path().trim_start_matches('/').trim_end_matches('/');
        if !seg.is_empty() && !seg.contains('/') {
            let clean = without_any_nostr_scheme(seg).to_ascii_lowercase();
            let invite = parsed.query_pairs().find_map(|(k, v)| {
                (k.eq_ignore_ascii_case("invite") && is_valid_invite_code(v.trim()))
                    .then(|| v.trim().to_string())
            });
            if let Ok(deep) = parse_nip19_entity(&clean, invite) {
                return Some(deep);
            }
        }
    }
    None
}

/// Normalize raw `title`, `text`, and `url` fields from Android `ACTION_SEND`
/// or Web PWA `share_target`, deduplicating embedded URLs/titles and detecting
/// any `nostr:` or `https://nostr.blue/<nip19>` entity.
pub fn normalize_shared_text(
    title: Option<&str>,
    text: Option<&str>,
    url: Option<&str>,
) -> NormalizedShareText {
    let clean_title = sanitize_share_field(title, false);
    let clean_text = sanitize_share_field(text, true);
    let raw_url = sanitize_share_field(url, false);

    let explicit_http_url = raw_url
        .as_deref()
        .filter(|u| crate::validation::is_valid_http_url(u))
        .map(str::to_string);

    let extracted_url = explicit_http_url
        .clone()
        .or_else(|| clean_text.as_deref().and_then(extract_first_http_url));

    let detected_nostr_uri = raw_url
        .as_deref()
        .and_then(detect_nostr_link_in_token)
        .or_else(|| {
            clean_text
                .as_deref()
                .and_then(|t| t.split_whitespace().find_map(detect_nostr_link_in_token))
        });

    // Discard title if it is identical to the extracted URL.
    let title = clean_title.filter(|t| extracted_url.as_deref() != Some(t.as_str()));

    // Build deduplicated note body: [title] + [text] + [url].
    let mut parts: Vec<String> = Vec::new();
    if let Some(ref t) = title {
        let already_in_text = clean_text
            .as_deref()
            .is_some_and(|body| body.starts_with(t.as_str()));
        if !already_in_text {
            parts.push(t.clone());
        }
    }
    if let Some(ref body) = clean_text {
        parts.push(body.clone());
    }
    if let Some(ref u) = extracted_url {
        let already_present = parts.iter().any(|p| p.contains(u.as_str()));
        if !already_present {
            parts.push(u.clone());
        }
    } else if let Some(ref u) = raw_url {
        let already_present = parts.iter().any(|p| p.contains(u.as_str()));
        if !already_present {
            parts.push(u.clone());
        }
    }
    let composed_note_body = parts.join("\n\n");

    // Bookmark title/description: strip the bare URL out of `text` so the user
    // gets clean notes instead of repeating the URL in the description box.
    let text_without_url: Option<String> = clean_text.as_deref().and_then(|body| {
        let stripped = if let Some(ref u) = extracted_url {
            body.replace(u.as_str(), "")
        } else {
            body.to_string()
        };
        let collapsed = stripped.trim();
        if collapsed.is_empty() {
            None
        } else {
            Some(collapsed.to_string())
        }
    });

    let (bookmark_title, bookmark_description) = match (&title, &text_without_url) {
        (Some(t), Some(d)) if d == t => (Some(t.clone()), None),
        (Some(t), Some(d)) => (Some(t.clone()), Some(d.clone())),
        (Some(t), None) => (Some(t.clone()), None),
        (None, Some(d)) if d.chars().count() <= 140 && !d.contains('\n') => {
            (Some(d.clone()), None)
        }
        (None, Some(d)) => (None, Some(d.clone())),
        (None, None) => (None, None),
    };

    NormalizedShareText {
        title,
        text: clean_text,
        extracted_url,
        detected_nostr_uri,
        composed_note_body,
        bookmark_title,
        bookmark_description,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::{
        Coordinate, EventId, Keys, Kind, Nip19Coordinate, Nip19Event, Nip19Profile, RelayUrl,
        ToBech32,
    };

    #[test]
    fn parse_nostr_uri_accepts_all_public_entities_and_schemes() {
        let keys = Keys::generate();
        let pk = keys.public_key();
        let npub = pk.to_bech32().unwrap();
        let nprofile = Nip19Profile::new(pk, Vec::<RelayUrl>::new())
            .to_bech32()
            .unwrap();
        let ev_id = EventId::from_byte_array([0x11; 32]);
        let note = ev_id.to_bech32().unwrap();
        let nevent = Nip19Event::new(ev_id).to_bech32().unwrap();
        let naddr = Nip19Coordinate::new(
            Coordinate::new(Kind::LongFormTextNote, pk).identifier("hello"),
            Vec::<RelayUrl>::new(),
        )
        .to_bech32()
        .unwrap();

        // Standard nostr: and uppercase/slash web+nostr:
        let r_npub = parse_nostr_uri(&format!("nostr:{npub}")).unwrap();
        assert_eq!(r_npub.to_internal_path().as_deref(), Some(format!("/{npub}").as_str()));
        assert!(matches!(
            r_npub,
            NostrDeepLink::Address {
                entity_kind: NostrEntityKind::Profile { .. },
                ..
            }
        ));

        let r_web_nprofile = parse_nostr_uri(&format!("WEB+NOSTR://{nprofile}")).unwrap();
        assert_eq!(
            r_web_nprofile.to_internal_path().as_deref(),
            Some(format!("/{nprofile}").as_str())
        );

        // Percent-encoded protocol_handlers query value
        let raw_web_note = format!("web+nostr:{note}");
        let encoded = urlencoding::encode(&raw_web_note).into_owned();
        let r_note = parse_nostr_uri(&encoded).unwrap();
        assert_eq!(r_note.to_internal_path().as_deref(), Some(format!("/{note}").as_str()));

        let r_nevent = parse_nostr_uri(&format!("nostr:{nevent}")).unwrap();
        assert!(matches!(
            r_nevent,
            NostrDeepLink::Address {
                entity_kind: NostrEntityKind::Event { .. },
                ..
            }
        ));

        // Coordinate with ?invite=<code>
        let r_naddr = parse_nostr_uri(&format!("nostr:{naddr}?invite=abc_123")).unwrap();
        assert_eq!(
            r_naddr.to_internal_path().as_deref(),
            Some(format!("/{naddr}?invite=abc_123").as_str())
        );
    }

    #[test]
    fn parse_nostr_uri_rejects_private_keys_and_bad_schemes() {
        let keys = Keys::generate();
        let nsec = keys.secret_key().to_bech32().unwrap();

        assert_eq!(
            parse_nostr_uri(&format!("nostr:{nsec}")),
            Err(DeepLinkError::PrivateKeyRejected)
        );
        assert_eq!(
            parse_nostr_uri(&format!("web+nostr:{nsec}")),
            Err(DeepLinkError::PrivateKeyRejected)
        );
        assert_eq!(
            parse_nostr_uri("nostr:ncryptsec1qqqqqqqqqqqqqqqqqqqqqq"),
            Err(DeepLinkError::PrivateKeyRejected)
        );
        // Bare private keys without a `nostr:` scheme must also return PrivateKeyRejected
        // rather than UnsupportedScheme so `/open?uri=nsec1...` never echoes them.
        assert_eq!(
            parse_nostr_uri(&nsec),
            Err(DeepLinkError::PrivateKeyRejected)
        );
        assert_eq!(
            parse_nostr_uri(&nsec.to_ascii_uppercase()),
            Err(DeepLinkError::PrivateKeyRejected)
        );
        assert_eq!(
            parse_nostr_uri("ncryptsec1qqqqqqqqqqqqqqqqqqqqqq"),
            Err(DeepLinkError::PrivateKeyRejected)
        );
        assert!(contains_private_key_material(&nsec));
        assert!(contains_private_key_material("ncryptsec1qqqqqqqqqqqqqqqqqqqqqq"));
        assert!(contains_private_key_material(&format!(
            "https://example.test/{nsec}"
        )));
        assert!(!contains_private_key_material(
            &keys.public_key().to_bech32().unwrap()
        ));
        assert_eq!(
            parse_nostr_uri("javascript:alert(1)"),
            Err(DeepLinkError::UnsupportedScheme)
        );
        assert_eq!(
            parse_nostr_uri("file:///etc/passwd"),
            Err(DeepLinkError::UnsupportedScheme)
        );
        assert_eq!(
            parse_nostr_uri("nostr:../settings"),
            Err(DeepLinkError::ForbiddenPath)
        );
    }

    #[test]
    fn parse_app_link_url_validates_host_paths_and_nostr_prefix() {
        let npub = Keys::generate().public_key().to_bech32().unwrap();
        assert_eq!(
            parse_app_link_url(&format!("https://nostr.blue/{npub}")).unwrap(),
            format!("/{npub}")
        );
        assert_eq!(
            parse_app_link_url("https://nostr.blue/articles?tab=featured#top").unwrap(),
            "/articles?tab=featured#top"
        );
        assert_eq!(
            parse_app_link_url(&format!("https://nostr.blue/nostr:{npub}")).unwrap(),
            format!("/{npub}")
        );

        // Reject look-alike hosts, HTTP, forbidden paths, and private keys
        assert_eq!(
            parse_app_link_url("https://nostr.blue.evil.tld/npub1abc"),
            Err(DeepLinkError::UntrustedHost)
        );
        assert_eq!(
            parse_app_link_url("http://nostr.blue/explore"),
            Err(DeepLinkError::UnsupportedScheme)
        );
        assert_eq!(
            parse_app_link_url("https://nostr.blue/__nsite__/s-0123456789abcdef0123456789abcdef/"),
            Err(DeepLinkError::ForbiddenPath)
        );
        assert_eq!(
            parse_app_link_url("https://nostr.blue/.well-known/assetlinks.json"),
            Err(DeepLinkError::ForbiddenPath)
        );
        assert_eq!(
            parse_app_link_url("https://nostr.blue/__share__/abc/meta.json"),
            Err(DeepLinkError::ForbiddenPath)
        );
        let nsec = Keys::generate().secret_key().to_bech32().unwrap();
        assert_eq!(
            parse_app_link_url(&format!("https://nostr.blue/{nsec}")),
            Err(DeepLinkError::PrivateKeyRejected)
        );
        // P2-18: Nested paths, query parameters, fragments, and percent-encoded secrets must be rejected.
        for secret_url in [
            format!("https://nostr.blue/profile/{nsec}"),
            format!("https://nostr.blue/profile/{nsec}/notes"),
            format!("https://nostr.blue/search?q={nsec}"),
            format!("https://nostr.blue/open?uri=nostr:{nsec}"),
            format!("https://nostr.blue/explore#{nsec}"),
            "https://nostr.blue/search?q=ncryptsec1qqqqqqqqqqqqqqqqqqqq".to_string(),
            "https://nostr.blue/search?q=%6esec1qqqqqqqqqqqqqqqqqqqq".to_string(),
            "https://nostr.blue/search?q=%256esec1qqqqqqqqqqqqqqqqqqqq".to_string(),
        ] {
            assert_eq!(
                parse_app_link_url(&secret_url),
                Err(DeepLinkError::PrivateKeyRejected),
                "{secret_url} must reject private key material"
            );
        }
        // Reject percent-encoded control chars in query/fragment and protocol-relative paths.
        assert_eq!(
            parse_app_link_url("https://nostr.blue/search?q=a%0Ab"),
            Err(DeepLinkError::ControlCharacters)
        );
        assert_eq!(
            parse_app_link_url("https://nostr.blue/explore#sec%0Dtion"),
            Err(DeepLinkError::ControlCharacters)
        );
        assert_eq!(
            parse_app_link_url("https://nostr.blue//evil.example/path"),
            Err(DeepLinkError::ForbiddenPath)
        );
    }

    #[test]
    fn normalize_shared_text_deduplicates_browser_shares_and_detects_nostr_links() {
        // Android Chrome share: EXTRA_SUBJECT = title, EXTRA_TEXT = url
        let chrome = normalize_shared_text(
            Some("Rust 2024 Edition"),
            Some("https://doc.rust-lang.org/edition-guide/"),
            None,
        );
        assert_eq!(
            chrome.extracted_url.as_deref(),
            Some("https://doc.rust-lang.org/edition-guide/")
        );
        assert_eq!(
            chrome.composed_note_body,
            "Rust 2024 Edition\n\nhttps://doc.rust-lang.org/edition-guide/"
        );
        assert_eq!(chrome.bookmark_title.as_deref(), Some("Rust 2024 Edition"));
        assert_eq!(chrome.bookmark_description, None);

        // PWA share where text already includes the URL
        let dedup = normalize_shared_text(
            Some("Check this out"),
            Some("Check this out https://example.com/post"),
            Some("https://example.com/post"),
        );
        assert_eq!(
            dedup.composed_note_body,
            "Check this out https://example.com/post"
        );
        assert_eq!(dedup.bookmark_title.as_deref(), Some("Check this out"));
        assert_eq!(dedup.bookmark_description, None);

        // Sharing a https://nostr.blue/<nevent> link detects the NIP-19 entity
        let nevent = Nip19Event::new(EventId::from_byte_array([0x22; 32]))
            .to_bech32()
            .unwrap();
        let nostr_share = normalize_shared_text(
            None,
            Some(&format!("Look at https://nostr.blue/{nevent}")),
            None,
        );
        assert!(matches!(
            nostr_share.detected_nostr_uri,
            Some(NostrDeepLink::Address {
                entity_kind: NostrEntityKind::Event { .. },
                ..
            })
        ));
    }

    #[test]
    fn router_query_param_codec_round_trips_multi_param_uris_without_ampersand_truncation() {
        let scruple_uri = "scruple:xs1abc123?amount=5000&memo=coffee%20%26%20tea&mint=https://m.ex";
        let encoded_query = encode_router_query_param(scruple_uri);
        assert!(encoded_query.starts_with(ROUTER_QUERY_B64U_PREFIX));
        assert!(
            !encoded_query.contains('&')
                && !encoded_query.contains('=')
                && !encoded_query.contains('%')
                && !encoded_query.contains('?'),
            "b64u payload must contain no router-breaking delimiters: {encoded_query}"
        );
        assert_eq!(decode_router_query_param(&encoded_query), scruple_uri);

        let highlight_url = "https://example.com/article?a=1&b=two%20words#frag";
        let encoded_field = encode_route_field_param(highlight_url);
        assert!(encoded_field.starts_with(ROUTER_QUERY_B64U_PREFIX));
        assert_eq!(decode_router_query_param(&encoded_field), highlight_url);

        // Plain human-readable parameters stay readable and unchanged.
        assert_eq!(encode_router_query_param("coffee"), "coffee");
        assert_eq!(encode_route_field_param("my-list"), "my-list");
        assert_eq!(decode_router_query_param("my-list"), "my-list");

        // Literal values beginning with `b64u:` are wrapped so decoding is unambiguous.
        let tricky = "b64u:not-actually-encoded";
        let wrapped = encode_router_query_param(tricky);
        assert_eq!(decode_router_query_param(&wrapped), tricky);
    }

    #[test]
    fn parse_raw_query_string_splits_before_percent_decoding() {
        let raw = "?uri=scruple%3Axs1abc%3Famount%3D10%26memo%3Dhi%2Bthere&tab=send";
        let params = parse_raw_query_string(raw);
        assert_eq!(
            params.get("uri").map(String::as_str),
            Some("scruple:xs1abc?amount=10&memo=hi+there")
        );
        assert_eq!(params.get("tab").map(String::as_str), Some("send"));
    }

    #[test]
    fn split_address_invite_from_path_extracts_invite_on_root_address_only() {
        let (clean, invite) = split_address_invite_from_path("/naddr1abc?invite=secret_123");
        assert_eq!(clean, "/naddr1abc");
        assert_eq!(
            invite,
            Some(("naddr1abc".to_string(), "secret_123".to_string()))
        );

        let (multi, multi_invite) =
            split_address_invite_from_path("/groups/relay/id?invite=secret_123");
        assert_eq!(multi, "/groups/relay/id?invite=secret_123");
        assert!(multi_invite.is_none());

        let (plain, plain_invite) = split_address_invite_from_path("/npub1xyz");
        assert_eq!(plain, "/npub1xyz");
        assert!(plain_invite.is_none());
    }
}
