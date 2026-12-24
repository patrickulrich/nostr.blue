//! Shared lazy loader for `public/hls-manager.js` (`window.hlsManager`).
//!
//! - On `web`: dynamically loads `/hls-manager.js` on demand via
//!   `platform::dom::ensure_script_loaded` (zero `include_str!` in WASM and
//!   zero cold-start `<script>` parse in `index.html`).
//! - On `native` (Desktop / Android WebView): keeps a single compiled-in copy
//!   of `hls-manager.js` injected idempotently into the WebView via
//!   `document::eval`, shared by both the live-stream video player and the
//!   persistent radio/music audio player.

use dioxus::prelude::*;

#[cfg(feature = "native")]
const HLS_MANAGER_INJECT_SCRIPT: &str = concat!(
    "if (window.hlsManager) { return true; }\n",
    "if (!window.hlsManagerInit) {\n",
    "  window.hlsManagerInit = (async () => {\n",
    "    try {\n",
    include_str!("../../../public/hls-manager.js"),
    "\n      return true;\n",
    "    } finally {\n",
    "      window.hlsManagerInit = null;\n",
    "    }\n",
    "  })();\n",
    "}\n",
    "await window.hlsManagerInit;\n",
    "return typeof window.hlsManager !== 'undefined';\n",
);

/// Ensure `window.hlsManager` is loaded and ready in the page/WebView.
pub(crate) async fn ensure_hls_manager() -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        crate::platform::dom::ensure_script_loaded("/hls-manager.js").await?;
        for _ in 0..10 {
            let check = document::eval("return typeof window.hlsManager !== 'undefined'")
                .await
                .map_err(|e| format!("Failed to confirm HLS manager: {:?}", e))?;
            if check.as_bool().unwrap_or(false) {
                return Ok(());
            }
            crate::platform::timer::sleep_ms(25).await;
        }
        Err("HLS manager did not become available".to_string())
    }
    #[cfg(feature = "native")]
    {
        // Fail closed when full Tor/SOCKS5 proxy is active: WebView XHR/media
        // fetches inside hls.js bypass the Rust SOCKS5 proxy and would leak
        // clearnet requests.
        if crate::platform::http::is_full_proxy_active() {
            return Err(
                "WebView HLS playback is disabled while full proxy mode is active to prevent clearnet leaks."
                    .to_string(),
            );
        }
        log::info!("[HLS] Ensuring HLS manager is available in WebView");
        let ready = document::eval(HLS_MANAGER_INJECT_SCRIPT)
            .await
            .map_err(|e| format!("Failed to inject HLS manager: {:?}", e))?;
        if ready.as_bool().unwrap_or(false) {
            Ok(())
        } else {
            Err("HLS manager unavailable after initialization".to_string())
        }
    }
}
