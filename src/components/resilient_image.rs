//! Resilient progressive image component with:
//! - Pure-Rust BlurHash / ThumbHash placeholder background (`nostrblue_protocol::media_placeholder`)
//! - Exact `aspect-ratio` reservation from NIP-92 `imeta` `dim` or `MEDIA_ASPECT_CACHE` (zero CLS)
//! - Ordered multi-step failover: `imeta` `fallback` URLs -> cached Blossom hit ->
//!   configured Blossom servers -> lazy author kind-10063 Blossom server lookup

use crate::stores::media::active_media::{
    build_blossom_failover_urls, extract_blossom_sha256_and_ext, get_cached_aspect_tracked,
    is_hex_sha256, record_aspect_ratio,
};
use crate::stores::media::{blossom_store, blossom_uri};
use dioxus::prelude::*;
use nostr::key::PublicKey;
use nostrblue_protocol::media_placeholder::media_placeholder_data_url;
use std::cell::RefCell;
use std::num::NonZeroUsize;
#[cfg(not(feature = "web"))]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(not(feature = "web"))]
static NEXT_IMG_DOM_ID: AtomicU64 = AtomicU64::new(1);

type PlaceholderKey = (Option<String>, Option<String>);
type PlaceholderCache = RefCell<lru::LruCache<PlaceholderKey, Option<String>>>;

thread_local! {
    /// Tiny synchronous LRU for decoded BlurHash/ThumbHash placeholder data
    /// URLs. Avoids spawning a permanent `use_memo` async task + unbounded
    /// channel per mounted avatar/image (`dioxus-signals 0.7.10`).
    static PLACEHOLDER_LRU: PlaceholderCache =
        RefCell::new(lru::LruCache::new(NonZeroUsize::new(128).expect("non-zero")));
}

/// Synchronously resolve a BlurHash/ThumbHash data URL with O(1) LRU caching
/// and zero allocations/tasks when neither hash is present (all `UserAvatar`s).
pub(crate) fn cached_placeholder_data_url(
    thumbhash: Option<&str>,
    blurhash: Option<&str>,
) -> Option<String> {
    if thumbhash.is_none() && blurhash.is_none() {
        return None;
    }
    let key = (thumbhash.map(str::to_string), blurhash.map(str::to_string));
    PLACEHOLDER_LRU.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
        let decoded = media_placeholder_data_url(thumbhash, blurhash, 24, 24);
        cache.put(key, decoded.clone());
        decoded
    })
}

fn build_phase1_failovers(
    url: &str,
    fallbacks: &[String],
    sha: Option<&str>,
) -> Vec<String> {
    let sha_for_cache = sha
        .filter(|s| is_hex_sha256(s))
        .map(|s| s.to_ascii_lowercase())
        .or_else(|| extract_blossom_sha256_and_ext(url).map(|(h, _)| h));
    let cached = sha_for_cache
        .as_deref()
        .and_then(blossom_uri::cached_url);
    let servers = blossom_store::get_servers();
    build_blossom_failover_urls(url, fallbacks, sha, cached.as_deref(), &servers)
}

#[derive(Props, Clone, PartialEq)]
pub struct ResilientImageProps {
    pub url: String,
    #[props(default = "Image".to_string())]
    pub alt: String,
    #[props(default = "w-full h-auto".to_string())]
    pub class: String,
    #[props(default)]
    pub container_class: String,
    #[props(default)]
    pub dim: Option<(u32, u32)>,
    #[props(default)]
    pub blurhash: Option<String>,
    #[props(default)]
    pub thumbhash: Option<String>,
    #[props(default)]
    pub fallbacks: Vec<String>,
    #[props(default)]
    pub sha256: Option<String>,
    #[props(default)]
    pub author_pubkey: Option<String>,
    #[props(default = "lazy".to_string())]
    pub loading: String,
    /// When true, reserves `aspect-ratio` on the wrapper container from `dim`
    /// or `MEDIA_ASPECT_CACHE` to eliminate feed CLS before load.
    #[props(default = true)]
    pub reserve_aspect: bool,
    /// Optional fallback callback invoked when all candidate URLs have failed.
    #[props(default)]
    pub on_all_failed: Option<EventHandler<()>>,
}

#[component]
pub fn ResilientImage(props: ResilientImageProps) -> Element {
    let url_prop = props.url.clone();
    let fallbacks_prop = props.fallbacks.clone();
    let sha_prop = props.sha256.clone();
    let author_prop = props.author_pubkey.clone();
    let blurhash_prop = props.blurhash.clone();
    let thumbhash_prop = props.thumbhash.clone();

    let resolved_sha = sha_prop
        .as_deref()
        .filter(|s| is_hex_sha256(s))
        .map(|s| s.to_ascii_lowercase())
        .or_else(|| extract_blossom_sha256_and_ext(&url_prop).map(|(h, _)| h));

    let mut prev_url = use_signal(|| url_prop.clone());
    let mut active_src = use_signal(|| url_prop.clone());
    // Computed lazily inside `onerror` (zero async `use_memo` tasks, zero
    // Blossom reads, and zero allocations on the happy path).
    let mut failover_candidates = use_signal(Vec::<String>::new);
    let mut next_candidate_idx = use_signal(|| 0usize);
    let mut author_servers_checked = use_signal(|| false);
    let mut loaded = use_signal(|| false);
    let mut failed = use_signal(|| false);
    let stale = crate::hooks::use_stale_guard();
    #[cfg(not(feature = "web"))]
    let img_dom_id = use_hook(|| format!("ri-{}", NEXT_IMG_DOM_ID.fetch_add(1, Ordering::Relaxed)));

    // Reset state ONLY when the primary URL actually changes (component reuse in feeds).
    use_effect(use_reactive!(|url_prop| {
        if *prev_url.peek() == url_prop {
            return;
        }
        prev_url.set(url_prop.clone());
        let _ = stale.bump();
        active_src.set(url_prop.clone());
        failover_candidates.write().clear();
        next_candidate_idx.set(0);
        author_servers_checked.set(false);
        loaded.set(false);
        failed.set(false);
    }));

    // O(1) tracked aspect-ratio lookup when imeta `dim` is absent.
    let effective_dim = props.dim.or_else(|| get_cached_aspect_tracked(&url_prop));

    // Synchronously decode ThumbHash / BlurHash placeholder via thread-local
    // LRU (fast-paths to `None` with zero tasks for avatars without hashes).
    let placeholder_bg =
        cached_placeholder_data_url(thumbhash_prop.as_deref(), blurhash_prop.as_deref());

    let container_style = if props.reserve_aspect {
        if let Some((w, h)) = effective_dim {
            if w > 0 && h > 0 {
                format!("aspect-ratio: {w} / {h};")
            } else {
                String::new()
            }
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let current_src = active_src.read().clone();
    let is_loaded = *loaded.read();
    let is_failed = *failed.read();

    let url_for_load = url_prop.clone();
    let sha_for_load = resolved_sha.clone();
    let src_for_load = current_src.clone();
    #[cfg(not(feature = "web"))]
    let needs_native_dim = props.dim.is_none() && effective_dim.is_none();
    #[cfg(not(feature = "web"))]
    let img_dom_id_for_attr = img_dom_id.clone();
    #[cfg(not(feature = "web"))]
    let img_dom_id_for_load = img_dom_id.clone();
    let url_for_err = url_prop.clone();
    let sha_for_err = resolved_sha.clone();
    let fallbacks_for_err = fallbacks_prop.clone();
    let on_all_failed = props.on_all_failed;

    if is_failed {
        return rsx! {
            div {
                class: "relative overflow-hidden bg-muted/60 flex items-center justify-center text-xs text-muted-foreground min-h-[4rem] {props.container_class}",
                style: "{container_style}",
                span { class: "px-3 py-2 text-center truncate", "Image unavailable" }
            }
        };
    }

    let img_opacity = if is_loaded || placeholder_bg.is_none() {
        "opacity-100"
    } else {
        "opacity-0"
    };

    rsx! {
        div {
            class: "relative overflow-hidden {props.container_class}",
            style: "{container_style}",
            if let Some(ref bg) = placeholder_bg {
                if !is_loaded {
                    img {
                        src: "{bg}",
                        alt: "",
                        aria_hidden: "true",
                        class: "absolute inset-0 w-full h-full object-cover scale-105 blur-sm pointer-events-none select-none",
                    }
                }
            }
            img {
                id: {
                    #[cfg(not(feature = "web"))]
                    {
                        img_dom_id_for_attr
                    }
                    #[cfg(feature = "web")]
                    {
                        String::new()
                    }
                },
                src: "{current_src}",
                alt: "{props.alt}",
                class: "{props.class} transition-opacity duration-200 {img_opacity}",
                loading: "{props.loading}",
                decoding: "async",
                onload: move |_evt: Event<ImageData>| {
                    loaded.set(true);
                    if let Some(ref sha) = sha_for_load
                        && src_for_load != url_for_load {
                            blossom_uri::record_hit(sha, &src_for_load);
                        }
                    #[cfg(feature = "web")]
                    {
                        // Work around upstream dioxus-web 0.7.10 bug in `events/load.rs`:
                        // `HasImageData::as_any` returns `&web_sys::Event`, whereas
                        // `WebEventExt::try_as_web_event` tries to downcast to
                        // `WebImageEvent` and always returns `None` (making `as_web_event()`
                        // panic on every image load). Downcasting directly to
                        // `web_sys::Event` succeeds safely and never panics.
                        if let Some(target) = _evt
                            .data
                            .downcast::<web_sys::Event>()
                            .and_then(|e| e.target())
                        {
                            let w = js_sys::Reflect::get(
                                target.as_ref(),
                                &wasm_bindgen::JsValue::from_str("naturalWidth"),
                            )
                            .ok()
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0) as u32;
                            let h = js_sys::Reflect::get(
                                target.as_ref(),
                                &wasm_bindgen::JsValue::from_str("naturalHeight"),
                            )
                            .ok()
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0) as u32;
                            if w > 0 && h > 0 {
                                record_aspect_ratio(&url_for_load, w, h);
                            }
                        }
                    }
                    #[cfg(not(feature = "web"))]
                    if needs_native_dim {
                        let dom_id = img_dom_id_for_load.clone();
                        let url_key = url_for_load.clone();
                        let req = stale.bump();
                        spawn(async move {
                            let dom_id_js =
                                serde_json::to_string(&dom_id).unwrap_or_else(|_| "\"\"".to_string());
                            let script = format!(
                                "const el = document.getElementById({dom_id_js}); return el ? [el.naturalWidth || 0, el.naturalHeight || 0] : [0, 0];"
                            );
                            if let Ok(dims) = document::eval(&script).await
                                && !stale.is_stale(req)
                                    && let Some(arr) = dims.as_array() {
                                        let w = arr.first().and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                                        let h = arr.get(1).and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                                        if w > 0 && h > 0 {
                                            record_aspect_ratio(&url_key, w, h);
                                        }
                                    }
                        });
                    }
                },
                onerror: move |_| {
                    let idx = *next_candidate_idx.peek();
                    // Lazily build phase-1 failover candidates on the first error
                    // so healthy images never allocate or touch Blossom state.
                    let candidates = if idx == 0 {
                        let fresh = build_phase1_failovers(
                            &url_for_err,
                            &fallbacks_for_err,
                            sha_for_err.as_deref(),
                        );
                        failover_candidates.set(fresh.clone());
                        fresh
                    } else {
                        failover_candidates.peek().clone()
                    };
                    if let Some(next_url) = candidates.get(idx).cloned() {
                        next_candidate_idx.set(idx + 1);
                        active_src.set(next_url);
                        return;
                    }
                    // Phase-2 Blossom failover: lazily fetch author's kind-10063
                    // Blossom servers once when a content-addressed SHA-256 is known.
                    if !*author_servers_checked.peek()
                        && let (Some(sha), Some(author_hex)) =
                            (sha_for_err.clone(), author_prop.clone())
                        {
                            author_servers_checked.set(true);
                            let primary = url_for_err.clone();
                            let fbs = fallbacks_for_err.clone();
                            let existing = candidates.clone();
                            let req = stale.bump();
                            spawn(async move {
                                if let Ok(pk) = PublicKey::from_hex(&author_hex) {
                                    let servers: Vec<String> =
                                        blossom_uri::fetch_author_servers(&pk)
                                            .await
                                            .into_iter()
                                            .map(|u| u.to_string())
                                            .collect();
                                    if stale.is_stale(req) {
                                        return;
                                    }
                                    let extra: Vec<String> = build_blossom_failover_urls(
                                        &primary,
                                        &fbs,
                                        Some(&sha),
                                        None,
                                        &servers,
                                    )
                                    .into_iter()
                                    .filter(|u| !existing.contains(u))
                                    .collect();
                                    if !extra.is_empty() {
                                        let mut updated = existing;
                                        let resume_at = updated.len();
                                        updated.extend(extra);
                                        if let Some(first_extra) = updated.get(resume_at).cloned() {
                                            failover_candidates.set(updated);
                                            next_candidate_idx.set(resume_at + 1);
                                            active_src.set(first_extra);
                                            return;
                                        }
                                    }
                                }
                                if stale.is_stale(req) {
                                    return;
                                }
                                failed.set(true);
                                if let Some(handler) = on_all_failed {
                                    handler.call(());
                                }
                            });
                            return;
                        }
                    failed.set(true);
                    if let Some(handler) = on_all_failed {
                        handler.call(());
                    }
                },
            }
        }
    }
}
