//! Web Service Worker CacheStorage helpers & static zero-interpolation
//! `document::eval` bridge helpers for hosting NIP-5A/5D sites on Web WASM.

#[cfg(feature = "web")]
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
#[cfg(feature = "web")]
use dioxus::prelude::document;

#[cfg(any(feature = "web", test))]
const WEB_ORIGIN_PLACEHOLDER: &str = "__NB_ORIGIN__";

/// Build the per-site Web Content-Security-Policy header for a sandboxed nsite
/// response served from `<origin>/__nsite__/<site_key>/`.
///
/// Web nsites run inside `<iframe sandbox="allow-scripts allow-forms
/// allow-pointer-lock">` without `allow-same-origin`, giving the document an
/// opaque origin (`null`) where `'self'` matches nothing. Scoping `script-src`
/// and resource directives explicitly to `<origin>/__nsite__/<site_key>/`
/// blocks arbitrary remote `https:`/`data:` scripts and `'unsafe-eval'` while
/// allowing same-site scripts and `/__nb_shim__.js` on both `https://`
/// production origins and `http://localhost`/`http://127.0.0.1` dev origins.
#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub(crate) fn build_web_sandbox_csp(origin: &str, site_key: &str, is_debug: bool) -> String {
    let clean_origin = origin.trim_end_matches('/');
    let site_origin_src = format!("{clean_origin}/__nsite__/{site_key}/");
    let connect_extra = if is_debug {
        " ws://127.0.0.1:* http://127.0.0.1:*"
    } else {
        ""
    };
    format!(
        "sandbox allow-scripts allow-forms allow-pointer-lock; \
         base-uri 'none'; \
         object-src 'none'; \
         frame-ancestors 'self'; \
         default-src {site_origin_src} data: blob: https:; \
         script-src {site_origin_src} 'unsafe-inline' 'wasm-unsafe-eval' blob:; \
         style-src {site_origin_src} 'unsafe-inline' data: https:; \
         img-src {site_origin_src} data: blob: https:; \
         media-src {site_origin_src} data: blob: https:; \
         connect-src {site_origin_src} https: wss:{connect_extra};"
    )
}

#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub(crate) fn is_html_content_type(content_type: &str) -> bool {
    let trimmed = content_type.trim();
    trimmed.len() >= 9 && trimmed[..9].eq_ignore_ascii_case("text/html")
}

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
    const rawOrigin =
      typeof self !== 'undefined' && self.location && self.location.origin
        ? self.location.origin
        : typeof location !== 'undefined' && location.origin
          ? location.origin
          : '';
    const origin = rawOrigin.replace(/\/+$/, '');
    const csp = payload.cspTemplate.split('__NB_ORIGIN__').join(origin);
    const isHtml = (payload.contentType || '').trim().toLowerCase().startsWith('text/html');
    const headers = {
      'Content-Type': payload.contentType,
      'X-Content-Type-Options': 'nosniff',
      'Content-Security-Policy': csp,
    };
    if (isHtml) {
      headers['Cache-Control'] = 'no-store';
    } else {
      headers['Access-Control-Allow-Origin'] = '*';
    }
    const cache = await caches.open('nostr-blue-nsite-v2');
    const resp = new Response(bytes, {
      status: 200,
      headers,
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
    let final_bytes = if is_html_content_type(content_type) {
        let active_nonce = crate::stores::nsite::manifests::get_active_site_bridge_nonce(site_key);
        super::inject_shim_into_html(bytes, &shim_src, active_nonce.as_deref(), false)
    } else {
        bytes.to_vec()
    };
    let url = format!("/__nsite__/{site_key}{normalized_path}");
    let csp_template = build_web_sandbox_csp(
        WEB_ORIGIN_PLACEHOLDER,
        site_key,
        cfg!(debug_assertions),
    );
    let mut eval = document::eval(SW_CACHE_PUT_JS);
    let _ = eval.send(serde_json::json!({
        "url": url,
        "b64": BASE64.encode(&final_bytes),
        "contentType": content_type,
        "cspTemplate": csp_template,
    }));
    eval.recv::<bool>().await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_KEY: &str = "s-0123456789abcdef0123456789abcdef";

    fn directive<'a>(csp: &'a str, name: &str) -> &'a str {
        csp.split(';')
            .map(str::trim)
            .find(|part| part.starts_with(name))
            .expect("CSP directive missing")
    }

    #[test]
    fn web_sandbox_csp_scopes_scripts_to_site_origin_and_blocks_remote_eval() {
        let prod = build_web_sandbox_csp("https://nostr.blue", SAMPLE_KEY, false);
        let prod_script = directive(&prod, "script-src");
        assert!(
            prod_script.contains(&format!("https://nostr.blue/__nsite__/{SAMPLE_KEY}/")),
            "prod script-src must scope to per-site prefix: {prod_script}"
        );
        assert!(prod_script.contains("'wasm-unsafe-eval'"));
        assert!(prod_script.contains("blob:"));
        assert!(!prod_script.split_whitespace().any(|tok| tok == "https:" || tok == "data:"));
        assert!(!prod_script.contains("'unsafe-eval'"));
        assert!(prod.contains("frame-ancestors 'self';"));
        assert!(!prod.contains("allow-same-origin"));
        assert!(!directive(&prod, "connect-src").contains("127.0.0.1"));

        // Local dev / E2E HTTP origin works without wildcard https:
        let dev = build_web_sandbox_csp("http://127.0.0.1:8080/", SAMPLE_KEY, true);
        let dev_script = directive(&dev, "script-src");
        assert!(
            dev_script.contains(&format!("http://127.0.0.1:8080/__nsite__/{SAMPLE_KEY}/")),
            "dev script-src must allow http://127.0.0.1 per-site prefix: {dev_script}"
        );
        assert!(!dev_script.contains("https:"));
        assert!(!dev_script.contains("data:"));
        assert!(!dev_script.contains("'unsafe-eval'"));
        assert!(directive(&dev, "connect-src").contains("ws://127.0.0.1:*"));
        assert!(directive(&dev, "connect-src").contains("http://127.0.0.1:*"));

        // Origin placeholder substitution matches direct builder output.
        let templated = build_web_sandbox_csp(WEB_ORIGIN_PLACEHOLDER, SAMPLE_KEY, false)
            .replace(WEB_ORIGIN_PLACEHOLDER, "http://localhost:8080");
        assert_eq!(
            templated,
            build_web_sandbox_csp("http://localhost:8080", SAMPLE_KEY, false)
        );
    }

    #[test]
    fn html_content_type_detection_is_case_insensitive() {
        assert!(is_html_content_type("text/html; charset=utf-8"));
        assert!(is_html_content_type("  Text/HTML "));
        assert!(!is_html_content_type("application/javascript; charset=utf-8"));
        assert!(!is_html_content_type("application/json"));
    }
}
