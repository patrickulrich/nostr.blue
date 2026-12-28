//! Local Blossom Cache client (`http://127.0.0.1:24242`) per
//! `/home/patrick/blossom/implementations/local-blossom-cache.md`.
//!
//! Probes `HEAD http://127.0.0.1:24242/` with a short timeout (skipped on
//! HTTPS web pages to avoid mixed-content errors). When a local cache daemon
//! is running and enabled in `BlossomPrefsData`, blob readers (`blossom_uri`,
//! `ResilientImage`, `/blossom`, and NIP-5A/5D `nsite` blob fetcher) try the
//! local cache first with `xs`/`as` proxy hints.

use dioxus::prelude::*;
use futures::future::{select, Either};
use serde::{Deserialize, Serialize};

/// Canonical local Blossom cache address (port 24242 matches kind 24242).
pub const LOCAL_BLOSSOM_CACHE_URL: &str = "http://127.0.0.1:24242";

/// Live availability status of the local Blossom cache daemon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalCacheStatus {
    #[default]
    Unknown,
    Available,
    Unavailable,
    Disabled,
}

/// Session-cached reachability of `http://127.0.0.1:24242`.
pub static LOCAL_CACHE_STATUS: GlobalSignal<LocalCacheStatus> =
    Signal::global(|| LocalCacheStatus::Unknown);

/// Probe `HEAD http://127.0.0.1:24242/` with a tight 250ms timeout.
pub async fn probe_local_blossom_cache() -> LocalCacheStatus {
    if !super::BLOSSOM_PREFS.peek().use_local_blossom_cache {
        *LOCAL_CACHE_STATUS.write() = LocalCacheStatus::Disabled;
        return LocalCacheStatus::Disabled;
    }
    // On HTTPS web pages, fetching `http://127.0.0.1:24242` may trigger mixed-
    // content console warnings on some browsers; skip automatically on HTTPS web.
    if crate::stores::media::blossom_uri::is_https_page() {
        *LOCAL_CACHE_STATUS.write() = LocalCacheStatus::Unavailable;
        return LocalCacheStatus::Unavailable;
    }
    let Ok(client) = crate::platform::http::http_client_cloned() else {
        *LOCAL_CACHE_STATUS.write() = LocalCacheStatus::Unavailable;
        return LocalCacheStatus::Unavailable;
    };
    let req = client.head(format!("{LOCAL_BLOSSOM_CACHE_URL}/"));
    #[cfg(not(target_arch = "wasm32"))]
    let req = req.timeout(std::time::Duration::from_millis(250));
    let send_fut = Box::pin(req.send());
    let timeout_fut = Box::pin(crate::platform::timer::sleep_ms(250));
    let status = match select(send_fut, timeout_fut).await {
        Either::Left((Ok(resp), _)) if resp.status().is_success() => LocalCacheStatus::Available,
        _ => LocalCacheStatus::Unavailable,
    };
    *LOCAL_CACHE_STATUS.write() = status;
    status
}

/// Synchronous check for whether local cache URLs should be prepended.
pub fn is_local_cache_available() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    super::BLOSSOM_PREFS.peek().use_local_blossom_cache
        && *LOCAL_CACHE_STATUS.peek() == LocalCacheStatus::Available
}

/// Construct a local Blossom cache proxy URL:
/// `http://127.0.0.1:24242/<sha256>[.<ext>][?xs=...&as=...]`
pub fn build_local_cache_url(
    sha256: &str,
    extension: Option<&str>,
    server_hints: &[String],
    author_hints: &[String],
) -> Option<String> {
    if !super::is_valid_sha256(sha256) {
        return None;
    }
    let path = match extension.map(str::trim).filter(|e| !e.is_empty()) {
        Some(ext) => format!("{sha256}.{}", ext.trim_start_matches('.')),
        None => sha256.to_string(),
    };
    let mut url = url::Url::parse(&format!("{LOCAL_BLOSSOM_CACHE_URL}/{path}")).ok()?;
    {
        let mut pairs = url.query_pairs_mut();
        for server in server_hints {
            let trimmed = server.trim();
            if !trimmed.is_empty() {
                pairs.append_pair("xs", trimmed);
            }
        }
        for author in author_hints {
            let trimmed = author.trim();
            if trimmed.len() == 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
                pairs.append_pair("as", &trimmed.to_ascii_lowercase());
            }
        }
    }
    Some(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_local_cache_url_with_bud10_proxy_hints() {
        let sha = "b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553";
        let pk = "ec4425ff5e9446080d2f70440188e3ca5d6da8713db7bdeef73d0ed54d9093f0";
        let url = build_local_cache_url(
            sha,
            Some("pdf"),
            &["cdn.example.com".to_string()],
            &[pk.to_string()],
        )
        .unwrap();
        assert_eq!(
            url,
            format!("http://127.0.0.1:24242/{sha}.pdf?xs=cdn.example.com&as={pk}")
        );
    }

    #[test]
    fn rejects_invalid_sha256_for_local_cache_url() {
        assert!(build_local_cache_url("not-a-hash", Some("png"), &[], &[]).is_none());
    }
}
