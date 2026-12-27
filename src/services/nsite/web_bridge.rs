//! Web Service Worker CacheStorage helpers & static zero-interpolation
//! `document::eval` bridge helpers for hosting NIP-5A/5D sites on Web WASM.

#[cfg(feature = "web")]
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
#[cfg(feature = "web")]
use dioxus::prelude::document;

/// Static zero-interpolation script that writes one verified asset into the
/// dedicated `nostr-blue-nsite-v2` CacheStorage bucket for `/__nsite__/` serving.
#[cfg(feature = "web")]
const SW_CACHE_PUT_JS: &str = r#"
(async function () {
  const payload = await dioxus.recv();
  if (!payload || typeof caches === 'undefined') {
    dioxus.send(false);
    return;
  }
  try {
    const binStr = atob(payload.b64);
    const bytes = new Uint8Array(binStr.length);
    for (let i = 0; i < binStr.length; i++) bytes[i] = binStr.charCodeAt(i);
    const cache = await caches.open('nostr-blue-nsite-v2');
    const resp = new Response(bytes, {
      status: 200,
      headers: {
        'Content-Type': payload.contentType,
        'X-Content-Type-Options': 'nosniff',
        'Content-Security-Policy': payload.csp
      }
    });
    await cache.put(payload.url, resp);
    dioxus.send(true);
  } catch (_) {
    dioxus.send(false);
  }
})();
"#;

/// Static zero-interpolation script that clears all nsite CacheStorage buckets on logout.
#[cfg(feature = "web")]
const SW_CACHE_CLEAR_JS: &str = r#"
(async function () {
  if (typeof caches === 'undefined') return false;
  try {
    await Promise.all([
      caches.delete('nostr-blue-nsite-v2'),
      caches.delete('nostr-blue-nsite-v1'),
    ]);
    return true;
  } catch (_) {
    return false;
  }
})();
"#;

/// Static zero-interpolation script that checks whether a Service Worker
/// controller is active for `/__nsite__/` interception.
#[cfg(feature = "web")]
const SW_ACTIVE_CHECK_JS: &str = r#"
return !!(navigator && navigator.serviceWorker && navigator.serviceWorker.controller);
"#;

#[cfg(all(feature = "web", debug_assertions))]
const WEB_SANDBOX_CSP: &str = "sandbox allow-scripts allow-forms allow-pointer-lock; \
    base-uri 'none'; \
    object-src 'none'; \
    frame-ancestors 'self'; \
    default-src 'self' data: blob: https:; \
    script-src 'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval' blob: data: https:; \
    style-src 'self' 'unsafe-inline' data: https:; \
    img-src 'self' data: blob: https:; \
    media-src 'self' data: blob: https:; \
    connect-src 'self' https: wss: ws://127.0.0.1:*;";

#[cfg(all(feature = "web", not(debug_assertions)))]
const WEB_SANDBOX_CSP: &str = "sandbox allow-scripts allow-forms allow-pointer-lock; \
    base-uri 'none'; \
    object-src 'none'; \
    frame-ancestors 'self'; \
    default-src 'self' data: blob: https:; \
    script-src 'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval' blob: data: https:; \
    style-src 'self' 'unsafe-inline' data: https:; \
    img-src 'self' data: blob: https:; \
    media-src 'self' data: blob: https:; \
    connect-src 'self' https: wss:;";

/// Delete the Web Service Worker's nsite CacheStorage buckets (called on logout).
#[cfg(feature = "web")]
pub async fn clear_web_nsite_cache() {
    let _ = document::eval(SW_CACHE_CLEAR_JS).await;
}

/// Returns `true` on Web when the Service Worker is actively controlling the page
/// and can serve `/__nsite__/<site_key>/<path>` responses directly.
#[cfg(feature = "web")]
pub async fn is_web_sw_available() -> bool {
    document::eval(SW_ACTIVE_CHECK_JS)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Write one verified file into the Web Service Worker's `nostr-blue-nsite-v2`
/// CacheStorage bucket (injecting the guest shim & active ephemeral bridge nonce
/// into `text/html` files).
#[cfg(feature = "web")]
pub async fn cache_site_file_in_sw(
    site_key: &str,
    normalized_path: &str,
    bytes: &[u8],
    content_type: &str,
) -> bool {
    let shim_src = format!("/__nsite__/{site_key}/__nb_shim__.js");
    let final_bytes = if content_type.starts_with("text/html") {
        let active_nonce = crate::stores::nsite::manifests::get_active_site_bridge_nonce(site_key);
        super::inject_shim_into_html(bytes, &shim_src, active_nonce.as_deref(), false)
    } else {
        bytes.to_vec()
    };
    let url = format!("/__nsite__/{site_key}{normalized_path}");
    let mut eval = document::eval(SW_CACHE_PUT_JS);
    let _ = eval.send(serde_json::json!({
        "url": url,
        "b64": BASE64.encode(&final_bytes),
        "contentType": content_type,
        "csp": WEB_SANDBOX_CSP,
    }));
    eval.recv::<bool>().await.unwrap_or(false)
}
