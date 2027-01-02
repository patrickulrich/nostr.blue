//! BUD-10 `blossom:` URI resolution.
//!
//! Content-addressed blob discovery per the Blossom URI schema: `xs` server
//! hints first (https preferred for bare domains), then `as`-authors' kind
//! 10063 server lists, then the user's configured servers. Verified URLs are
//! cached keyed by sha256 so the cache survives server flips, with a short
//! negative cache so dead URIs stay cheap (the resolver pattern).

use nostrblue_protocol::CompactSortExt;
use crate::utils::event::{imeta_fields, imeta_tags};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use nostr_blossom::bud03;
use nostr_blossom::bud10::BlossomUri;
use nostr_blossom::client::BlossomPaymentRequest;
use nostr_sdk::prelude::{Filter, Kind, PublicKey};
use nostr::types::Url;

use crate::platform::http::http_client;
use crate::stores::media::blossom_store::{
    self, get_servers, is_host_allowed_for_read_auth, normalize_read_auth_host, peek_servers,
    sign_read_auth_header, ReadAuthContext, KIND_USER_BLOSSOM_SERVERS,
};
use crate::stores::nostr_client;
use crate::platform::timestamp::now_secs;

/// How long a failed resolution stays memoized before re-probing.
const MISS_TTL_SECS: u64 = 30;
/// Maximum entries kept in `BLOSSOM_URL_CACHE` / `BLOSSOM_MISS_CACHE`.
const MAX_BLOSSOM_URI_CACHE_ENTRIES: usize = 1_000;

/// Verified working URL per blob hash: `sha256 -> (url, resolved_at)`.
/// Content-addressed (not URL-keyed) so entries survive server flips.
pub static BLOSSOM_URL_CACHE: LazyLock<Mutex<HashMap<String, (String, u64)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Negative cache: `sha256 -> failed_at` (short TTL, see `MISS_TTL_SECS` —
/// a brief outage must not permanently hide a blob).
static BLOSSOM_MISS_CACHE: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// What the renderer should do with a blob of a given file extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlossomMediaKind {
    Image,
    Video,
    Audio,
    File,
}

/// Classify a BUD-10 blob by its extension for renderer dispatch.
pub fn classify_extension(ext: &str) -> BlossomMediaKind {
    match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" | "avif" | "heic" => {
            BlossomMediaKind::Image
        }
        "mp4" | "webm" | "mov" | "mkv" | "m4v" | "avi" => BlossomMediaKind::Video,
        "mp3" | "wav" | "ogg" | "m4a" | "flac" | "opus" | "aac" => BlossomMediaKind::Audio,
        _ => BlossomMediaKind::File,
    }
}

/// True when the page itself is served over HTTPS (web builds only): plain
/// `http://` candidates would be blocked as mixed content, so they are
/// skipped entirely there. Native/desktop keeps them as a last resort.
pub fn is_https_page() -> bool {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_sys::window()
            .and_then(|w| w.location().protocol().ok())
            .is_some_and(|p| p.eq_ignore_ascii_case("https:"))
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        false
    }
}

/// Returns a cached working URL for the hash, unless the cached failure is
/// still within the miss TTL.
pub fn cached_url(sha256_hex: &str) -> Option<String> {
    let now = now_secs();
    {
        let misses = BLOSSOM_MISS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&failed_at) = misses.get(sha256_hex)
            && now.saturating_sub(failed_at) < MISS_TTL_SECS {
                return None;
            }
    }
    BLOSSOM_URL_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(sha256_hex)
        .map(|(url, _)| url.clone())
}

/// Record a verified working URL for the blob hash.
pub fn record_hit(sha256_hex: &str, url: &str) {
    let now = now_secs();
    {
        let mut cache = BLOSSOM_URL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= MAX_BLOSSOM_URI_CACHE_ENTRIES && !cache.contains_key(sha256_hex) {
            evict_oldest_url_entries(&mut cache, MAX_BLOSSOM_URI_CACHE_ENTRIES - 1);
        }
        cache.insert(sha256_hex.to_string(), (url.to_string(), now));
    }
    BLOSSOM_MISS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(sha256_hex);
}

/// Record that no server currently serves the blob (short-lived).
pub fn record_miss(sha256_hex: &str) {
    let now = now_secs();
    let mut cache = BLOSSOM_MISS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, failed_at| now.saturating_sub(*failed_at) < MISS_TTL_SECS);
    if cache.len() >= MAX_BLOSSOM_URI_CACHE_ENTRIES && !cache.contains_key(sha256_hex) {
        let excess = cache.len() + 1 - MAX_BLOSSOM_URI_CACHE_ENTRIES;
        let mut by_age: Vec<(String, u64)> =
            cache.iter().map(|(k, &ts)| (k.clone(), ts)).collect();
        by_age.sort_compact_by_key(|(_, ts)| *ts);
        for (k, _) in by_age.into_iter().take(excess) {
            cache.remove(&k);
        }
    }
    cache.insert(sha256_hex.to_string(), now);
}

fn evict_oldest_url_entries(cache: &mut HashMap<String, (String, u64)>, target_len: usize) {
    if cache.len() <= target_len {
        return;
    }
    if target_len == 0 {
        cache.clear();
        return;
    }
    let excess = cache.len() - target_len;
    let mut by_age: Vec<(String, u64)> =
        cache.iter().map(|(k, (_, ts))| (k.clone(), *ts)).collect();
    by_age.sort_compact_by_key(|(_, ts)| *ts);
    for (k, _) in by_age.into_iter().take(excess) {
        cache.remove(&k);
    }
}

/// Trim Blossom URI caches under memory pressure.
pub fn trim_caches(max_url_entries: usize) {
    let now = now_secs();
    {
        let mut urls = BLOSSOM_URL_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        evict_oldest_url_entries(&mut urls, max_url_entries);
    }
    let mut misses = BLOSSOM_MISS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if max_url_entries == 0 {
        misses.clear();
    } else {
        misses.retain(|_, failed_at| now.saturating_sub(*failed_at) < MISS_TTL_SECS);
    }
}

/// Clear all Blossom URI resolution caches (used on logout and critical memory trim).
pub fn clear_caches() {
    BLOSSOM_URL_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    BLOSSOM_MISS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn parse_server_url(s: &str) -> Option<Url> {
    let candidate = if s.contains("://") {
        s.to_string()
    } else {
        format!("https://{s}/")
    };
    Url::parse(&candidate).ok()
}

/// Phase-1 candidates: `xs` hints in URI order, then the user's configured
/// servers as fallback (BUD-10 resolution strategy). Bare domains get https
/// only (http would be mixed content on the web build and is rarely useful).
pub fn initial_candidates(uri: &BlossomUri) -> Vec<String> {
    initial_candidates_with(uri, &get_servers())
}

/// Whether `url` is a safe remote Blossom URL (public host, no embedded
/// credentials, `https://` or public `http://` when allowed, `.onion`
/// gated on an active native Tor/SOCKS5 proxy for both `http://` and `https://`).
pub fn is_safe_remote_blossom_url(url: &Url) -> bool {
    if is_https_page() && url.scheme() != "https" {
        return false;
    }
    if url
        .host_str()
        .is_some_and(crate::platform::http::is_onion_host)
        && !crate::platform::http::is_proxy_active()
    {
        return false;
    }
    crate::platform::http::validate_media_download_url(url.as_str(), true).is_ok()
}

/// Whether `raw` points exclusively to the explicitly enabled local Blossom
/// cache daemon (`http://127.0.0.1:24242/...`).
pub fn is_allowed_local_cache_url(raw: &str) -> bool {
    if !crate::stores::media::blossom_store::is_local_cache_available() {
        return false;
    }
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };
    parsed.scheme() == "http"
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.host_str() == Some("127.0.0.1")
        && parsed.port() == Some(24242)
}

/// Pure core of [`initial_candidates`] (no signal reads — unit-testable).
pub fn initial_candidates_with(uri: &BlossomUri, fallback_servers: &[String]) -> Vec<String> {
    let mut healthy = Vec::with_capacity(fallback_servers.len());
    let mut offline = Vec::new();
    for s in fallback_servers {
        if crate::stores::media::blossom_store::servers::is_server_known_offline(s) {
            offline.push(s);
        } else {
            healthy.push(s);
        }
    }
    let fallback = healthy
        .into_iter()
        .chain(offline)
        .filter_map(|s| parse_server_url(s));
    let mut urls: Vec<String> = uri
        .candidate_urls([], fallback)
        .into_iter()
        .filter(is_safe_remote_blossom_url)
        .map(|u| u.to_string())
        .collect();
    if crate::stores::media::blossom_store::is_local_cache_available() {
        // Filter untrusted xs= hints before forwarding them to the local cache
        // daemon so a remote note cannot coax 127.0.0.1:24242 into SSRFing LAN hosts.
        let xs: Vec<String> = uri
            .servers
            .iter()
            .filter(|s| parse_server_url(s).is_some_and(|u| is_safe_remote_blossom_url(&u)))
            .cloned()
            .collect();
        let authors: Vec<String> = uri.authors.iter().map(|a| a.to_hex()).collect();
        let ext = (!uri.extension.is_empty()).then_some(uri.extension.as_str());
        if let Some(local_url) = crate::stores::media::blossom_store::build_local_cache_url(
            &uri.sha256.to_string(),
            ext,
            &xs,
            &authors,
        ) {
            urls.insert(0, local_url);
        }
    }
    dedup_preserving_order(urls)
}

/// Phase-2 candidates: append the `as`-authors' kind 10063 servers (fetched
/// lazily only when phase 1 is exhausted, to avoid extra relay REQs).
pub fn candidates_with_authors(uri: &BlossomUri, author_servers: &[Url]) -> Vec<String> {
    candidates_with_authors_with(uri, author_servers, &get_servers())
}

/// Pure core of [`candidates_with_authors`] (no signal reads).
pub fn candidates_with_authors_with(
    uri: &BlossomUri,
    author_servers: &[Url],
    fallback_servers: &[String],
) -> Vec<String> {
    let existing = initial_candidates_with(uri, fallback_servers);
    let fallback = fallback_servers
        .iter()
        .filter_map(|s| parse_server_url(s));
    let mut all = existing;
    for url in uri.candidate_urls(author_servers.iter().cloned(), fallback) {
        if is_safe_remote_blossom_url(&url) {
            let s = url.to_string();
            if !all.contains(&s) {
                all.push(s);
            }
        }
    }
    all
}

/// Dedup while keeping first occurrences (candidate order is meaningful).
fn dedup_preserving_order(urls: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    urls.into_iter()
        .filter(|u| seen.insert(u.clone()))
        .collect()
}

/// Fetch a pubkey's kind 10063 (BUD-03) Blossom server list: SDK database
/// first, then the readiness-gated fetch facade. Best effort — errors just
/// yield an empty list (the caller falls through to configured servers).
pub async fn fetch_author_servers(pubkey: &PublicKey) -> Vec<Url> {
    let filter = Filter::new()
        .author(*pubkey)
        .kind(Kind::from(KIND_USER_BLOSSOM_SERVERS))
        .limit(1);
    // DB-first, mirroring `blossom_store::fetch_user_servers`.
    if let Some(client) = nostr_client::get_client()
        && let Ok(events) = client.database().query(filter.clone()).await {
            for event in events {
                let urls: Vec<Url> = bud03::server_urls(&event)
                    .into_iter()
                    .filter(is_safe_remote_blossom_url)
                    .collect();
                if !urls.is_empty() {
                    return urls;
                }
            }
        }
    match nostr_client::fetch(filter, nostr_client::FetchProfile::Fast).await {
        Ok(events) => events
            .iter()
            .find_map(|e| {
                let urls: Vec<Url> = bud03::server_urls(e)
                    .into_iter()
                    .filter(is_safe_remote_blossom_url)
                    .collect();
                (!urls.is_empty()).then_some(urls)
            })
            .unwrap_or_default(),
        Err(e) => {
            log::debug!("kind 10063 fetch failed for {}: {e}", pubkey.to_hex());
            Vec::new()
        }
    }
}

/// Outcome of probing one candidate URL with `HEAD /<sha256>.<ext>` (BUD-01).
#[derive(Debug, Clone)]
pub enum ProbeOutcome {
    /// 200 OK — the server has the blob. `size_matches` is false when a
    /// readable `Content-Length` disagreed with the URI's `sz` (a mirror
    /// serving the wrong bytes), in which case the caller must skip it.
    Available { size_matches: bool },
    /// Definitively absent (404/410).
    NotFound,
    /// 402: the server wants payment. Requests may be empty on the web when
    /// the server did not expose the `X-*` payment headers cross-origin.
    PaymentRequired {
        requests: Vec<BlossomPaymentRequest>,
        reason: Option<String>,
    },
    /// Anything else (5xx, network error, CORS refusal): inconclusive.
    Unknown(String),
}

/// Best-effort `HEAD` probe of a candidate blob URL. On the web this is
/// subject to CORS (BUD-01 requires `Access-Control-Allow-Origin`; the
/// payment headers additionally need `Access-Control-Expose-Headers`), so
/// treat `Unknown` as "try anyway / try next", never as proof of absence.
pub async fn head_probe(url: &str, expected_size: Option<u64>) -> ProbeOutcome {
    let parsed_url = match Url::parse(url) {
        Ok(u) => u,
        Err(_) => {
            return ProbeOutcome::Unknown("Blocked private or invalid Blossom URL".to_string());
        }
    };
    let is_local_cache = is_allowed_local_cache_url(url);
    let allowed = is_local_cache || is_safe_remote_blossom_url(&parsed_url);
    if !allowed {
        return ProbeOutcome::Unknown("Blocked private or invalid Blossom URL".to_string());
    }
    #[cfg(not(target_arch = "wasm32"))]
    let resp = if is_local_cache {
        let client = match http_client() {
            Ok(c) => c,
            Err(e) => return ProbeOutcome::Unknown(format!("http client: {e}")),
        };
        match crate::platform::http::send_with_timeout(client.head(url), "probe blossom blob")
            .await
        {
            Ok(r) => r,
            Err(e) => return ProbeOutcome::Unknown(e),
        }
    } else if let Some(sha256) = bud03::extract_sha256(parsed_url.path()) {
        match blossom_store::transfer::send_blossom_request_pinned_redirects(
            reqwest::Method::HEAD,
            parsed_url,
            reqwest::header::HeaderMap::new(),
            sha256,
            nostr_blossom::client::BLOB_PROBE_TIMEOUT,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return ProbeOutcome::Unknown(e),
        }
    } else {
        let client = match blossom_store::transfer::blossom_http_client_for_url(
            &parsed_url,
            nostr_blossom::client::BLOB_PROBE_TIMEOUT,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => return ProbeOutcome::Unknown(e),
        };
        match crate::platform::http::send_with_timeout(
            client.head(parsed_url.as_str()),
            "probe blossom blob",
        )
        .await
        {
            Ok(r) => r,
            Err(e) => return ProbeOutcome::Unknown(e),
        }
    };
    #[cfg(target_arch = "wasm32")]
    let resp = {
        let client = match http_client() {
            Ok(c) => c,
            Err(e) => return ProbeOutcome::Unknown(format!("http client: {e}")),
        };
        match crate::platform::http::send_with_timeout(client.head(url), "probe blossom blob")
            .await
        {
            Ok(r) => r,
            Err(e) => return ProbeOutcome::Unknown(e),
        }
    };
    let status = resp.status();
    if status.is_success() {
        let size_matches = match expected_size {
            Some(expected) => resp
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .is_none_or(|len| len == expected),
            // No `sz` in the URI — nothing to check. (Content-Length may be
            // unreadable cross-origin; that maps to `None` here, not a fail.)
            None => true,
        };
        return ProbeOutcome::Available { size_matches };
    }
    match status.as_u16() {
        404 | 410 => ProbeOutcome::NotFound,
        402 => {
            // nostr.blue: delegate to the vendored BUD-07 parser so this
            // copy cannot drift from the client's — only X-Cashu/X-Lightning
            // are payment methods; X-Reason comes back separately. The empty
            // requests list stays tolerated (unlike the vendored preflight):
            // on the web, CORS may hide the X-* payment headers entirely, so
            // "402 but no readable methods" is still a PaymentRequired-ish
            // outcome the caller treats as a paid server.
            let (requests, reason) =
                nostr_blossom::client::parse_payment_request_headers(resp.headers());
            ProbeOutcome::PaymentRequired {
                requests,
                reason: reason.as_deref().map(sanitize_server_text),
            }
        }
        code => ProbeOutcome::Unknown(format!("HTTP {code}")),
    }
}

/// Server-controlled text (X-Reason) is display-only per BUD-05/12; replace
/// control characters (including RTL/bidi overrides used to spoof dialogs)
/// with spaces and clamp the length before rendering.
pub fn sanitize_server_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(200).collect()
}

/// Maximum size for a reactive BUD-11 `t=get` read-auth media blob fetch (25 MiB).
const MAX_READ_AUTH_BLOB_BYTES: usize = 25 * 1024 * 1024;

/// Outcome of a strictly reactive BUD-11 `401` `t=get` read-auth fetch attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadAuthFetchOutcome {
    /// Server responded `200 OK` with SHA-256-verified bytes and a safe MIME type.
    Loaded { bytes: Vec<u8>, mime_type: String },
    /// Server responded `401 Unauthorized`, and the host is neither in the user's
    /// configured Blossom servers (`kind:10063`) nor in `SETTINGS.blossom_read_auth_hosts`.
    /// UI surfaces an explicit per-host consent action before signing any auth event.
    NeedsConsent {
        host: String,
        url: String,
        sha256: String,
    },
    /// Server responded `401 Unauthorized` on an allowed host, but no active signer
    /// is attached (logged out or read-only session).
    SignerRequired { host: String },
    /// URL did not return `401`, lacked a 64-hex SHA-256, or context disallows read-auth.
    NotApplicable,
    /// Authenticated retry failed (non-2xx, size cap, hash mismatch, or network error).
    Failed(String),
}

fn infer_safe_image_mime(content_type: Option<&str>, url: &str) -> String {
    if let Some(raw_ct) = content_type {
        let base = raw_ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if base.starts_with("image/")
            && base.len() <= 64
            && base
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'+' | b'.'))
        {
            return base;
        }
    }
    if let Ok(parsed) = Url::parse(url)
        && let Some(ext) = parsed
            .path_segments()
            .and_then(|mut s| s.next_back())
            .and_then(|seg| seg.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()))
    {
        return match ext.as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "avif" => "image/avif",
            "bmp" => "image/bmp",
            "svg" => "image/svg+xml",
            _ => "application/octet-stream",
        }
        .to_string();
    }
    "application/octet-stream".to_string()
}

fn peek_consented_read_auth_hosts() -> Vec<String> {
    use crate::stores::ui::settings_store::{AppSettingsStoreExt, SETTINGS};
    use dioxus::prelude::ReadableExt;

    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    SETTINGS
        .resolve()
        .blossom_read_auth_hosts()
        .peek()
        .clone()
}

/// Strictly reactive BUD-11 `401` `t=get` read-auth fallback for Blossom blob URLs.
///
/// NEVER sends `Authorization` preemptively:
/// 1. Refuses unconditionally for [`ReadAuthContext::PrivateEncrypted`].
/// 2. Requires a safe remote Blossom URL and a valid 64-hex SHA-256 hash.
/// 3. Performs an unauthenticated `HEAD` (or `GET` only if `405`) probe and proceeds
///    ONLY when `401 Unauthorized` is observed.
/// 4. Enforces [`is_host_allowed_for_read_auth`] against configured Blossom servers
///    (`kind:10063`) and `SETTINGS.blossom_read_auth_hosts`; non-consented hosts
///    return [`ReadAuthFetchOutcome::NeedsConsent`] instead of signing silently.
/// 5. Signs a scoped `kind:24242` event (`t=get`, host-only `server`, `x`, 90s
///    `expiration`, `URL_SAFE_NO_PAD`) and verifies SHA-256 on downloaded bytes.
pub async fn try_reactive_read_auth_fetch(
    url: &str,
    expected_sha256: Option<&str>,
    context: ReadAuthContext,
) -> ReadAuthFetchOutcome {
    if context == ReadAuthContext::PrivateEncrypted {
        return ReadAuthFetchOutcome::NotApplicable;
    }
    let Ok(parsed_url) = Url::parse(url.trim()) else {
        return ReadAuthFetchOutcome::NotApplicable;
    };
    if !is_safe_remote_blossom_url(&parsed_url)
        || !blossom_store::auth::is_valid_read_auth_transport_url(parsed_url.as_str())
    {
        return ReadAuthFetchOutcome::NotApplicable;
    }
    let sha256 = expected_sha256
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .or_else(|| {
            bud03::extract_sha256(parsed_url.path()).map(|h| h.to_string().to_ascii_lowercase())
        });
    let Some(sha256) = sha256 else {
        return ReadAuthFetchOutcome::NotApplicable;
    };
    let Some(host) = normalize_read_auth_host(parsed_url.as_str()) else {
        return ReadAuthFetchOutcome::NotApplicable;
    };

    #[cfg(not(target_arch = "wasm32"))]
    let client = match blossom_store::transfer::blossom_http_client_for_url(
        &parsed_url,
        crate::platform::http::REQUEST_TIMEOUT,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => return ReadAuthFetchOutcome::Failed(format!("http client: {e}")),
    };
    #[cfg(target_arch = "wasm32")]
    let client = match http_client() {
        Ok(c) => c,
        Err(e) => return ReadAuthFetchOutcome::Failed(format!("http client: {e}")),
    };

    // Step 1: Strictly reactive unauthenticated probe to confirm 401 Unauthorized.
    let probe_status = match crate::platform::http::send_with_timeout(
        client.head(parsed_url.as_str()),
        "probe blossom 401 status",
    )
    .await
    {
        Ok(resp) if resp.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED => {
            match crate::platform::http::send_with_timeout(
                client.get(parsed_url.as_str()),
                "probe blossom 401 status via get",
            )
            .await
            {
                Ok(get_resp) => get_resp.status(),
                Err(_) => return ReadAuthFetchOutcome::NotApplicable,
            }
        }
        Ok(resp) => resp.status(),
        Err(_) => return ReadAuthFetchOutcome::NotApplicable,
    };

    if probe_status != reqwest::StatusCode::UNAUTHORIZED {
        return ReadAuthFetchOutcome::NotApplicable;
    }

    // Step 2: Policy check — configured Blossom servers or explicitly consented origins only.
    let configured_servers = peek_servers();
    let consented_hosts = peek_consented_read_auth_hosts();
    if !is_host_allowed_for_read_auth(
        parsed_url.as_str(),
        &configured_servers,
        &consented_hosts,
        context,
    ) {
        return ReadAuthFetchOutcome::NeedsConsent {
            host,
            url: parsed_url.to_string(),
            sha256,
        };
    }

    // Step 3: Sign strictly scoped BUD-11 `t=get` token and fetch verified bytes
    // with HTTP redirects disabled (`Policy::none()` on native; `RequestRedirect::Manual`
    // rejecting 3xx/`opaqueredirect` on WASM) so signed tokens never leak cross-origin.
    if nostr_client::get_signer().is_none() {
        return ReadAuthFetchOutcome::SignerRequired { host };
    }
    let auth_header = match sign_read_auth_header(parsed_url.as_str(), &sha256).await {
        Ok(h) => h,
        Err(e) => return ReadAuthFetchOutcome::Failed(e),
    };

    #[cfg(not(target_arch = "wasm32"))]
    let (content_type, bytes) = {
        let req = client
            .get(parsed_url.as_str())
            .header(reqwest::header::AUTHORIZATION, auth_header);
        let resp =
            match crate::platform::http::send_with_timeout(req, "fetch blossom blob with read auth")
                .await
            {
                Ok(r) => r,
                Err(e) => return ReadAuthFetchOutcome::Failed(e),
            };
        if !resp.status().is_success() {
            return ReadAuthFetchOutcome::Failed(format!("HTTP {}", resp.status()));
        }
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let b = match crate::platform::http::read_response_bytes_bounded(
            resp,
            MAX_READ_AUTH_BLOB_BYTES,
        )
        .await
        {
            Ok(b) => b,
            Err(e) => return ReadAuthFetchOutcome::Failed(e),
        };
        (ct, b)
    };
    #[cfg(target_arch = "wasm32")]
    let (content_type, bytes) = {
        let mut hdrs = reqwest::header::HeaderMap::new();
        hdrs.insert(reqwest::header::AUTHORIZATION, auth_header);
        let (status, resp_headers, b) = match nostr_blossom::client::fetch_no_redirect_bounded(
            reqwest::Method::GET,
            parsed_url.clone(),
            hdrs,
            Some(crate::platform::http::REQUEST_TIMEOUT),
            MAX_READ_AUTH_BLOB_BYTES as u64,
        )
        .await
        {
            Ok(res) => res,
            Err(e) => return ReadAuthFetchOutcome::Failed(e.to_string()),
        };
        if !status.is_success() {
            return ReadAuthFetchOutcome::Failed(format!("HTTP {status}"));
        }
        let ct = resp_headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        (ct, b)
    };
    let actual_sha = blossom_store::calculate_sha256(&bytes);
    if !actual_sha.eq_ignore_ascii_case(&sha256) {
        return ReadAuthFetchOutcome::Failed(format!(
            "SHA-256 mismatch (expected {sha256}, got {actual_sha})"
        ));
    }
    let mime_type = infer_safe_image_mime(content_type.as_deref(), parsed_url.as_str());
    ReadAuthFetchOutcome::Loaded { bytes, mime_type }
}

/// Extract blob hashes worth reporting from a note (BUD-09): `imeta` URL
/// fields, `blossom:` URIs, and any 64-hex path segment in a content URL.
pub fn extract_blob_hashes(event: &nostr::event::Event) -> Vec<String> {
    let mut hashes = Vec::new();
    for (_, url) in imeta_tags(event).flat_map(imeta_fields).filter(|(key, _)| *key == "url") {
        if let Some(hash) = bud03::extract_sha256(url) {
            hashes.push(hash.to_string());
        }
    }
    for token in crate::utils::content_parser::parse_content(&event.content, &event.tags) {
        if let crate::utils::content_parser::ContentToken::BlossomUri(uri) = token {
            hashes.push(uri.sha256.to_string());
        }
    }
    let mut seen = std::collections::HashSet::new();
    hashes
        .into_iter()
        .filter(|h| seen.insert(h.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553";

    #[test]
    fn classifies_extensions() {
        assert_eq!(classify_extension("jpg"), BlossomMediaKind::Image);
        assert_eq!(classify_extension("AVIF"), BlossomMediaKind::Image);
        assert_eq!(classify_extension("mp4"), BlossomMediaKind::Video);
        assert_eq!(classify_extension("opus"), BlossomMediaKind::Audio);
        assert_eq!(classify_extension("pdf"), BlossomMediaKind::File);
        assert_eq!(classify_extension("bin"), BlossomMediaKind::File);
    }

    #[test]
    fn initial_candidates_prefer_xs_order_then_https() {
        let uri: BlossomUri = format!("blossom:{HASH}.png?xs=a.example&xs=b.example")
            .parse()
            .unwrap();
        let candidates = initial_candidates_with(&uri, &["https://fallback.example".to_string()]);
        // Native (non-https page): each bare hint expands to https then http.
        assert_eq!(candidates[0], format!("https://a.example/{HASH}.png"));
        assert_eq!(candidates[1], format!("http://a.example/{HASH}.png"));
        assert_eq!(candidates[2], format!("https://b.example/{HASH}.png"));
        assert!(
            candidates.contains(&format!("https://fallback.example/{HASH}.png")),
            "configured fallbacks must be appended: {candidates:?}"
        );
    }

    #[test]
    fn scheme_hint_is_used_verbatim() {
        let uri: BlossomUri = format!("blossom:{HASH}.png?xs=http%3A%2F%2Fplain.example")
            .parse()
            .unwrap();
        // Percent-encoded scheme survives as a URL and is used as-is.
        let candidates = initial_candidates_with(&uri, &[]);
        assert!(candidates.contains(&format!("http://plain.example/{HASH}.png")));
    }

    #[test]
    fn candidates_dedup_across_phases() {
        let uri: BlossomUri = format!("blossom:{HASH}.png?xs=a.example").parse().unwrap();
        let author = Url::parse("https://a.example").unwrap();
        let candidates = candidates_with_authors_with(
            &uri,
            std::slice::from_ref(&author),
            &["https://fallback.example".to_string()],
        );
        assert_eq!(
            candidates
                .iter()
                .filter(|c| *c == &format!("https://a.example/{HASH}.png"))
                .count(),
            1
        );
    }

    #[test]
    fn sanitizes_reason_control_chars() {
        // Bidi override and control chars become spaces (word boundaries
        // preserved), whitespace collapses, length clamps.
        assert_eq!(sanitize_server_text("ok\u{202e}evil"), "ok evil");
        assert_eq!(sanitize_server_text("a\n\u{7}b   c"), "a b c");
        assert_eq!(sanitize_server_text(&"x".repeat(300)).len(), 200);
    }

    #[test]
    fn initial_candidates_reject_private_and_loopback_xs_hints() {
        let uri: BlossomUri = format!(
            "blossom:{HASH}.png?xs=127.0.0.1&xs=169.254.169.254&xs=http%3A%2F%2Flocalhost%3A8080&xs=10.0.0.1&xs=%5B64%3Aff9b%3A%3A127.0.0.1%5D&xs=a.example"
        )
        .parse()
        .unwrap();
        let candidates = initial_candidates_with(&uri, &[]);
        assert!(
            candidates.iter().all(|u| u.contains("a.example")),
            "private/loopback xs hints must be filtered out: {candidates:?}"
        );
        assert!(!candidates.is_empty());
    }

    #[test]
    fn extracts_hashes_from_imeta_and_blossom_uris() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        let keys = nostr::key::Keys::generate();
        let content = format!("pic blossom:{HASH}.jpg?xs=cdn.example&sz=1");
        let builder = EventBuilder::new(nostr::event::Kind::TextNote, content.clone()).tags(vec![
            Tag::custom(
                "imeta",
                vec![format!("url https://other.example/{HASH}.png")],
            ),
        ]);
        let event = builder.finalize(&keys).unwrap();
        assert_eq!(extract_blob_hashes(&event), vec![HASH.to_string()]);
    }

    #[test]
    fn infer_safe_image_mime_rejects_non_image_content_types() {
        assert_eq!(
            infer_safe_image_mime(Some("image/webp; charset=utf-8"), "https://cdn.example/a"),
            "image/webp"
        );
        // Hostile text/html Content-Type falls back to extension / octet-stream
        assert_eq!(
            infer_safe_image_mime(Some("text/html"), &format!("https://cdn.example/{HASH}.png")),
            "image/png"
        );
        assert_eq!(
            infer_safe_image_mime(Some("application/javascript"), &format!("https://cdn.example/{HASH}")),
            "application/octet-stream"
        );
    }

    #[tokio::test]
    async fn reactive_read_auth_refuses_private_encrypted_context_before_network() {
        let outcome = try_reactive_read_auth_fetch(
            &format!("https://media.example.com/{HASH}.png"),
            Some(HASH),
            ReadAuthContext::PrivateEncrypted,
        )
        .await;
        assert_eq!(outcome, ReadAuthFetchOutcome::NotApplicable);
    }

    #[tokio::test]
    async fn reactive_read_auth_refuses_cleartext_http_and_unproxied_onion_before_network() {
        for blocked in [
            format!("http://media.example.com/{HASH}.png"),
            format!("http://example123456.onion/{HASH}.png"),
            format!("https://example123456.onion/{HASH}.png"),
        ] {
            let outcome =
                try_reactive_read_auth_fetch(&blocked, Some(HASH), ReadAuthContext::PublicMedia)
                    .await;
            assert_eq!(
                outcome,
                ReadAuthFetchOutcome::NotApplicable,
                "reactive read-auth must refuse {blocked} before network"
            );
        }
        assert!(
            !is_safe_remote_blossom_url(&Url::parse(&format!("https://example123456.onion/{HASH}.png")).unwrap()),
            "unproxied https://*.onion must be blocked by is_safe_remote_blossom_url"
        );
        assert!(
            !is_safe_remote_blossom_url(&Url::parse(&format!("http://example123456.onion/{HASH}.png")).unwrap()),
            "unproxied http://*.onion must be blocked by is_safe_remote_blossom_url"
        );
    }
}
