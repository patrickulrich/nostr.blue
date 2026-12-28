//! Native WRY asynchronous custom protocol handler (`nsite://` on Desktop,
//! `https://nsite.localhost/` on Android) serving SHA-256-verified NIP-5A/5D
//! site assets directly from our partitioned blob cache without touching any
//! local HTTP port (bypassing Dioxus 0.7 `webview.rs:383` external-browser
//! interception!).

#[cfg(feature = "desktop")]
use dioxus::desktop::wry::{self, RequestAsyncResponder, WebViewId};
#[cfg(feature = "mobile_platform")]
use dioxus::mobile::wry::{self, RequestAsyncResponder, WebViewId};

use nostrblue_protocol::nsite::{content_type_for_site_path, normalize_and_validate_path};

use super::{inject_shim_into_html, NSITE_SHIM_JS};
use crate::stores::nsite::{blob_cache, manifests};

// Desktop isolates every site on its own `nsite://s-<32hex>` custom scheme origin,
// while Android shares `https://nsite.localhost/s-<32hex>/` across sites and therefore
// MUST NOT grant `allow-same-origin`.
#[cfg(all(feature = "desktop", debug_assertions))]
const SANDBOX_CSP: &str = "sandbox allow-scripts allow-forms allow-pointer-lock allow-same-origin; \
    base-uri 'none'; \
    object-src 'none'; \
    default-src 'self' data: blob: https:; \
    script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; \
    style-src 'self' 'unsafe-inline' data: https:; \
    img-src 'self' data: blob: https:; \
    media-src 'self' data: blob: https:; \
    connect-src 'self' https: wss: ws://127.0.0.1:* http://127.0.0.1:24242;";

#[cfg(all(feature = "desktop", not(debug_assertions)))]
const SANDBOX_CSP: &str = "sandbox allow-scripts allow-forms allow-pointer-lock allow-same-origin; \
    base-uri 'none'; \
    object-src 'none'; \
    default-src 'self' data: blob: https:; \
    script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; \
    style-src 'self' 'unsafe-inline' data: https:; \
    img-src 'self' data: blob: https:; \
    media-src 'self' data: blob: https:; \
    connect-src 'self' https: wss:;";

#[cfg(all(not(feature = "desktop"), debug_assertions))]
const SANDBOX_CSP: &str = "sandbox allow-scripts allow-forms allow-pointer-lock; \
    base-uri 'none'; \
    object-src 'none'; \
    default-src 'self' data: blob: https:; \
    script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; \
    style-src 'self' 'unsafe-inline' data: https:; \
    img-src 'self' data: blob: https:; \
    media-src 'self' data: blob: https:; \
    connect-src 'self' https: wss: ws://127.0.0.1:* http://127.0.0.1:24242;";

#[cfg(all(not(feature = "desktop"), not(debug_assertions)))]
const SANDBOX_CSP: &str = "sandbox allow-scripts allow-forms allow-pointer-lock; \
    base-uri 'none'; \
    object-src 'none'; \
    default-src 'self' data: blob: https:; \
    script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; \
    style-src 'self' 'unsafe-inline' data: https:; \
    img-src 'self' data: blob: https:; \
    media-src 'self' data: blob: https:; \
    connect-src 'self' https: wss:;";

fn is_valid_site_key(key: &str) -> bool {
    key.starts_with("s-")
        && key.len() == 34
        && key[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// Extract `(site_key, relative_path)` from a WRY custom-protocol request URI:
/// - Desktop: `nsite://s-<32hex>/<path>` (dedicated per-site origin only)
/// - Android (`with_https_scheme(true)`): `https://nsite.localhost/s-<32hex>/<path>`
fn parse_site_uri(uri_str: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(uri_str).ok()?;
    let host = parsed.host_str().unwrap_or("");
    if is_valid_site_key(host) {
        let rel = if parsed.path().is_empty() {
            "/"
        } else {
            parsed.path()
        };
        return Some((host.to_string(), rel.to_string()));
    }
    // Path-prefixed form is strictly Android-only (`https://nsite.localhost/s-<32hex>/...`).
    // Desktop must never collapse multiple sites onto one shared host.
    #[cfg(feature = "mobile_platform")]
    if host.eq_ignore_ascii_case("nsite.localhost") {
        let path = parsed.path().trim_start_matches('/');
        let mut parts = path.splitn(2, '/');
        let first = parts.next()?;
        if is_valid_site_key(first) {
            let rest = parts.next().unwrap_or("");
            return Some((first.to_string(), format!("/{rest}")));
        }
    }
    None
}

fn plain_response(status: u16, body: &str) -> wry::http::Response<std::borrow::Cow<'static, [u8]>> {
    wry::http::Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("X-Content-Type-Options", "nosniff")
        .body(std::borrow::Cow::Owned(body.as_bytes().to_vec()))
        .expect("valid plain response")
}

/// Asynchronous custom protocol handler registered via
/// `Config::default().with_asynchronous_custom_protocol("nsite", handle_nsite_protocol_request)`.
pub fn handle_nsite_protocol_request(
    _webview_id: WebViewId,
    request: wry::http::Request<Vec<u8>>,
    responder: RequestAsyncResponder,
) {
    // Reject top-level document navigations whenever the WebView sends Fetch Metadata.
    if request
        .headers()
        .get("sec-fetch-dest")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|dest| dest.eq_ignore_ascii_case("document"))
    {
        let resp = wry::http::Response::builder()
            .status(403)
            .header("Content-Type", "text/plain; charset=utf-8")
            .header("X-Content-Type-Options", "nosniff")
            .header("Content-Security-Policy", "default-src 'none'; sandbox;")
            .body(std::borrow::Cow::Borrowed(
                b"Direct top-level navigation to sandboxed nsite assets is forbidden".as_slice(),
            ))
            .expect("valid 403 response");
        responder.respond(resp);
        return;
    }
    let uri_str = request.uri().to_string();
    let Some((site_key, raw_path)) = parse_site_uri(&uri_str) else {
        responder.respond(plain_response(400, "Invalid nsite request URI"));
        return;
    };

    let norm_path = match normalize_and_validate_path(&raw_path) {
        Ok(p) => p,
        Err(e) => {
            responder.respond(plain_response(400, &format!("Blocked path: {e}")));
            return;
        }
    };

    // Serve the static guest bridge shim directly.
    if norm_path == "/__nb_shim__.js" {
        let resp = wry::http::Response::builder()
            .status(200)
            .header("Content-Type", "application/javascript; charset=utf-8")
            .header("Cache-Control", "no-store")
            .header("X-Content-Type-Options", "nosniff")
            .body(std::borrow::Cow::Borrowed(NSITE_SHIM_JS.as_bytes()))
            .expect("valid shim response");
        responder.respond(resp);
        return;
    }

    let Some(entry) = manifests::get_active_manifest_for_site_key(&site_key) else {
        responder.respond(plain_response(
            404,
            "Site manifest is not active in this session",
        ));
        return;
    };

    let resolved = match entry.manifest.resolve_path(&norm_path) {
        Ok(Some((p, h, is_404))) => (p.to_string(), h.to_string(), is_404),
        Ok(None) => {
            responder.respond(plain_response(404, "File not found in site manifest"));
            return;
        }
        Err(e) => {
            responder.respond(plain_response(400, &e));
            return;
        }
    };

    let shim_src = if cfg!(feature = "mobile_platform") {
        format!("/{site_key}/__nb_shim__.js")
    } else {
        "/__nb_shim__.js".to_string()
    };

    // Spawn async fetch + SHA-256 verification off the WRY callback thread.
    tokio::spawn(async move {
        let (file_path, sha256, is_404) = resolved;
        let bytes = match blob_cache::fetch_and_verify_blob(
            &entry.manifest,
            &sha256,
            &file_path,
            &entry.fallback_blossom_servers,
            &entry.account_partition,
            entry.max_cache_bytes,
        )
        .await
        {
            Ok(b) => b,
            Err(e) => {
                responder.respond(plain_response(502, &format!("Blossom fetch failed: {e}")));
                return;
            }
        };

        let content_type = content_type_for_site_path(&file_path);
        let final_body = if content_type.starts_with("text/html") {
            inject_shim_into_html(&bytes, &shim_src, entry.bridge_nonce.as_deref(), false)
        } else {
            bytes
        };

        let status = if is_404 { 404 } else { 200 };
        let resp = wry::http::Response::builder()
            .status(status)
            .header("Content-Type", content_type)
            .header("X-Content-Type-Options", "nosniff")
            .header("Content-Security-Policy", SANDBOX_CSP)
            .header("Cache-Control", "private, max-age=300")
            .body(std::borrow::Cow::Owned(final_body))
            .expect("valid nsite asset response");
        responder.respond(resp);
    });
}
