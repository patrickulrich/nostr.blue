//! Native WRY asynchronous custom protocol handler (`nsite://` on Desktop,
//! `https://nsite.<site_key>.localhost/` -> `nsite://<site_key>.localhost/` on Android)
//! serving SHA-256-verified NIP-5A/5D site assets directly from our partitioned
//! blob cache without touching any local HTTP port.

use std::time::Duration;

#[cfg(feature = "desktop")]
use dioxus::desktop::wry::{self, RequestAsyncResponder, WebViewId};
#[cfg(feature = "mobile_platform")]
use dioxus::mobile::wry::{self, RequestAsyncResponder, WebViewId};

use nostrblue_protocol::nsite::{content_type_for_site_path, normalize_and_validate_path};

use super::{inject_shim_into_html, NSITE_SHIM_JS};
use crate::stores::nsite::{blob_cache, manifests};

/// Hard ceiling for async custom-protocol blob fetches.
///
/// Android WRY's synchronous `shouldInterceptRequest` bridge waits with a 10s
/// `MAIN_PIPE_TIMEOUT` `.unwrap()` that aborts the process if the responder is
/// dropped or exceeds 10 seconds. Bounding fetches to 8s guarantees a timely
/// HTTP 504 before WRY's deadline.
const PROTOCOL_FETCH_TIMEOUT: Duration = Duration::from_secs(8);

/// Parsed components of a WRY custom-protocol nsite request URI.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSiteUri {
    site_key: String,
    relative_path: String,
    /// True only for legacy Android path-prefixed URIs
    /// (`nsite://localhost/s-<32hex>/...` or `https://nsite.localhost/s-<32hex>/...`).
    path_prefixed: bool,
}

/// Ensures `RequestAsyncResponder` ALWAYS delivers an HTTP response even if the
/// spawned task panics or is cancelled early, preventing WRY's Android
/// `MAIN_PIPE_TIMEOUT` `.unwrap()` from crashing the process.
struct ResponderGuard {
    responder: Option<RequestAsyncResponder>,
}

impl ResponderGuard {
    fn new(responder: RequestAsyncResponder) -> Self {
        Self {
            responder: Some(responder),
        }
    }

    fn respond(mut self, response: wry::http::Response<std::borrow::Cow<'static, [u8]>>) {
        if let Some(responder) = self.responder.take() {
            responder.respond(response);
        }
    }
}

impl Drop for ResponderGuard {
    fn drop(&mut self) {
        if let Some(responder) = self.responder.take() {
            log::error!("nsite protocol handler dropped without responding; returning HTTP 500");
            responder.respond(plain_response(
                500,
                "Internal error while serving nsite asset",
            ));
        }
    }
}

/// Build the per-response Content-Security-Policy header for nsite documents and
/// assets.
///
/// - Desktop isolates every site on its own `nsite://s-<32hex>` origin with
///   `allow-same-origin`, so `'self'` matches the site's own assets.
/// - Android iframes omit `allow-same-origin`, giving the document an opaque
///   origin (`null`) where `'self'` matches nothing. Explicitly allow only this
///   site's own WRY HTTPS origin (or path prefix for legacy path-prefixed URIs)
///   so site scripts and `/__nb_shim__.js` load cleanly without granting
///   wildcard `https:` script execution.
fn build_sandbox_csp(
    site_key: &str,
    path_prefixed: bool,
    is_desktop: bool,
    is_debug: bool,
) -> String {
    let connect_extra = if is_debug {
        " ws://127.0.0.1:* http://127.0.0.1:24242"
    } else {
        ""
    };
    if is_desktop {
        format!(
            "sandbox allow-scripts allow-forms allow-pointer-lock allow-same-origin; \
             base-uri 'none'; \
             object-src 'none'; \
             frame-ancestors 'self' dioxus: http://dioxus.localhost https://dioxus.localhost; \
             default-src 'self' data: blob: https:; \
             script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; \
             style-src 'self' 'unsafe-inline' data: https:; \
             img-src 'self' data: blob: https:; \
             media-src 'self' data: blob: https:; \
             connect-src 'self' https: wss:{connect_extra};"
        )
    } else {
        let site_origin_src = if path_prefixed {
            format!("https://nsite.localhost/{site_key}/")
        } else {
            format!("https://nsite.{site_key}.localhost")
        };
        format!(
            "sandbox allow-scripts allow-forms allow-pointer-lock; \
             base-uri 'none'; \
             object-src 'none'; \
             frame-ancestors https://dioxus.index.html https://dioxus.localhost; \
             default-src 'self' {site_origin_src} data: blob: https:; \
             script-src 'self' {site_origin_src} 'unsafe-inline' 'wasm-unsafe-eval' blob:; \
             style-src 'self' {site_origin_src} 'unsafe-inline' data: https:; \
             img-src 'self' {site_origin_src} data: blob: https:; \
             media-src 'self' {site_origin_src} data: blob: https:; \
             connect-src 'self' {site_origin_src} https: wss:{connect_extra};"
        )
    }
}

/// Nonce-bearing HTML documents must NEVER be cached across navigations because
/// each session injects a fresh per-load bridge nonce. Static non-HTML assets
/// (scripts, styles, images, wasm) are content-addressed and safe to cache.
fn cache_control_for_response(content_type: &str) -> &'static str {
    if content_type.starts_with("text/html") {
        "no-store"
    } else {
        "private, max-age=300"
    }
}

fn is_valid_site_key(key: &str) -> bool {
    key.starts_with("s-")
        && key.len() == 34
        && key[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// Extract site key and relative path from a WRY custom-protocol request URI:
/// - Desktop: `nsite://s-<32hex>/<path>` (dedicated per-site origin)
/// - Android (WRY-rewritten per-site origin): `nsite://s-<32hex>.localhost/<path>`
/// - Android (un-rewritten per-site origin): `https://nsite.s-<32hex>.localhost/<path>`
/// - Android (legacy path-prefixed, Android-only):
///   `nsite://localhost/s-<32hex>/<path>` or `https://nsite.localhost/s-<32hex>/<path>`
fn parse_site_uri(uri_str: &str) -> Option<ParsedSiteUri> {
    parse_site_uri_for(uri_str, cfg!(feature = "mobile_platform"))
}

fn parse_site_uri_for(uri_str: &str, allow_android_path_prefix: bool) -> Option<ParsedSiteUri> {
    let parsed = url::Url::parse(uri_str).ok()?;
    let scheme = parsed.scheme();
    let host = parsed.host_str().unwrap_or("");
    let rel_path = || {
        if parsed.path().is_empty() {
            "/".to_string()
        } else {
            parsed.path().to_string()
        }
    };

    // 1. Desktop dedicated origin: `nsite://s-<32hex>/<path>`
    if scheme == "nsite" && is_valid_site_key(host) {
        return Some(ParsedSiteUri {
            site_key: host.to_ascii_lowercase(),
            relative_path: rel_path(),
            path_prefixed: false,
        });
    }

    // 2. Android dedicated per-site origin after WRY rewrite:
    //    `https://nsite.s-<32hex>.localhost/<path>` -> `nsite://s-<32hex>.localhost/<path>`
    if scheme == "nsite"
        && let Some(candidate) = host.strip_suffix(".localhost")
        && is_valid_site_key(candidate)
    {
        return Some(ParsedSiteUri {
            site_key: candidate.to_ascii_lowercase(),
            relative_path: rel_path(),
            path_prefixed: false,
        });
    }

    // 3. Android dedicated per-site origin before WRY rewrite:
    //    `https://nsite.s-<32hex>.localhost/<path>`
    if scheme == "https"
        && let Some(without_prefix) = host.strip_prefix("nsite.")
        && let Some(candidate) = without_prefix.strip_suffix(".localhost")
        && is_valid_site_key(candidate)
    {
        return Some(ParsedSiteUri {
            site_key: candidate.to_ascii_lowercase(),
            relative_path: rel_path(),
            path_prefixed: false,
        });
    }

    // 4. Legacy Android path-prefixed forms:
    //    - `nsite://localhost/s-<32hex>/<path>` (WRY-rewritten from `https://nsite.localhost/...`)
    //    - `https://nsite.localhost/s-<32hex>/<path>`
    //    Desktop must never collapse multiple sites onto one shared host.
    if allow_android_path_prefix
        && ((scheme == "nsite" && host.eq_ignore_ascii_case("localhost"))
            || (scheme == "https" && host.eq_ignore_ascii_case("nsite.localhost")))
    {
        let path = parsed.path().trim_start_matches('/');
        let mut parts = path.splitn(2, '/');
        let first = parts.next()?;
        if is_valid_site_key(first) {
            let rest = parts.next().unwrap_or("");
            return Some(ParsedSiteUri {
                site_key: first.to_ascii_lowercase(),
                relative_path: format!("/{rest}"),
                path_prefixed: true,
            });
        }
    }

    None
}

fn plain_response(status: u16, body: &str) -> wry::http::Response<std::borrow::Cow<'static, [u8]>> {
    wry::http::Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("Cache-Control", "no-store")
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
            .header("Cache-Control", "no-store")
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
    let Some(parsed) = parse_site_uri(&uri_str) else {
        responder.respond(plain_response(400, "Invalid nsite request URI"));
        return;
    };
    let site_key = parsed.site_key;
    let path_prefixed = parsed.path_prefixed;

    let norm_path = match normalize_and_validate_path(&parsed.relative_path) {
        Ok(p) => p,
        Err(e) => {
            responder.respond(plain_response(400, &format!("Blocked path: {e}")));
            return;
        }
    };

    // Serve the static guest bridge shim directly.
    if norm_path == "/__nb_shim__.js" {
        let builder = wry::http::Response::builder()
            .status(200)
            .header("Content-Type", "application/javascript; charset=utf-8")
            .header("Cache-Control", "no-store")
            .header("X-Content-Type-Options", "nosniff");
        #[cfg(not(feature = "desktop"))]
        let builder = builder.header("Access-Control-Allow-Origin", "*");
        let resp = builder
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

    let shim_src = if path_prefixed {
        format!("/{site_key}/__nb_shim__.js")
    } else {
        "/__nb_shim__.js".to_string()
    };
    let csp = build_sandbox_csp(
        &site_key,
        path_prefixed,
        cfg!(feature = "desktop"),
        cfg!(debug_assertions),
    );

    // Wrap responder BEFORE spawning so panics or task cancellation always emit
    // HTTP 500 instead of tripping WRY's Android 10s MAIN_PIPE_TIMEOUT `.unwrap()`.
    let guard = ResponderGuard::new(responder);

    // Spawn async fetch + SHA-256 verification off the WRY callback thread.
    tokio::spawn(async move {
        let (file_path, sha256, is_404) = resolved;
        let fetch_result = tokio::time::timeout(
            PROTOCOL_FETCH_TIMEOUT,
            blob_cache::fetch_and_verify_blob_bounded(
                &entry.manifest,
                &sha256,
                &file_path,
                &entry.fallback_blossom_servers,
                &entry.account_partition,
                entry.max_cache_bytes,
                PROTOCOL_FETCH_TIMEOUT,
            ),
        )
        .await;

        let bytes = match fetch_result {
            Ok(Ok(b)) => b,
            Ok(Err(e)) => {
                guard.respond(plain_response(502, &format!("Blossom fetch failed: {e}")));
                return;
            }
            Err(_) => {
                log::warn!(
                    "nsite protocol fetch timed out after {}s for {file_path}",
                    PROTOCOL_FETCH_TIMEOUT.as_secs()
                );
                guard.respond(plain_response(504, "Blossom fetch timed out"));
                return;
            }
        };

        let content_type = content_type_for_site_path(&file_path);
        let is_html = content_type.starts_with("text/html");
        let final_body = if is_html {
            inject_shim_into_html(&bytes, &shim_src, entry.bridge_nonce.as_deref(), false)
        } else {
            bytes
        };

        let status = if is_404 { 404 } else { 200 };
        let cache_control = cache_control_for_response(content_type);
        let builder = wry::http::Response::builder()
            .status(status)
            .header("Content-Type", content_type)
            .header("X-Content-Type-Options", "nosniff")
            .header("Content-Security-Policy", csp)
            .header(
                "Permissions-Policy",
                "camera=(), microphone=(), display-capture=(), geolocation=()",
            )
            .header("Cache-Control", cache_control);
        // On Android opaque-origin iframes, allow module scripts and same-site
        // fetches for non-HTML static assets (NEVER for nonce-bearing HTML).
        #[cfg(not(feature = "desktop"))]
        let builder = if !is_html {
            builder.header("Access-Control-Allow-Origin", "*")
        } else {
            builder
        };
        let resp = builder
            .body(std::borrow::Cow::Owned(final_body))
            .expect("valid nsite asset response");
        guard.respond(resp);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_KEY: &str = "s-0123456789abcdef0123456789abcdef";

    #[test]
    fn parse_site_uri_accepts_desktop_and_android_per_site_origins() {
        // Desktop custom scheme
        let desktop = parse_site_uri_for(&format!("nsite://{SAMPLE_KEY}/app/index.html"), false)
            .expect("desktop nsite://s-<key> must parse");
        assert_eq!(desktop.site_key, SAMPLE_KEY);
        assert_eq!(desktop.relative_path, "/app/index.html");
        assert!(!desktop.path_prefixed);

        // Android WRY-rewritten per-site origin (`https://nsite.<key>.localhost` -> `nsite://<key>.localhost`)
        let android_rewritten =
            parse_site_uri_for(&format!("nsite://{SAMPLE_KEY}.localhost/assets/app.js"), true)
                .expect("Android WRY-rewritten per-site URI must parse");
        assert_eq!(android_rewritten.site_key, SAMPLE_KEY);
        assert_eq!(android_rewritten.relative_path, "/assets/app.js");
        assert!(!android_rewritten.path_prefixed);

        // Android un-rewritten per-site origin
        let android_https = parse_site_uri_for(
            &format!("https://nsite.{SAMPLE_KEY}.localhost/"),
            true,
        )
        .expect("Android HTTPS per-site URI must parse");
        assert_eq!(android_https.site_key, SAMPLE_KEY);
        assert_eq!(android_https.relative_path, "/");
        assert!(!android_https.path_prefixed);
    }

    #[test]
    fn parse_site_uri_accepts_android_legacy_path_prefix_only_on_android() {
        let rewritten_legacy = format!("nsite://localhost/{SAMPLE_KEY}/docs/page.html");
        let https_legacy = format!("https://nsite.localhost/{SAMPLE_KEY}/docs/page.html");

        let parsed_rewritten = parse_site_uri_for(&rewritten_legacy, true)
            .expect("Android WRY-rewritten legacy path-prefixed URI must parse");
        assert_eq!(parsed_rewritten.site_key, SAMPLE_KEY);
        assert_eq!(parsed_rewritten.relative_path, "/docs/page.html");
        assert!(parsed_rewritten.path_prefixed);

        let parsed_https = parse_site_uri_for(&https_legacy, true)
            .expect("Android HTTPS legacy path-prefixed URI must parse");
        assert_eq!(parsed_https.site_key, SAMPLE_KEY);
        assert_eq!(parsed_https.relative_path, "/docs/page.html");
        assert!(parsed_https.path_prefixed);

        // Desktop must reject shared-host path-prefixed URIs.
        assert!(parse_site_uri_for(&rewritten_legacy, false).is_none());
        assert!(parse_site_uri_for(&https_legacy, false).is_none());

        // Reject invalid site keys and unrelated hosts.
        assert!(parse_site_uri_for("nsite://localhost/s-nothex/index.html", true).is_none());
        assert!(
            parse_site_uri_for(&format!("https://evil.example/{SAMPLE_KEY}/index.html"), true)
                .is_none()
        );
    }

    #[test]
    fn android_csp_explicitly_allows_per_site_origin_scripts() {
        let per_site_csp = build_sandbox_csp(SAMPLE_KEY, false, false, false);
        assert!(per_site_csp.contains(&format!(
            "script-src 'self' https://nsite.{SAMPLE_KEY}.localhost "
        )));
        assert!(per_site_csp.contains("frame-ancestors https://dioxus.index.html https://dioxus.localhost;"));
        assert!(!per_site_csp.contains("allow-same-origin"));

        let legacy_csp = build_sandbox_csp(SAMPLE_KEY, true, false, false);
        assert!(legacy_csp.contains(&format!(
            "script-src 'self' https://nsite.localhost/{SAMPLE_KEY}/ "
        )));
        assert!(legacy_csp.contains("frame-ancestors https://dioxus.index.html https://dioxus.localhost;"));
        assert!(!legacy_csp.contains("allow-same-origin"));

        let desktop_csp = build_sandbox_csp(SAMPLE_KEY, false, true, false);
        assert!(desktop_csp.contains("frame-ancestors 'self' dioxus: http://dioxus.localhost https://dioxus.localhost;"));
    }

    #[test]
    fn html_responses_never_cache_stale_nonces() {
        assert_eq!(cache_control_for_response("text/html; charset=utf-8"), "no-store");
        assert_eq!(cache_control_for_response("text/html"), "no-store");
        assert_eq!(
            cache_control_for_response("application/javascript; charset=utf-8"),
            "private, max-age=300"
        );
        assert_eq!(cache_control_for_response("image/png"), "private, max-age=300");
    }
}
