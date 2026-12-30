//! Sandboxed in-app browser host services for NIP-5A sites & NIP-5D napplets.

pub mod broker;
#[cfg(any(feature = "desktop", feature = "mobile_platform"))]
pub mod protocol_handler;
pub mod web_bridge;

/// Guest-side NIP-5D (`window.napplet`) + NIP-07 (`window.nostr`) shim script.
pub const NSITE_SHIM_JS: &str = include_str!("../../../public/nsite-shim.js");

/// Host-side static zero-interpolation `document::eval` bridge script.
pub const NSITE_HOST_BRIDGE_JS: &str = include_str!("../../../public/nsite-host-bridge.js");

/// Locate the opening `<head>` (or `<head ...>`) tag without matching `<header>`.
fn find_head_open_end(html: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("<head") {
        let start = search_from + rel;
        let after_idx = start + 5;
        let next_byte = bytes.get(after_idx).copied();
        let is_exact_head_tag = matches!(
            next_byte,
            Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')
        );
        if is_exact_head_tag
            && let Some(gt_rel) = html[start..].find('>')
        {
            return Some(start + gt_rel + 1);
        }
        search_from = after_idx.min(lower.len());
    }
    None
}

/// Inject the guest shim script (and optional ephemeral nonce `<meta>` tag)
/// cleanly into an HTML document right after `<head>` (or prepended when no
/// `<head>` tag exists).
///
/// - When `inline_script == true` (e.g. `srcdoc` fallback when Web SW is
///   unavailable), the shim JS is inlined with `data-nonce` + ephemeral `<meta>`.
/// - When `inline_script == false`, the shim is loaded via `<script src="...">`
///   preceded by `<meta name="nb-nsite-nonce" content="...">` when `nonce` is set.
pub fn inject_shim_into_html(
    html_bytes: &[u8],
    shim_src: &str,
    nonce: Option<&str>,
    inline_script: bool,
) -> Vec<u8> {
    let html = String::from_utf8_lossy(html_bytes);
    let safe_nonce: Option<String> = nonce
        .map(|n| n.chars().filter(|c| c.is_ascii_hexdigit()).collect::<String>())
        .filter(|s| !s.is_empty());
    let meta_tag = match safe_nonce.as_deref() {
        Some(n) => format!("<meta name=\"nb-nsite-nonce\" content=\"{n}\">"),
        None => String::new(),
    };
    let script_tag = if inline_script {
        let escaped_js = NSITE_SHIM_JS.replace("</script", "<\\/script");
        match safe_nonce.as_deref() {
            Some(n) => format!("<script data-nonce=\"{n}\">{escaped_js}</script>"),
            None => format!("<script>{escaped_js}</script>"),
        }
    } else {
        format!("<script src=\"{shim_src}\"></script>")
    };
    let tag = format!("{meta_tag}{script_tag}");

    if let Some(insert_at) = find_head_open_end(&html) {
        let mut out = String::with_capacity(html.len() + tag.len() + 1);
        out.push_str(&html[..insert_at]);
        out.push_str(&tag);
        out.push_str(&html[insert_at..]);
        return out.into_bytes();
    }
    let mut out = String::with_capacity(html.len() + tag.len() + 1);
    out.push_str(&tag);
    out.push_str(&html);
    out.into_bytes()
}

/// Generate a random 128-bit lowercase hex handshake nonce.
pub fn generate_bridge_nonce() -> String {
    let mut buf = [0u8; 16];
    getrandom::getrandom(&mut buf).expect("OS CSPRNG unavailable for nsite bridge nonce");
    hex::encode(buf)
}

/// Compute the iframe `src` URL for an active site on the current platform
/// (omitting any nonce query parameter; the nonce is passed via ephemeral `<meta>`).
pub fn iframe_url_for_site(site_key: &str, path: &str) -> String {
    let clean_path = nostrblue_protocol::nsite::normalize_and_validate_path(path)
        .unwrap_or_else(|_| "/".to_string());
    #[cfg(feature = "desktop")]
    {
        format!("nsite://{site_key}{clean_path}")
    }
    #[cfg(feature = "mobile_platform")]
    {
        // WRY Android rewrites `https://nsite.<host>.localhost/<path>` to
        // `nsite://<host>.localhost/<path>`, giving each site its own dedicated
        // per-site origin instead of sharing `https://nsite.localhost/`.
        format!("https://nsite.{site_key}.localhost{clean_path}")
    }
    #[cfg(feature = "web")]
    {
        format!("/__nsite__/{site_key}{clean_path}")
    }
    #[cfg(not(any(feature = "desktop", feature = "mobile_platform", feature = "web")))]
    {
        format!("nsite://{site_key}{clean_path}")
    }
}

/// Expected `MessageEvent.origin` sent by the sandboxed iframe on this platform.
pub fn expected_iframe_origin(site_key: &str) -> String {
    #[cfg(feature = "desktop")]
    {
        format!("nsite://{site_key}")
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = site_key;
        // Web & Android sandboxes omit `allow-same-origin`, so postMessage
        // always arrives with serialized opaque origin `"null"`.
        "null".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inject_shim_skips_header_and_targets_head() {
        let html = b"<html><body><header>Top</header><p>Body</p></body></html>";
        let out = String::from_utf8(inject_shim_into_html(html, "/__nb_shim__.js", Some("abcd1234"), false)).unwrap();
        // Must NOT inject inside <header> — should prepend before <html>.
        assert!(out.starts_with("<meta name=\"nb-nsite-nonce\" content=\"abcd1234\"><script src=\"/__nb_shim__.js\"></script><html>"));
        assert!(out.contains("<header>Top</header>"));

        let html_with_head = b"<html><HEAD lang=\"en\"><title>T</title></HEAD><body><header>H</header></body></html>";
        let out2 = String::from_utf8(inject_shim_into_html(html_with_head, "/__nb_shim__.js", Some("deadbeef"), false)).unwrap();
        assert!(out2.contains("<HEAD lang=\"en\"><meta name=\"nb-nsite-nonce\" content=\"deadbeef\"><script src=\"/__nb_shim__.js\"></script><title>T</title>"));
    }
}
