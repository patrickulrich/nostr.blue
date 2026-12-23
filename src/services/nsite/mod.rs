//! Sandboxed in-app browser host services for NIP-5A sites & NIP-5D napplets.

pub mod broker;
#[cfg(any(feature = "desktop", feature = "mobile_platform"))]
pub mod protocol_handler;
pub mod web_bridge;

/// Guest-side NIP-5D (`window.napplet`) + NIP-07 (`window.nostr`) shim script.
pub const NSITE_SHIM_JS: &str = include_str!("../../../public/nsite-shim.js");

/// Host-side static zero-interpolation `document::eval` bridge script.
pub const NSITE_HOST_BRIDGE_JS: &str = include_str!("../../../public/nsite-host-bridge.js");

/// Inject the guest shim script cleanly into an HTML document (right after `<head>`
/// or prepended when no `<head>` exists).
pub fn inject_shim_into_html(html_bytes: &[u8], shim_src: &str, inline_fallback: Option<&str>) -> Vec<u8> {
    let html = String::from_utf8_lossy(html_bytes);
    let tag = match inline_fallback {
        Some(nonce) => {
            // For `srcdoc` fallback (when SW is unavailable), inline the shim with nonce attribute.
            let safe_nonce: String = nonce.chars().filter(|c| c.is_ascii_hexdigit()).collect();
            let escaped_js = NSITE_SHIM_JS.replace("</script", "<\\/script");
            format!("<script data-nonce=\"{safe_nonce}\">{escaped_js}</script>")
        }
        None => format!("<script src=\"{shim_src}\"></script>"),
    };

    let lower = html.to_ascii_lowercase();
    if let Some(head_start) = lower.find("<head")
        && let Some(gt_rel) = html[head_start..].find('>')
    {
        let insert_at = head_start + gt_rel + 1;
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
    let _ = getrandom::getrandom(&mut buf);
    hex::encode(buf)
}

/// Compute the iframe `src` URL for an active site on the current platform.
pub fn iframe_url_for_site(site_key: &str, path: &str, nonce: &str) -> String {
    let clean_path = nostrblue_protocol::nsite::normalize_and_validate_path(path)
        .unwrap_or_else(|_| "/".to_string());
    #[cfg(feature = "desktop")]
    {
        format!("nsite://{site_key}{clean_path}?_nb_nonce={nonce}")
    }
    #[cfg(feature = "mobile_platform")]
    {
        format!("https://nsite.localhost/{site_key}{clean_path}?_nb_nonce={nonce}")
    }
    #[cfg(feature = "web")]
    {
        format!("/__nsite__/{site_key}{clean_path}?_nb_nonce={nonce}")
    }
    #[cfg(not(any(feature = "desktop", feature = "mobile_platform", feature = "web")))]
    {
        format!("nsite://{site_key}{clean_path}?_nb_nonce={nonce}")
    }
}
