//! Bounded 48 MiB LRU decrypted media cache for Close Friends photos & stories.
//!
//! - Validates public HTTPS URLs (`is_public_media_url`) and safe raster/video
//!   MIME allowlists (`sanitize_encrypted_media_mime`, rejecting `image/svg+xml`).
//! - Downloads ciphertext under the 25 MiB streaming cap with `x` SHA-256 check.
//! - Decrypts AES-256-GCM (offloading to `tokio::task::spawn_blocking` on native).
//! - Renders via zero-copy `ObjectUrl` on Web (revoked on LRU eviction and logout)
//!   and bounded `data:<mime>;base64,...` URI on native desktop/Android.

use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

use lru::LruCache;
use nostrblue_protocol::close_friends::{sanitize_encrypted_media_mime, MediaEncryption};
use nostrblue_protocol::nip17_media::decrypt_nip17_file;
use nostrblue_protocol::validation::is_public_media_url;

use crate::stores::media::blossom_store;

/// Maximum aggregate plaintext bytes kept across decrypted media entries (48 MiB).
const MAX_CACHE_BYTES: usize = 48 * 1024 * 1024;
/// Maximum number of cache entries.
const MAX_CACHE_ENTRIES: usize = 96;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    url: String,
    key_hex: String,
    nonce_hex: String,
}

#[derive(Clone, Debug)]
struct CacheEntry {
    uri: String,
    byte_len: usize,
    is_object_url: bool,
}

struct MediaCacheState {
    lru: LruCache<CacheKey, CacheEntry>,
    total_bytes: usize,
}

impl MediaCacheState {
    fn new() -> Self {
        Self {
            lru: LruCache::new(NonZeroUsize::new(MAX_CACHE_ENTRIES).expect("cap > 0")),
            total_bytes: 0,
        }
    }

    fn evict_entry(entry: CacheEntry, total_bytes: &mut usize) {
        *total_bytes = total_bytes.saturating_sub(entry.byte_len);
        if entry.is_object_url {
            crate::platform::download::revoke_object_url(Some(&entry.uri));
        }
    }

    fn insert(&mut self, key: CacheKey, entry: CacheEntry) {
        if let Some(prev) = self.lru.pop(&key) {
            Self::evict_entry(prev, &mut self.total_bytes);
        }
        while self.total_bytes.saturating_add(entry.byte_len) > MAX_CACHE_BYTES
            || self.lru.len() >= MAX_CACHE_ENTRIES
        {
            let Some((_, oldest)) = self.lru.pop_lru() else {
                break;
            };
            Self::evict_entry(oldest, &mut self.total_bytes);
        }
        self.total_bytes = self.total_bytes.saturating_add(entry.byte_len);
        self.lru.put(key, entry);
    }

    fn clear(&mut self) {
        while let Some((_, entry)) = self.lru.pop_lru() {
            Self::evict_entry(entry, &mut self.total_bytes);
        }
        self.total_bytes = 0;
    }
}

static DECRYPTED_MEDIA_CACHE: LazyLock<Mutex<MediaCacheState>> =
    LazyLock::new(|| Mutex::new(MediaCacheState::new()));

/// Synchronous cache hit lookup (promotes key to MRU).
pub fn get_cached_uri(url: &str, encryption: &MediaEncryption) -> Option<String> {
    let key = CacheKey {
        url: url.to_string(),
        key_hex: encryption.key_hex.clone(),
        nonce_hex: encryption.nonce_hex.clone(),
    };
    let mut guard = DECRYPTED_MEDIA_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.lru.get(&key).map(|e| e.uri.clone())
}

/// Extract a trailing 64-hex SHA-256 hash from the final path segment of an
/// HTTPS URL (`/<sha256>` or `/<sha256>.<ext>`), ignoring query/fragment and
/// rejecting 64-hex directory prefixes.
fn extract_trailing_https_sha256(raw_url: &str) -> Option<String> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    let segment = parsed.path().trim_end_matches('/').rsplit('/').next()?;
    let stem = segment.split('.').next()?;
    if stem.len() == 64 && stem.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(stem.to_ascii_lowercase())
    } else {
        None
    }
}

/// Fetch, verify (`x`/`ox` SHA-256 + AES-256-GCM auth tag), decrypt, and cache
/// a Close Friends media blob, returning a renderable `blob:` or `data:` URI.
pub async fn fetch_and_decrypt_private_media(
    url: &str,
    mime: Option<&str>,
    encryption: &MediaEncryption,
    ciphertext_sha256: Option<String>,
    plaintext_sha256: Option<String>,
) -> Result<String, String> {
    if let Some(hit) = get_cached_uri(url, encryption) {
        return Ok(hit);
    }
    if !is_public_media_url(url) {
        return Err("Refusing non-public encrypted media URL".to_string());
    }
    if !encryption.is_valid() {
        return Err("Invalid AES-256-GCM parameters".to_string());
    }
    let safe_mime = sanitize_encrypted_media_mime(mime)
        .ok_or_else(|| "Unsupported or unsafe encrypted media MIME type".to_string())?;

    let expected_ciphertext_sha256 =
        ciphertext_sha256.or_else(|| extract_trailing_https_sha256(url));

    // Download ciphertext unauthenticated (never attaching BUD-11 auth or
    // escalating into 402 payment flows) with 25 MiB cap and SHA-256 check.
    let ciphertext = blossom_store::download_public_blob_unauthenticated(
        url,
        expected_ciphertext_sha256.as_deref(),
    )
    .await?;

    let attachment = encryption.to_nip17_attachment(
        url,
        safe_mime,
        expected_ciphertext_sha256,
        plaintext_sha256,
    );

    #[cfg(not(target_arch = "wasm32"))]
    let (uri, byte_len, is_object_url) = {
        use base64::engine::general_purpose::STANDARD as BASE64_STD;
        use base64::Engine;
        let mime_owned = safe_mime.to_string();
        tokio::task::spawn_blocking(move || {
            let plaintext = decrypt_nip17_file(&ciphertext, &attachment)?;
            let len = plaintext.len();
            let encoded = format!("data:{mime_owned};base64,{}", BASE64_STD.encode(&plaintext));
            Ok::<(String, usize, bool), String>((encoded, len, false))
        })
        .await
        .map_err(|e| format!("Decrypt worker panicked: {e}"))??
    };

    #[cfg(target_arch = "wasm32")]
    let (uri, byte_len, is_object_url) = {
        let plaintext = decrypt_nip17_file(&ciphertext, &attachment)?;
        let len = plaintext.len();
        if let Some(obj_url) = crate::platform::download::create_object_url(&plaintext, safe_mime) {
            (obj_url, len, true)
        } else {
            use base64::engine::general_purpose::STANDARD as BASE64_STD;
            use base64::Engine;
            let encoded = format!("data:{safe_mime};base64,{}", BASE64_STD.encode(&plaintext));
            (encoded, len, false)
        }
    };

    let key = CacheKey {
        url: url.to_string(),
        key_hex: encryption.key_hex.clone(),
        nonce_hex: encryption.nonce_hex.clone(),
    };
    let mut guard = DECRYPTED_MEDIA_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.insert(
        key,
        CacheEntry {
            uri: uri.clone(),
            byte_len,
            is_object_url,
        },
    );
    Ok(uri)
}

/// Revoke all cached `ObjectUrl`s and free memory (called on logout / memory trim).
pub fn clear_cache() {
    let mut guard = DECRYPTED_MEDIA_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_trailing_https_sha256_for_close_friends_media() {
        let hash = "b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553";
        assert_eq!(
            extract_trailing_https_sha256(&format!("https://cdn.example/{hash}")).as_deref(),
            Some(hash)
        );
        assert_eq!(
            extract_trailing_https_sha256(&format!(
                "https://cdn.example/media/{}.enc?v=1",
                hash.to_ascii_uppercase()
            ))
            .as_deref(),
            Some(hash)
        );
        assert_eq!(
            extract_trailing_https_sha256(&format!("https://cdn.example/{hash}/photo.jpg")),
            None
        );
        assert_eq!(
            extract_trailing_https_sha256(&format!("http://cdn.example/{hash}")),
            None
        );
    }
}
