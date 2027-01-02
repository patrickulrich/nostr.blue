//! Unified BUD-11 (`kind 24242`) authorization & signing helpers built over
//! `BlueSigner` and `platform::timestamp::now_secs()`.

use std::sync::{LazyLock, Mutex};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use bitcoin_hashes::sha256::Hash as Sha256Hash;
use nostr::event::{FinalizeEventAsync, Kind, Tag};
use nostr_blossom::client::BlossomClient;
use nostr_sdk::prelude::{Event, EventBuilder, PublicKey, Timestamp};

use crate::stores::nostr_client;

const LIST_AUTH_TTL_SECS: u64 = 600;
const LIST_AUTH_MIN_REMAINING_SECS: u64 = 60;
/// Expiration window for reactive BUD-11 `t=get` read-auth tokens (60–120s per spec).
pub const READ_AUTH_TTL_SECS: u64 = 90;

/// Security context governing whether reactive BUD-11 `401` `t=get` read-auth
/// is ever permitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadAuthContext {
    /// Public feed, profile, or media-library Blossom blobs.
    PublicMedia,
    /// Private encrypted media (Mostro, Marmot, DMs, Close Friends).
    /// Read-auth is unconditionally forbidden so private attachment fetches
    /// never expose the user's Nostr pubkey to media hosts.
    PrivateEncrypted,
}

#[derive(Clone, Debug)]
struct CachedListAuth {
    pubkey_hex: String,
    domains: Vec<String>,
    header: reqwest::header::HeaderValue,
    expires_at: u64,
}

/// Session-scoped in-memory cache for the multi-server BUD-11 `list` header.
/// Cleared by `blossom_store::clear_in_memory_state()` on logout.
static CACHED_LIST_AUTH: LazyLock<Mutex<Option<CachedListAuth>>> =
    LazyLock::new(|| Mutex::new(None));

/// Clear any cached BUD-11 `list` authorization header (called on logout).
pub fn clear_list_auth_cache() {
    if let Ok(mut guard) = CACHED_LIST_AUTH.lock() {
        *guard = None;
    }
}

/// Adapter bridging `BlueSigner` into `nostr`'s `AsyncGetPublicKey + AsyncSignEvent`
/// traits used by `vendor/nostr-blossom`.
pub(crate) struct BlossomSignerAdapter(pub std::sync::Arc<dyn crate::stores::signer::BlueSigner>);

impl std::fmt::Debug for BlossomSignerAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BlossomSignerAdapter")
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct BlossomAdapterError(pub String);

impl nostr::key::AsyncGetPublicKey for BlossomSignerAdapter {
    type Error = BlossomAdapterError;
    fn get_public_key_async(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<PublicKey, Self::Error>> + Send + '_>,
    > {
        Box::pin(async move { self.0.get_public_key().await.map_err(BlossomAdapterError) })
    }
}

impl nostr::event::AsyncSignEvent for BlossomSignerAdapter {
    type Error = BlossomAdapterError;
    fn sign_event_async(
        &self,
        unsigned: nostr::event::UnsignedEvent,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Event, Self::Error>> + Send + '_>,
    > {
        Box::pin(async move { self.0.sign_event(unsigned).await.map_err(BlossomAdapterError) })
    }
}

/// Sign any `EventBuilder` using the active `BlueSigner` (one unified path
/// covering Local Keys, NIP-07, NIP-46, and Android NIP-55).
pub(crate) async fn sign_event_with_active_signer(builder: EventBuilder) -> Result<Event, String> {
    let signer = nostr_client::get_signer().ok_or("Not authenticated. Please sign in.")?;
    let adapter = BlossomSignerAdapter(signer.as_nostr_signer());
    builder
        .finalize_async(&adapter)
        .await
        .map_err(|e| format!("Failed to sign event: {e}"))
}

/// Build an active `BlossomSignerAdapter` for `BlossomClient` methods.
pub(crate) fn active_blossom_signer() -> Result<BlossomSignerAdapter, String> {
    let signer = nostr_client::get_signer().ok_or("Not authenticated. Please sign in.")?;
    Ok(BlossomSignerAdapter(signer.as_nostr_signer()))
}

/// Extract the BUD-11 bare lowercase server domain (`["server", "<domain>"]`)
/// from a Blossom server URL or bare hostname.
pub fn bud11_server_domain(server: &str) -> Option<String> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(trimmed)
        .or_else(|_| url::Url::parse(&format!("https://{trimmed}")))
        .ok()?;
    parsed.host_str().map(|h| h.to_ascii_lowercase())
}

/// Compute a BUD-11 expiration `Timestamp` offset from `platform::timestamp::now_secs()`.
pub(crate) fn expiration_after_secs(ttl_secs: u64) -> Timestamp {
    Timestamp::from_secs(crate::platform::timestamp::now_secs().saturating_add(ttl_secs))
}

/// Sign a single reusable BUD-11 `upload` `Authorization` header scoped to
/// multiple server domains (`["server", host1]`, `["server", host2]`, ...) and
/// one blob hash (`["x", sha256]`) so uploading + BUD-13 mirroring across
/// multiple servers only prompts external signers once per file.
pub async fn sign_multi_server_upload_header(
    sha256: Sha256Hash,
    servers: &[String],
    content: &str,
) -> Result<reqwest::header::HeaderValue, String> {
    let adapter = active_blossom_signer()?;
    let mut domains: Vec<String> = Vec::new();
    for s in servers {
        if let Some(d) = bud11_server_domain(s)
            && !domains.contains(&d)
        {
            domains.push(d);
        }
    }
    BlossomClient::sign_upload_authorization(
        &adapter,
        sha256,
        domains,
        expiration_after_secs(600),
        content,
    )
    .await
    .map_err(|e| format!("Failed to sign upload authorization: {e}"))
}

/// Return a cached session BUD-11 `list` `Authorization` header covering all
/// `servers`, or sign ONE multi-server `list` event (`["server", host1]`, ...)
/// and cache it in memory until near expiration (or logout).
pub async fn get_or_sign_multi_server_list_header(
    pubkey_hex: &str,
    servers: &[String],
) -> Result<reqwest::header::HeaderValue, String> {
    let mut domains: Vec<String> = Vec::new();
    for s in servers {
        if let Some(d) = bud11_server_domain(s)
            && !domains.contains(&d)
        {
            domains.push(d);
        }
    }

    let now = crate::platform::timestamp::now_secs();
    if let Ok(guard) = CACHED_LIST_AUTH.lock()
        && let Some(cached) = guard.as_ref()
        && cached.pubkey_hex.eq_ignore_ascii_case(pubkey_hex)
        && cached.expires_at > now.saturating_add(LIST_AUTH_MIN_REMAINING_SECS)
        && domains.iter().all(|d| cached.domains.contains(d))
    {
        return Ok(cached.header.clone());
    }

    let adapter = active_blossom_signer()?;
    let expires_at = now.saturating_add(LIST_AUTH_TTL_SECS);
    let header = BlossomClient::sign_list_authorization(
        &adapter,
        domains.clone(),
        Timestamp::from_secs(expires_at),
        "List files via nostr.blue",
    )
    .await
    .map_err(|e| format!("Failed to sign list authorization: {e}"))?;

    if let Ok(mut guard) = CACHED_LIST_AUTH.lock() {
        *guard = Some(CachedListAuth {
            pubkey_hex: pubkey_hex.to_ascii_lowercase(),
            domains,
            header: header.clone(),
            expires_at,
        });
    }
    Ok(header)
}

/// Extract a canonical lowercase host-only identifier (NO scheme, NO port, NO path)
/// from an `http(s)` URL or bare host string. Rejects non-HTTP(S) schemes, whitespace,
/// control characters, and embedded userinfo credentials.
///
/// NOTE: Per BUD-11 (`buds/11.md`), `kind:24242` `["server", "<domain>"]` tags
/// MUST contain a lowercase domain name only (never a full URL or `:port`).
/// Transport security (`https://`) and full-origin `(scheme, host, port)` consent
/// matching are enforced separately on the client side via
/// [`canonical_read_auth_origin_with_proxy`] and [`is_host_allowed_for_read_auth`].
pub fn normalize_read_auth_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains('@')
    {
        return None;
    }
    let parsed = if trimmed.contains("://") {
        let u = url::Url::parse(trimmed).ok()?;
        if !matches!(u.scheme(), "http" | "https") {
            return None;
        }
        u
    } else {
        url::Url::parse(&format!("https://{trimmed}")).ok()?
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
        .filter(|h| !h.is_empty())
}

/// Extract a canonical transport origin `(scheme, lowercase_host, effective_port)`
/// from a target URL for client-side BUD-11 read-auth policy enforcement.
///
/// - Rejects embedded credentials, whitespace, control chars, and non-HTTP(S) schemes.
/// - Requires `https://` for all clearnet hosts (NEVER sends signed auth over cleartext `http://`).
/// - Rejects `.onion` hosts (both `http://` and `https://`) whenever `allow_onion` is `false`.
/// - Permits `http://*.onion` and `https://*.onion` strictly when `allow_onion` is `true`
///   (active native Tor/SOCKS5 proxy).
pub fn canonical_read_auth_origin_with_proxy(
    raw: &str,
    allow_onion: bool,
) -> Option<(String, String, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains('@')
    {
        return None;
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let is_onion = crate::platform::http::is_onion_host(&host);
    if is_onion && !allow_onion {
        return None;
    }
    let scheme = match parsed.scheme() {
        "https" => "https",
        "http" if is_onion && allow_onion => "http",
        _ => return None,
    };
    let port = parsed.port_or_known_default()?;
    Some((scheme.to_string(), host, port))
}

/// Whether `url` uses a transport eligible to carry signed BUD-11 `t=get`
/// `Authorization: Nostr` headers (`https://` on clearnet, or `.onion` strictly
/// when a native Tor/SOCKS5 proxy is active).
pub fn is_valid_read_auth_transport_url(url: &str) -> bool {
    canonical_read_auth_origin_with_proxy(url, crate::platform::http::is_proxy_active()).is_some()
}

fn parse_configured_server_read_auth_origin(
    server: &str,
    allow_onion: bool,
) -> Option<(String, String, u16)> {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("://") {
        canonical_read_auth_origin_with_proxy(trimmed, allow_onion)
    } else {
        canonical_read_auth_origin_with_proxy(&format!("https://{trimmed}"), allow_onion)
    }
}

fn parse_consented_read_auth_origin(
    entry: &str,
    allow_onion: bool,
) -> Option<(String, String, u16)> {
    let trimmed = entry.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        || trimmed.contains('@')
    {
        return None;
    }
    if trimmed.contains("://") {
        let parsed = url::Url::parse(trimmed).ok()?;
        if (parsed.path() != "/" && !parsed.path().is_empty())
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return None;
        }
        return canonical_read_auth_origin_with_proxy(trimmed, allow_onion);
    }
    if trimmed.contains('/') {
        return None;
    }
    // Map legacy host-only (or host:port) consent entries strictly to HTTPS
    // (legacy bare `host` maps to `https://<host>:443`, never cleartext `http://`).
    canonical_read_auth_origin_with_proxy(&format!("https://{trimmed}"), allow_onion)
}

/// Pure testable core of [`is_host_allowed_for_read_auth`].
pub fn is_host_allowed_for_read_auth_with_proxy(
    url: &str,
    configured_servers: &[String],
    consented_hosts: &[String],
    context: ReadAuthContext,
    allow_onion: bool,
) -> bool {
    if context == ReadAuthContext::PrivateEncrypted {
        return false;
    }
    let Some(target_origin) = canonical_read_auth_origin_with_proxy(url, allow_onion) else {
        return false;
    };
    let in_configured = configured_servers
        .iter()
        .filter_map(|s| parse_configured_server_read_auth_origin(s, allow_onion))
        .any(|origin| origin == target_origin);
    if in_configured {
        return true;
    }
    consented_hosts
        .iter()
        .filter_map(|entry| parse_consented_read_auth_origin(entry, allow_onion))
        .any(|origin| origin == target_origin)
}

/// Strictly reactive policy check for BUD-11 `401` `t=get` read-auth.
///
/// - Unconditionally returns `false` for [`ReadAuthContext::PrivateEncrypted`]
///   (Mostro, Marmot, DMs, Close Friends).
/// - Requires `https://` for clearnet hosts (never sends signed tokens over
///   cleartext `http://`); permits `.onion` only under an active native Tor/SOCKS5 proxy.
/// - Matches full canonical origin `(scheme, lowercase_host, effective_port)`
///   against `configured_servers` (`kind:10063`) or `consented_hosts`
///   (`SETTINGS.blossom_read_auth_hosts`, where legacy host-only entries map
///   strictly to `https://<host>:443`).
pub fn is_host_allowed_for_read_auth(
    url: &str,
    configured_servers: &[String],
    consented_hosts: &[String],
    context: ReadAuthContext,
) -> bool {
    is_host_allowed_for_read_auth_with_proxy(
        url,
        configured_servers,
        consented_hosts,
        context,
        crate::platform::http::is_proxy_active(),
    )
}

/// Pure testable core of [`build_read_auth_event_builder`].
///
/// Enforces safe transport (`https://`, or `.onion` under active proxy) on the
/// client side while keeping the wire `["server", "<lowercase-host>"]` tag
/// strictly domain-only (no scheme, no port) per BUD-11.
pub fn build_read_auth_event_builder_with_proxy(
    url: &str,
    sha256_hex: &str,
    now_secs: u64,
    allow_onion: bool,
) -> Result<EventBuilder, String> {
    let sha_lower = sha256_hex.trim().to_ascii_lowercase();
    if !super::is_valid_sha256(&sha_lower) {
        return Err("BUD-11 read-auth requires a valid 64-hex SHA-256 hash".to_string());
    }
    let (_scheme, host, _port) = canonical_read_auth_origin_with_proxy(url, allow_onion)
        .ok_or_else(|| {
            "BUD-11 read-auth requires an HTTPS Blossom URL (or proxied .onion)".to_string()
        })?;
    let expiration = Timestamp::from_secs(now_secs.saturating_add(READ_AUTH_TTL_SECS));
    let tags = vec![
        Tag::parse(["t", "get"]).map_err(|e| format!("Invalid t tag: {e}"))?,
        Tag::parse(["server", host.as_str()]).map_err(|e| format!("Invalid server tag: {e}"))?,
        Tag::parse(["x", sha_lower.as_str()]).map_err(|e| format!("Invalid x tag: {e}"))?,
        Tag::expiration(expiration),
    ];
    Ok(EventBuilder::new(Kind::BlossomAuth, "Authorize Blossom blob read").tags(tags))
}

/// Construct a scoped BUD-11 `kind:24242` read-auth `EventBuilder` with:
/// - `["t", "get"]`
/// - `["server", "<lowercase-host-only-no-port>"]`
/// - `["x", "<lowercase-64-hex-sha256>"]`
/// - `["expiration", "<now_secs + 90>"]`
pub fn build_read_auth_event_builder(
    url: &str,
    sha256_hex: &str,
    now_secs: u64,
) -> Result<EventBuilder, String> {
    build_read_auth_event_builder_with_proxy(
        url,
        sha256_hex,
        now_secs,
        crate::platform::http::is_proxy_active(),
    )
}

/// Encode a signed BUD-11 `kind:24242` event into `Authorization: Nostr <base64url-no-pad>`.
pub fn encode_bud11_auth_header_url_safe(
    event: &Event,
) -> Result<reqwest::header::HeaderValue, String> {
    let encoded = URL_SAFE_NO_PAD.encode(event.as_json().as_bytes());
    reqwest::header::HeaderValue::try_from(format!("Nostr {encoded}"))
        .map_err(|e| format!("Invalid Authorization header: {e}"))
}

/// Sign a strictly scoped BUD-11 `t=get` authorization header (`URL_SAFE_NO_PAD`)
/// for a single Blossom blob URL + SHA-256 hash after receiving `401 Unauthorized`.
pub async fn sign_read_auth_header(
    url: &str,
    sha256_hex: &str,
) -> Result<reqwest::header::HeaderValue, String> {
    let now = crate::platform::timestamp::now_secs();
    let builder = build_read_auth_event_builder(url, sha256_hex, now)?;
    let event = sign_event_with_active_signer(builder).await?;
    encode_bud11_auth_header_url_safe(&event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;

    const SAMPLE_SHA: &str = "B1674191A88EC5CDD733E4240A81803105DC412D6C6708D53AB94FC248F4F553";
    const SAMPLE_SHA_LOWER: &str =
        "b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553";

    #[test]
    fn read_auth_host_strips_port_and_lowercases() {
        assert_eq!(
            normalize_read_auth_host("https://Media.Example.COM:8443/path/blob.png").as_deref(),
            Some("media.example.com")
        );
        assert_eq!(
            normalize_read_auth_host("CDN.Example.Net:443").as_deref(),
            Some("cdn.example.net")
        );
        assert_eq!(normalize_read_auth_host("blob:https://media.example.com/abc"), None);
        assert_eq!(normalize_read_auth_host("data:image/png;base64,AAAA"), None);
        assert_eq!(normalize_read_auth_host("https://user:pass@media.example.com/x"), None);
    }

    #[test]
    fn read_auth_policy_enforces_https_full_origin_and_refuses_unknown_and_private() {
        let configured = vec![
            "https://MyBlossom.Example.COM:8443/".to_string(),
            "http://example123456.onion/".to_string(),
        ];
        let consented = vec![
            "consented.example.net".to_string(),
            "https://alt-port.example.org:9443".to_string(),
        ];

        // Exact full-origin match on configured server succeeds (case-insensitive host)
        assert!(is_host_allowed_for_read_auth_with_proxy(
            &format!("https://myblossom.example.com:8443/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));
        // Different port or default port on configured :8443 server MUST be refused
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("https://myblossom.example.com:9443/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("https://myblossom.example.com/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));
        // Cleartext HTTP downgrade on configured clearnet server MUST be refused
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("http://myblossom.example.com:8443/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));

        // Legacy host-only consent entry maps strictly to https://<host>:443
        assert!(is_host_allowed_for_read_auth_with_proxy(
            &format!("https://CONSENTED.EXAMPLE.NET/{SAMPLE_SHA_LOWER}.jpg"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));
        assert!(is_host_allowed_for_read_auth_with_proxy(
            &format!("https://CONSENTED.EXAMPLE.NET:443/{SAMPLE_SHA_LOWER}.jpg"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("https://CONSENTED.EXAMPLE.NET:8080/{SAMPLE_SHA_LOWER}.jpg"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("http://consented.example.net/{SAMPLE_SHA_LOWER}.jpg"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));

        // Explicit origin consent entry matches only that scheme+host+port
        assert!(is_host_allowed_for_read_auth_with_proxy(
            &format!("https://alt-port.example.org:9443/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("https://alt-port.example.org/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));

        // .onion http:// allowed ONLY when Tor/SOCKS5 proxy is active
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("http://example123456.onion/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));
        assert!(is_host_allowed_for_read_auth_with_proxy(
            &format!("http://example123456.onion/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            true,
        ));
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("http://example123456.onion:8080/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            true,
        ));

        // Arbitrary unconsented feed host is strictly refused
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("https://untrusted-feed.example.org/{SAMPLE_SHA_LOWER}.png"),
            &configured,
            &consented,
            ReadAuthContext::PublicMedia,
            false,
        ));

        // PrivateEncrypted (Mostro/Marmot/Close Friends) is UNCONDITIONALLY refused
        // even when exact origin is in BOTH configured_servers AND consented_hosts!
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("https://myblossom.example.com:8443/{SAMPLE_SHA_LOWER}.bin"),
            &configured,
            &consented,
            ReadAuthContext::PrivateEncrypted,
            false,
        ));
        assert!(!is_host_allowed_for_read_auth_with_proxy(
            &format!("https://consented.example.net/{SAMPLE_SHA_LOWER}.bin"),
            &configured,
            &consented,
            ReadAuthContext::PrivateEncrypted,
            false,
        ));
    }

    #[test]
    fn read_auth_event_has_t_get_server_without_port_x_and_bounded_expiration() {
        let now = 1_750_000_000u64;
        let url = format!("https://Protected.CDN.Example:8443/{SAMPLE_SHA}.png");
        let builder = build_read_auth_event_builder(&url, SAMPLE_SHA, now).unwrap();
        let keys = Keys::generate();
        let event = builder.finalize(&keys).unwrap();

        assert_eq!(event.kind, Kind::BlossomAuth);
        assert_eq!(event.kind.as_u16(), 24242);

        let raw_tags: Vec<Vec<String>> = event.tags.iter().map(|t| t.as_slice().to_vec()).collect();
        assert!(raw_tags.contains(&vec!["t".to_string(), "get".to_string()]));
        assert!(
            raw_tags.contains(&vec![
                "server".to_string(),
                "protected.cdn.example".to_string()
            ]),
            "server tag must be lowercase host-only without port: {raw_tags:?}"
        );
        assert!(
            raw_tags.contains(&vec!["x".to_string(), SAMPLE_SHA_LOWER.to_string()]),
            "x tag must be lowercase 64-hex sha256: {raw_tags:?}"
        );

        let exp_val: u64 = raw_tags
            .iter()
            .find(|t| t.first().map(String::as_str) == Some("expiration"))
            .and_then(|t| t.get(1))
            .and_then(|v| v.parse().ok())
            .expect("expiration tag must be present");
        let ttl = exp_val.saturating_sub(now);
        assert!(
            (60..=120).contains(&ttl),
            "read-auth expiration TTL must be in 60..=120s, got {ttl}"
        );

        // Header encoding uses URL_SAFE_NO_PAD with `Nostr ` prefix
        let header = encode_bud11_auth_header_url_safe(&event).unwrap();
        let raw_hdr = header.to_str().unwrap();
        let token = raw_hdr
            .strip_prefix("Nostr ")
            .expect("Authorization header must start with 'Nostr '");
        assert!(
            !token.contains('+') && !token.contains('/') && !token.contains('='),
            "token must use URL_SAFE_NO_PAD encoding, got {token}"
        );
        let decoded = URL_SAFE_NO_PAD
            .decode(token.as_bytes())
            .expect("token must decode with URL_SAFE_NO_PAD");
        let parsed_event: Event =
            serde_json::from_slice(&decoded).expect("decoded payload must be valid event JSON");
        assert_eq!(parsed_event.id, event.id);
        assert_eq!(parsed_event.kind.as_u16(), 24242);
    }

    #[test]
    fn read_auth_event_rejects_invalid_sha256_and_cleartext_clearnet_http() {
        assert!(build_read_auth_event_builder("https://cdn.example/notasha", "deadbeef", 1_750_000_000).is_err());
        assert!(build_read_auth_event_builder_with_proxy(
            &format!("http://cdn.example/{SAMPLE_SHA_LOWER}.png"),
            SAMPLE_SHA_LOWER,
            1_750_000_000,
            false,
        )
        .is_err());
        assert!(build_read_auth_event_builder_with_proxy(
            &format!("http://example123456.onion/{SAMPLE_SHA_LOWER}.png"),
            SAMPLE_SHA_LOWER,
            1_750_000_000,
            false,
        )
        .is_err());
        // Proxied .onion succeeds and still emits host-only `["server", "<host>"]` tag per BUD-11.
        let onion_builder = build_read_auth_event_builder_with_proxy(
            &format!("http://Example123456.ONION/{SAMPLE_SHA_LOWER}.png"),
            SAMPLE_SHA_LOWER,
            1_750_000_000,
            true,
        )
        .expect("proxied .onion allowed");
        let keys = Keys::generate();
        let ev = onion_builder.finalize(&keys).unwrap();
        assert!(ev
            .tags
            .iter()
            .any(|t| t.as_slice() == ["server", "example123456.onion"]));
    }
}
