use crate::stores::relay::RelayDisplayInfo;
use crate::stores::relay::{self, DEFAULT_RELAYS};
use crate::stores::relay::signals::{RelayPoolStoreStoreExt, RELAY_POOL};
use dioxus::prelude::ReadableExt;
use nostr::types::url::RelayUrl;
use std::collections::HashSet;
use url::Url;

pub fn default_relay_urls() -> Vec<RelayUrl> {
    DEFAULT_RELAYS
        .iter()
        .filter_map(|url| RelayUrl::parse(url).ok())
        .collect()
}

/// A relay URL whose host is a public internet host. The rules are the
/// canonical ones in [`crate::utils::validation::is_public_host`] (the union
/// of the two blocklists that used to live here and there).
pub fn is_public_relay_url(url: &str) -> bool {
    if crate::stores::relay::e2e_override::is_active_e2e_relay_url(url) {
        return true;
    }
    Url::parse(url).is_ok_and(|parsed| crate::utils::validation::is_public_host(&parsed))
}

pub fn configured_write_relay_urls() -> Vec<RelayUrl> {
    let filter_relay_urls = |relay_urls: Vec<String>| -> Vec<RelayUrl> {
        let mut relay_urls: Vec<RelayUrl> = relay_urls
            .into_iter()
            .filter(|url| is_public_relay_url(url) && !relay::is_relay_blocked(url))
            .filter_map(|url| RelayUrl::parse(&url).ok())
            .collect();
        relay_urls.truncate(5);
        relay_urls
    };

    let relay_urls = filter_relay_urls(relay::get_write_relays());
    if relay_urls.is_empty() {
        let mut relay_urls = default_relay_urls()
            .into_iter()
            .filter(|relay_url| !relay::is_relay_blocked(relay_url.as_str()))
            .collect::<Vec<_>>();
        relay_urls.truncate(5);
        return relay_urls;
    }

    relay_urls
}

pub fn encode_relay_route_id(url: &str) -> String {
    urlencoding::encode(url).into_owned()
}

pub fn decode_relay_route_id(id: &str) -> Result<String, String> {
    let decoded = urlencoding::decode(id)
        .map_err(|e| format!("Invalid relay route id: {}", e))?
        .into_owned();
    RelayUrl::parse(&decoded)
        .map_err(|e| format!("Invalid relay URL: {}", e))
        .map(|url| url.to_string())
}

fn http_url_to_relay_url(http_url: &str) -> Option<String> {
    let mut parsed = Url::parse(http_url.trim()).ok()?;
    match parsed.scheme() {
        "https" => parsed.set_scheme("wss").ok()?,
        "http" => parsed.set_scheme("ws").ok()?,
        _ => return None,
    }
    Some(parsed.to_string())
}

fn is_blocked_relay_any(relay_url: &str) -> bool {
    RelayUrl::parse(relay_url)
        .is_ok_and(|u| crate::services::admission_policy::is_blocked_relay(&u))
        || relay::is_relay_blocked(relay_url)
}

fn is_allowed_local_or_e2e_relay(relay_url: &str) -> bool {
    crate::stores::relay::e2e_override::is_active_e2e_relay_url(relay_url)
        || crate::services::admission_policy::is_configured_local_relay(relay_url)
}

/// Validate a NIP-11 HTTP(S) target URL before issuing an outbound request.
/// Returns `(parsed_url, is_local_or_e2e)`.
fn validate_nip11_http_url(url: &str) -> Result<(Url, bool), String> {
    let ws_equiv = http_url_to_relay_url(url);
    if let Some(ref ws) = ws_equiv
        && is_blocked_relay_any(ws)
    {
        return Err("Relay is blocked".to_string());
    }
    let is_local_or_e2e = ws_equiv
        .as_deref()
        .is_some_and(is_allowed_local_or_e2e_relay);
    if is_local_or_e2e {
        let parsed = crate::platform::http::validate_user_configured_url(url, true)?;
        if parsed
            .host_str()
            .is_some_and(crate::platform::http::is_onion_host)
            && !crate::stores::nostr_client::is_native_proxy_configured()
            && !crate::platform::http::is_proxy_active()
        {
            return Err("Tor/SOCKS5 proxy required for .onion NIP-11 fetch".to_string());
        }
        return Ok((parsed, true));
    }
    let allow_onion = cfg!(not(target_arch = "wasm32"));
    let parsed = crate::platform::http::validate_outbound_url(url, allow_onion)?;
    if parsed
        .host_str()
        .is_some_and(crate::platform::http::is_onion_host)
        && !crate::stores::nostr_client::is_native_proxy_configured()
        && !crate::platform::http::is_proxy_active()
    {
        return Err("Tor/SOCKS5 proxy required for .onion NIP-11 fetch".to_string());
    }
    Ok((parsed, false))
}

pub fn relay_http_url(relay_url: &str) -> Result<String, String> {
    let mut url = Url::parse(relay_url.trim()).map_err(|e| format!("Invalid relay URL: {}", e))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Embedded credentials in relay URL are not allowed".to_string());
    }
    if is_blocked_relay_any(relay_url) {
        return Err("Relay is blocked".to_string());
    }
    let is_onion = url
        .host_str()
        .is_some_and(crate::platform::http::is_onion_host);
    let is_local_or_e2e = is_allowed_local_or_e2e_relay(relay_url);

    if is_onion {
        if !crate::stores::nostr_client::is_native_proxy_configured() {
            return Err("Tor/SOCKS5 proxy required for .onion NIP-11 fetch".to_string());
        }
        match url.scheme() {
            "wss" => url
                .set_scheme("https")
                .map_err(|_| "Failed to convert relay URL to HTTPS".to_string())?,
            "ws" => url
                .set_scheme("http")
                .map_err(|_| "Failed to convert relay URL to HTTP".to_string())?,
            scheme => return Err(format!("Unsupported relay scheme: {}", scheme)),
        }
        return Ok(url.to_string());
    }

    if is_local_or_e2e {
        match url.scheme() {
            "wss" => url
                .set_scheme("https")
                .map_err(|_| "Failed to convert relay URL to HTTPS".to_string())?,
            "ws" => url
                .set_scheme("http")
                .map_err(|_| "Failed to convert relay URL to HTTP".to_string())?,
            scheme => return Err(format!("Unsupported relay scheme: {}", scheme)),
        }
        nostrblue_protocol::validation::validate_user_configured_http_url(url.as_str(), false)?;
        return Ok(url.to_string());
    }

    match url.scheme() {
        "wss" => {
            if !is_public_relay_url(relay_url) {
                return Err("Private or local relay addresses are not allowed".to_string());
            }
            url.set_scheme("https")
                .map_err(|_| "Failed to convert relay URL to HTTPS".to_string())?;
        }
        "ws" => {
            return Err("Cleartext ws:// NIP-11 fetch is not allowed for public relays".to_string());
        }
        scheme => return Err(format!("Unsupported relay scheme: {}", scheme)),
    }
    Ok(url.to_string())
}

pub fn upgrade_to_secure_relay_url(url: &str) -> String {
    if crate::stores::relay::e2e_override::is_active_e2e_relay_url(url) {
        return url.to_string();
    }
    if let Ok(parsed) = Url::parse(url)
        && parsed
            .host_str()
            .is_some_and(crate::platform::http::is_onion_host)
    {
        return url.to_string();
    }
    if let Some(stripped) = url.strip_prefix("ws://") {
        format!("wss://{}", stripped)
    } else {
        url.to_string()
    }
}

pub fn normalize_known_relay_url(url: &str) -> String {
    nostr::types::url::Url::parse(url)
        .map(|parsed| parsed.to_string())
        .unwrap_or_else(|_| url.to_string())
}

/// Compact display label for a relay URL: host (with port, path), scheme
/// stripped. Falls back to the raw string when unparseable.
pub fn display_relay_url(url: &str) -> String {
    if let Ok(parsed) = nostr::types::url::Url::parse(url) {
        let host = parsed.host_str().unwrap_or(url);
        let host_with_port = match parsed.port() {
            Some(port) => format!("{}:{}", host, port),
            None => host.to_string(),
        };
        if (parsed.scheme() == "wss" || parsed.scheme() == "ws") && parsed.path() == "/" {
            host_with_port
        } else {
            format!("{}{}", host_with_port, parsed.path())
        }
    } else {
        url.to_string()
    }
}

fn collect_vanish_relay_urls_from_sources(
    general_relays: impl IntoIterator<Item = String>,
    dm_relays: impl IntoIterator<Item = String>,
    search_relays: impl IntoIterator<Item = String>,
    local_relays: impl IntoIterator<Item = String>,
    broadcast_relays: impl IntoIterator<Item = String>,
    blocked_relays: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let blocked_relays: HashSet<String> = blocked_relays
        .into_iter()
        .map(|url| normalize_known_relay_url(&url))
        .collect();
    let mut seen = HashSet::new();
    let mut collected = Vec::new();
    let mut extend_unique = |urls: Vec<String>| {
        for url in urls {
            let normalized = normalize_known_relay_url(&url);
            if blocked_relays.contains(&normalized) || !seen.insert(normalized.clone()) {
                continue;
            }
            collected.push(normalized);
        }
    };

    extend_unique(general_relays.into_iter().collect());
    extend_unique(dm_relays.into_iter().collect());
    extend_unique(search_relays.into_iter().collect());
    extend_unique(local_relays.into_iter().collect());
    extend_unique(broadcast_relays.into_iter().collect());

    collected
}

pub fn vanish_relay_urls() -> Vec<String> {
    let general_relays = relay::USER_RELAY_METADATA
        .read()
        .as_ref()
        .map(|metadata| {
            metadata
                .relays
                .iter()
                .map(|relay| relay.url.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let dm_relays = relay::USER_RELAY_METADATA
        .read()
        .as_ref()
        .map(|metadata| metadata.dm_relays.clone())
        .unwrap_or_default();

    collect_vanish_relay_urls_from_sources(
        general_relays,
        dm_relays,
        relay::SEARCH_RELAYS.read().clone(),
        relay::LOCAL_RELAYS.read().clone(),
        relay::BROADCAST_RELAYS.read().clone(),
        relay::BLOCKED_RELAYS.read().clone(),
    )
}

pub fn build_persisted_relay_set() -> HashSet<String> {
    let mut known_relays = HashSet::new();
    if let Some(metadata) = relay::USER_RELAY_METADATA.read().as_ref() {
        for relay in &metadata.relays {
            known_relays.insert(normalize_known_relay_url(&relay.url));
        }
        for relay in &metadata.dm_relays {
            known_relays.insert(normalize_known_relay_url(relay));
        }
    }
    for relay_url in relay::LOCAL_RELAYS.read().iter() {
        known_relays.insert(normalize_known_relay_url(relay_url));
    }
    for relay_url in relay::SEARCH_RELAYS.read().iter() {
        known_relays.insert(normalize_known_relay_url(relay_url));
    }
    for relay_url in relay::BROADCAST_RELAYS.read().iter() {
        known_relays.insert(normalize_known_relay_url(relay_url));
    }
    for relay_url in relay::BLOCKED_RELAYS.read().iter() {
        known_relays.insert(normalize_known_relay_url(relay_url));
    }
    known_relays
}

pub fn build_known_relay_set(connection_info: Option<&[RelayDisplayInfo]>) -> HashSet<String> {
    let mut known_relays = build_persisted_relay_set();
    if let Some(connection_info) = connection_info {
        for info in connection_info {
            known_relays.insert(normalize_known_relay_url(&info.url));
        }
    }
    known_relays
}

const MAX_NIP11_BYTES: usize = 1_048_576;

#[cfg(feature = "web")]
pub async fn fetch_nip11_body(url: &str) -> Result<String, String> {
    use futures::FutureExt;
    use js_sys::{Reflect, Uint8Array};
    use wasm_bindgen::JsCast;
    use web_sys::AbortController;
    use web_sys::{Request, RequestInit, RequestMode, RequestRedirect, Response};
    use wasm_bindgen_futures::JsFuture;

    let _ = validate_nip11_http_url(url)?;

    let controller = AbortController::new()
        .map_err(|e| format!("Failed to create abort controller: {:?}", e))?;
    let opts = RequestInit::new();
    opts.set_method("GET");
    opts.set_mode(RequestMode::Cors);
    opts.set_redirect(RequestRedirect::Error);
    opts.set_signal(Some(&controller.signal()));

    let request = Request::new_with_str_and_init(url, &opts)
        .map_err(|e| format!("Failed to create relay metadata request: {:?}", e))?;
    request
        .headers()
        .set("Accept", "application/nostr+json")
        .map_err(|e| format!("Failed to set relay metadata headers: {:?}", e))?;

    let window = web_sys::window().ok_or("No window object")?;
    let deadline = crate::platform::timer::sleep_ms(15_000).fuse();
    let request = JsFuture::from(window.fetch_with_request(&request)).fuse();
    futures::pin_mut!(request, deadline);
    let response = futures::select! {
        resp = request => resp,
        _ = deadline => {
            controller.abort();
            return Err("Request timeout".to_string());
        },
    }
    .map_err(|e| format!("Failed to fetch relay metadata: {:?}", e))?;

    let response: Response = response
        .dyn_into()
        .map_err(|_| "Failed to cast relay metadata response".to_string())?;
    if !response.ok() {
        return Err(format!(
            "Relay metadata request failed: {}",
            response.status()
        ));
    }

    let mut bytes = Vec::new();
    let mut total_bytes = 0usize;
    let body = response
        .body()
        .ok_or_else(|| "Relay metadata response body missing".to_string())?;
    let reader = body
        .get_reader()
        .dyn_into::<web_sys::ReadableStreamDefaultReader>()
        .map_err(|_| "Failed to create relay metadata stream reader".to_string())?;
    loop {
        let read = JsFuture::from(reader.read()).fuse();
        futures::pin_mut!(read);
        let chunk = futures::select! {
            read = read => read,
            _ = deadline => {
                controller.abort();
                return Err("Request timeout".to_string());
            },
        }
        .map_err(|e| format!("Failed to read relay metadata body: {:?}", e))?;
        let done = Reflect::get(&chunk, &"done".into())
            .map_err(|e| format!("Failed to inspect relay metadata stream state: {:?}", e))?
            .as_bool()
            .unwrap_or(false);
        if done {
            break;
        }
        let value = Reflect::get(&chunk, &"value".into())
            .map_err(|e| format!("Failed to read relay metadata stream chunk: {:?}", e))?;
        let chunk = Uint8Array::new(&value).to_vec();
        total_bytes = total_bytes
            .checked_add(chunk.len())
            .ok_or_else(|| format!("Relay metadata exceeds {} bytes", MAX_NIP11_BYTES))?;
        if total_bytes > MAX_NIP11_BYTES {
            controller.abort();
            return Err(format!("Relay metadata exceeds {} bytes", MAX_NIP11_BYTES));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|e| format!("Failed to decode relay metadata as UTF-8: {}", e))
}

#[cfg(not(feature = "web"))]
pub async fn fetch_nip11_body(url: &str) -> Result<String, String> {
    use crate::platform::http::{
        http_client, is_full_proxy_active, is_onion_host, pinned_http_client,
        resolve_and_validate_public_host, REQUEST_TIMEOUT,
    };
    use futures::StreamExt;

    let (parsed, is_local_or_e2e) = validate_nip11_http_url(url)?;
    let is_onion = parsed.host_str().is_some_and(is_onion_host);
    let client = if is_local_or_e2e || is_onion || is_full_proxy_active() {
        http_client().map_err(|e| format!("HTTP client init failed: {}", e))?
    } else {
        let host = parsed
            .host_str()
            .ok_or_else(|| "Relay metadata URL missing host".to_string())?;
        let port = parsed.port_or_known_default().unwrap_or(443);
        let addrs = resolve_and_validate_public_host(
            host,
            port,
            nostrblue_protocol::validation::is_non_public_ip,
        )
        .await?;
        pinned_http_client(host, &addrs, false, REQUEST_TIMEOUT)?
    };

    let response = client
        .get(parsed.as_str())
        .header("Accept", "application/nostr+json")
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "Request timeout".to_string()
            } else {
                format!("Failed to fetch relay metadata: {}", e.without_url())
            }
        })?;

    if !response.status().is_success() {
        return Err(format!(
            "Relay metadata request failed: {}",
            response.status()
        ));
    }

    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    let mut total_bytes = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Failed to stream relay metadata: {}", e))?;
        total_bytes = total_bytes
            .checked_add(chunk.len())
            .ok_or_else(|| format!("Relay metadata exceeds {} bytes", MAX_NIP11_BYTES))?;
        if total_bytes > MAX_NIP11_BYTES {
            return Err(format!("Relay metadata exceeds {} bytes", MAX_NIP11_BYTES));
        }
        body.extend_from_slice(&chunk);
    }

    String::from_utf8(body).map_err(|e| format!("Failed to decode relay metadata as UTF-8: {}", e))
}

pub async fn check_nip42_support() -> bool {
    let write_relays: Vec<String> = {
        let pool = RELAY_POOL.resolve();
        pool.data()
            .peek()
            .iter()
            .filter(|r| {
                r.has_write
                    && !matches!(
                        r.status,
                        nostr_sdk::relay::RelayStatus::Disconnected
                    )
            })
            .map(|r| r.url.clone())
            .take(5)
            .collect()
    };

    for url in &write_relays {
        if let Ok(http_url) = relay_http_url(url)
            && let Ok(body) = fetch_nip11_body(&http_url).await
                && let Ok(doc) =
                    nostr::nips::nip11::RelayInformationDocument::from_json(&body)
                    && doc
                        .supported_nips
                        .as_ref()
                        .is_some_and(|nips| nips.contains(&42))
                    {
                        return true;
                    }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_route_id_round_trips() {
        let url = "wss://relay.example.com/path?q=1";
        let encoded = encode_relay_route_id(url);
        let decoded = decode_relay_route_id(&encoded).expect("route id should decode");
        assert_eq!(decoded, url);
    }

    #[test]
    fn relay_route_id_rejects_invalid_url() {
        let encoded = encode_relay_route_id("not-a-relay-url");
        assert!(decode_relay_route_id(&encoded).is_err());
    }

    #[test]
    fn relay_urls_use_the_canonical_public_host_rules() {
        assert!(is_public_relay_url("wss://relay.example.com"));
        assert!(is_public_relay_url("ws://93.184.216.34:8080"));
        // Private, special-purpose and local names are refused.
        for url in [
            "ws://127.0.0.1",
            "ws://10.0.0.1",
            "ws://192.168.1.1",
            "ws://[::1]",
            "ws://printer.local",
            "ws://db.localhost",
            "ws://192.0.2.1",
            "ws://198.18.0.1",
            "ws://[ff02::1]",
            // The rule the former relay blocklist lacked.
            "ws://[::ffff:127.0.0.1]",
            "ws://[::ffff:10.0.0.1]",
        ] {
            assert!(!is_public_relay_url(url), "{url} must be refused");
        }
        assert!(!is_public_relay_url("not a relay url"));
    }

    #[test]
    fn relay_http_url_converts_secure_ws() {
        let _lock = crate::stores::nostr_client::proxy_test_lock();
        crate::services::admission_policy::seed_relays_for_tests(&[], &[]);
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);
        let http = relay_http_url("wss://relay.example.com/path?q=1").expect("should convert");
        assert_eq!(http, "https://relay.example.com/path?q=1");
    }

    #[test]
    fn relay_http_url_rejects_ssrf_blocked_and_clearnet_ws_while_allowing_local_and_proxied_onion() {
        let _lock = crate::stores::nostr_client::proxy_test_lock();
        crate::stores::nostr_client::set_proxy_mirror(None);
        crate::services::admission_policy::seed_relays_for_tests(&[], &["wss://blocked.example"]);
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);

        for bad in [
            "ws://relay.example.com:8080",
            "ws://127.0.0.1:8080",
            "wss://localhost:8443",
            "ws://169.254.169.254/latest/meta-data/",
            "ws://192.168.1.1/",
            "ws://foo.localhost/",
            "wss://blocked.example/",
            "wss://user:pass@relay.example.com/",
            "ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion",
        ] {
            assert!(
                relay_http_url(bad).is_err(),
                "relay_http_url must reject {bad}"
            );
        }

        // Explicitly configured LOCAL_RELAYS allow HTTP(S) NIP-11 conversion.
        crate::services::admission_policy::seed_local_relays_for_tests(&[
            "ws://127.0.0.1:7777",
            "ws://192.168.1.50:4869",
        ]);
        assert_eq!(
            relay_http_url("ws://127.0.0.1:7777").expect("configured local relay allowed"),
            "http://127.0.0.1:7777/"
        );
        assert_eq!(
            relay_http_url("ws://192.168.1.50:4869").expect("configured LAN relay allowed"),
            "http://192.168.1.50:4869/"
        );
        // Link-local/metadata stays rejected even if placed in LOCAL_RELAYS.
        crate::services::admission_policy::seed_local_relays_for_tests(&[
            "ws://169.254.169.254/latest/meta-data/",
        ]);
        assert!(relay_http_url("ws://169.254.169.254/latest/meta-data/").is_err());

        // Native proxy enables ws://*.onion -> http://*.onion.
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::stores::nostr_client::set_proxy_mirror(Some(
                "socks5h://127.0.0.1:9050".to_string(),
            ));
            let onion = "ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion";
            assert_eq!(
                relay_http_url(onion).expect("proxied onion allowed"),
                "http://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion/"
            );
            crate::stores::nostr_client::set_proxy_mirror(None);
        }

        crate::services::admission_policy::seed_relays_for_tests(&[], &[]);
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn fetch_nip11_body_rejects_ssrf_and_blocked_without_network() {
        let _lock = crate::stores::nostr_client::proxy_test_lock();
        crate::stores::nostr_client::set_proxy_mirror(None);
        crate::services::admission_policy::seed_relays_for_tests(&[], &["wss://blocked.example"]);
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);

        for bad in [
            "http://127.0.0.1:8080/",
            "https://localhost:8443/",
            "http://169.254.169.254/latest/meta-data/",
            "http://192.168.1.1/",
            "http://foo.localhost/",
            "https://blocked.example/",
        ] {
            let res = fetch_nip11_body(bad).await;
            assert!(res.is_err(), "fetch_nip11_body must reject {bad}, got {res:?}");
        }

        crate::services::admission_policy::seed_relays_for_tests(&[], &[]);
    }

    #[test]
    fn display_relay_url_strips_scheme_and_root_path() {
        assert_eq!(display_relay_url("wss://relay.example.com"), "relay.example.com");
        assert_eq!(
            display_relay_url("wss://relay.example.com:8080"),
            "relay.example.com:8080"
        );
        assert_eq!(
            display_relay_url("wss://relay.example.com/path"),
            "relay.example.com/path"
        );
        assert_eq!(display_relay_url("not a url"), "not a url");
    }

    #[test]
    fn collect_vanish_relay_urls_deduplicates_and_excludes_blocked_relays() {
        let urls = collect_vanish_relay_urls_from_sources(
            vec![
                "wss://relay.one/".to_string(),
                "wss://relay.two/".to_string(),
                "wss://relay.one".to_string(),
            ],
            vec!["wss://relay.dm/".to_string()],
            vec!["wss://relay.search/".to_string()],
            vec!["ws://localhost:8080/".to_string()],
            vec!["wss://relay.broadcast/".to_string()],
            vec![
                "wss://relay.two".to_string(),
                "wss://relay.broadcast".to_string(),
            ],
        );

        assert_eq!(
            urls,
            vec![
                "wss://relay.one/".to_string(),
                "wss://relay.dm/".to_string(),
                "wss://relay.search/".to_string(),
                "ws://localhost:8080/".to_string(),
            ]
        );
    }
}
