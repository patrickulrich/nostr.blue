//! Web PWA `share_target` CacheStorage bridge (`nostr-blue-share-v1`).
//!
//! `public/sw.js` intercepts `POST /share-target`, stores shared text/files in
//! the `nostr-blue-share-v1` CacheStorage bucket under `/__share__/<id>/*`, and
//! redirects with HTTP `303` to `/share?id=<id>`. This module reads those staged
//! entries lazily into Rust without base64 bloat and cleans them up on consume,
//! cancel, or logout.

use serde::Deserialize;

#[cfg(all(feature = "web", target_arch = "wasm32"))]
const SHARE_CACHE_NAME: &str = "nostr-blue-share-v1";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebSharedFileMeta {
    pub id: String,
    #[serde(default)]
    pub cache_key: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebShareBatchMeta {
    pub id: String,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub files: Vec<WebSharedFileMeta>,
}

fn is_valid_share_id(share_id: &str) -> bool {
    !share_id.is_empty()
        && share_id.len() <= 64
        && share_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn is_safe_share_cache_key(cache_key: &str) -> bool {
    cache_key.starts_with("/__share__/")
        && !cache_key.contains("..")
        && !cache_key.contains('\\')
        && !cache_key.chars().any(|c| c.is_control())
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn open_share_cache() -> Result<web_sys::Cache, String> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or_else(|| "Window unavailable".to_string())?;
    let caches = window
        .caches()
        .map_err(|_| "CacheStorage unavailable".to_string())?;
    let val = JsFuture::from(caches.open(SHARE_CACHE_NAME))
        .await
        .map_err(|_| "Failed to open share CacheStorage".to_string())?;
    val.dyn_into::<web_sys::Cache>()
        .map_err(|_| "Unexpected CacheStorage handle".to_string())
}

/// Load the staged JSON metadata for a PWA `share_target` batch from CacheStorage.
pub async fn load_share_batch_meta(share_id: &str) -> Result<Option<WebShareBatchMeta>, String> {
    if !is_valid_share_id(share_id) {
        return Ok(None);
    }

    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        use wasm_bindgen::JsCast;
        use wasm_bindgen_futures::JsFuture;

        let cache = open_share_cache().await?;
        let key = format!("/__share__/{share_id}/meta.json");
        let matched = JsFuture::from(cache.match_with_str(&key))
            .await
            .map_err(|_| "Failed to query share metadata".to_string())?;
        if matched.is_undefined() || matched.is_null() {
            return Ok(None);
        }
        let resp: web_sys::Response = matched
            .dyn_into()
            .map_err(|_| "Invalid cached response for share metadata".to_string())?;
        let text_promise = resp
            .text()
            .map_err(|_| "Failed to read share metadata body".to_string())?;
        let text_val = JsFuture::from(text_promise)
            .await
            .map_err(|_| "Failed to resolve share metadata text".to_string())?;
        let raw = text_val
            .as_string()
            .ok_or_else(|| "Share metadata was not a string".to_string())?;
        let parsed = serde_json::from_str::<WebShareBatchMeta>(&raw)
            .map_err(|e| format!("Invalid share metadata JSON: {e}"))?;
        Ok(Some(parsed))
    }

    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        let _ = share_id;
        Ok(None)
    }
}

/// Read raw bytes of a staged shared file directly from CacheStorage (`Response::array_buffer`).
pub async fn read_share_file_bytes(cache_key: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    if !is_safe_share_cache_key(cache_key) {
        return Err("Invalid share cache key".to_string());
    }

    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        use wasm_bindgen::JsCast;
        use wasm_bindgen_futures::JsFuture;

        let cache = open_share_cache().await?;
        let matched = JsFuture::from(cache.match_with_str(cache_key))
            .await
            .map_err(|_| "Failed to read shared file from cache".to_string())?;
        if matched.is_undefined() || matched.is_null() {
            return Err("Shared file is no longer available in browser cache".to_string());
        }
        let resp: web_sys::Response = matched
            .dyn_into()
            .map_err(|_| "Invalid cached response for shared file".to_string())?;
        let ab_promise = resp
            .array_buffer()
            .map_err(|_| "Failed to read shared file bytes".to_string())?;
        let ab_val = JsFuture::from(ab_promise)
            .await
            .map_err(|_| "Failed to resolve shared file buffer".to_string())?;
        let u8_arr = js_sys::Uint8Array::new(&ab_val);
        let len = u8_arr.byte_length() as usize;
        if len > max_bytes {
            return Err(format!(
                "File exceeds {} MB limit",
                max_bytes / (1024 * 1024)
            ));
        }
        Ok(u8_arr.to_vec())
    }

    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        let _ = (cache_key, max_bytes);
        Err("Web share cache is only available in browser WASM".to_string())
    }
}

/// Delete all CacheStorage entries belonging to `share_id` (meta + staged files).
pub async fn delete_share_batch(share_id: &str) {
    if !is_valid_share_id(share_id) {
        return;
    }

    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        use wasm_bindgen::JsCast;
        use wasm_bindgen_futures::JsFuture;

        let Ok(cache) = open_share_cache().await else {
            return;
        };
        let prefix = format!("/__share__/{share_id}/");
        if let Ok(keys_val) = JsFuture::from(cache.keys()).await
            && let Ok(arr) = keys_val.dyn_into::<js_sys::Array>()
        {
            for item in arr.iter() {
                if let Ok(req) = item.dyn_into::<web_sys::Request>() {
                    let req_url = req.url();
                    if let Ok(parsed) = web_sys::Url::new(&req_url)
                        && parsed.pathname().starts_with(&prefix)
                    {
                        let _ = JsFuture::from(cache.delete_with_request(&req)).await;
                    }
                }
            }
        }
    }

    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        let _ = share_id;
    }
}

/// Delete the entire `nostr-blue-share-v1` CacheStorage bucket (invoked on logout).
pub async fn clear_all_web_share_caches() {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        use wasm_bindgen_futures::JsFuture;

        if let Some(window) = web_sys::window()
            && let Ok(caches) = window.caches()
        {
            let _ = JsFuture::from(caches.delete(SHARE_CACHE_NAME)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_id_and_cache_key_validation_blocks_traversal() {
        assert!(is_valid_share_id("abc123_def-456"));
        assert!(!is_valid_share_id(""));
        assert!(!is_valid_share_id("../escape"));
        assert!(!is_valid_share_id("foo/bar"));

        assert!(is_safe_share_cache_key("/__share__/abc123/file/0"));
        assert!(!is_safe_share_cache_key("/__share__/abc123/../secret"));
        assert!(!is_safe_share_cache_key("/assets/app.wasm"));
    }

    #[test]
    fn web_share_batch_meta_deserializes_sw_payload() {
        let raw = r#"{
            "id": "batch42",
            "createdAt": 1735390000000,
            "title": "Demo",
            "text": "Hello https://example.com",
            "url": "https://example.com",
            "files": [
                {
                    "id": "f_0",
                    "cacheKey": "/__share__/batch42/file/0",
                    "name": "photo.png",
                    "mimeType": "image/png",
                    "sizeBytes": 2048,
                    "error": null
                }
            ]
        }"#;
        let parsed: WebShareBatchMeta = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.id, "batch42");
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].cache_key, "/__share__/batch42/file/0");
    }
}
