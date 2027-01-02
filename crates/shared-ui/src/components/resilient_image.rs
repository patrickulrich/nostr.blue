//! Resilient progressive image component with:
//! - Pure-Rust BlurHash / ThumbHash placeholder background (`nostrblue_protocol::media_placeholder`)
//! - Exact `aspect-ratio` reservation from NIP-92 `imeta` `dim` or `MEDIA_ASPECT_CACHE` (zero CLS)
//! - Ordered multi-step failover: `imeta` `fallback` URLs -> cached Blossom hit ->
//!   configured Blossom servers -> lazy author kind-10063 Blossom server lookup

use crate::stores::media::active_media::{
    build_blossom_failover_urls, extract_blossom_sha256_and_ext, get_cached_aspect_tracked,
    is_hex_sha256, record_aspect_ratio,
};
use crate::stores::media::blossom_store::{self, ReadAuthContext};
use crate::stores::media::blossom_uri::{self, ReadAuthFetchOutcome};
use crate::stores::ui::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use dioxus::prelude::*;
use nostr::key::PublicKey;
use nostrblue_icons::LockIcon;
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
pub fn cached_placeholder_data_url(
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

fn bytes_to_display_src(bytes: &[u8], mime_type: &str) -> (String, Option<String>) {
    if let Some(obj_url) = crate::platform::download::create_object_url(bytes, mime_type) {
        return (obj_url.clone(), Some(obj_url));
    }
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let encoded = STANDARD.encode(bytes);
    (format!("data:{mime_type};base64,{encoded}"), None)
}

fn replace_owned_object_url(mut slot: Signal<Option<String>>, next: Option<String>) {
    let prev = slot.write().take();
    if let Some(old) = prev {
        crate::platform::download::revoke_object_url(Some(&old));
    }
    if let Some(url) = next {
        slot.set(Some(url));
    }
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
    /// Security context governing reactive BUD-11 `401` read-auth fallback.
    /// Defaults to `PublicMedia`; private encrypted viewers MUST pass `PrivateEncrypted`.
    #[props(default = ReadAuthContext::PublicMedia)]
    pub read_auth_context: ReadAuthContext,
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
    let read_auth_context = props.read_auth_context;

    let resolved_sha = sha_prop
        .as_deref()
        .filter(|s| is_hex_sha256(s))
        .map(|s| s.to_ascii_lowercase())
        .or_else(|| extract_blossom_sha256_and_ext(&url_prop).map(|(h, _)| h));

    let mut prev_url = use_signal(|| url_prop.clone());
    let mut active_src = use_signal(|| url_prop.clone());
    let owned_object_url = use_signal(|| None::<String>);
    // Computed lazily inside `onerror` (zero async `use_memo` tasks, zero
    // Blossom reads, and zero allocations on the happy path).
    let mut failover_candidates = use_signal(Vec::<String>::new);
    let mut next_candidate_idx = use_signal(|| 0usize);
    let mut author_servers_checked = use_signal(|| false);
    let mut read_auth_tried = use_signal(|| false);
    let mut read_auth_consent = use_signal(|| None::<(String, String, String)>);
    let mut read_auth_signer_host = use_signal(|| None::<String>);
    let mut read_auth_unlocking = use_signal(|| false);
    let mut read_auth_error = use_signal(|| None::<String>);
    let mut loaded = use_signal(|| false);
    let mut failed = use_signal(|| false);
    let stale = crate::hooks::use_stale_guard();
    #[cfg(not(feature = "web"))]
    let img_dom_id = use_hook(|| format!("ri-{}", NEXT_IMG_DOM_ID.fetch_add(1, Ordering::Relaxed)));

    // Revoke any Blob object URL allocated for reactive BUD-11 `t=get` read-auth on unmount.
    use_drop(move || {
        let prev = owned_object_url.peek().clone();
        if let Some(old) = prev {
            crate::platform::download::revoke_object_url(Some(&old));
        }
    });

    // Reset state ONLY when the primary URL actually changes (component reuse in feeds).
    use_effect(use_reactive!(|url_prop| {
        if *prev_url.peek() == url_prop {
            return;
        }
        prev_url.set(url_prop.clone());
        let _ = stale.bump();
        replace_owned_object_url(owned_object_url, None);
        active_src.set(url_prop.clone());
        failover_candidates.write().clear();
        next_candidate_idx.set(0);
        author_servers_checked.set(false);
        read_auth_tried.set(false);
        read_auth_consent.set(None);
        read_auth_signer_host.set(None);
        read_auth_unlocking.set(false);
        read_auth_error.set(None);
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
    // Only subscribe to / mutate `loaded` when a placeholder fade-out exists.
    // Avatars (`placeholder_bg: None, reserve_aspect: false`) skip the reactive
    // subscription and `loaded.set(true)` write so image loads never trigger
    // redundant synchronous VDOM re-renders during scrolling.
    let needs_load_state = placeholder_bg.is_some();
    let needs_aspect_record = props.reserve_aspect;
    let is_loaded = if needs_load_state {
        *loaded.read()
    } else {
        true
    };
    let is_failed = *failed.read();
    let consent_state = read_auth_consent.read().clone();
    let signer_host_state = read_auth_signer_host.read().clone();
    let unlocking_now = *read_auth_unlocking.read();
    let unlock_err_now = read_auth_error.read().clone();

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

    if let Some((host, unlock_url, unlock_sha)) = consent_state {
        let host_for_click = host.clone();
        let url_for_click = unlock_url.clone();
        let sha_for_click = unlock_sha.clone();
        return rsx! {
            div {
                class: "relative overflow-hidden bg-muted/60 border border-border/70 rounded-xl flex flex-col items-center justify-center gap-2 p-4 text-center min-h-[5.5rem] {props.container_class}",
                style: "{container_style}",
                onclick: move |evt: MouseEvent| evt.stop_propagation(),
                div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                    LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    span { "Read authorization required" }
                }
                button {
                    r#type: "button",
                    disabled: unlocking_now,
                    class: "px-3 py-1.5 rounded-full text-xs font-medium bg-card border border-border text-foreground hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                    onclick: move |evt: MouseEvent| {
                        evt.stop_propagation();
                        if *read_auth_unlocking.peek() {
                            return;
                        }
                        read_auth_unlocking.set(true);
                        read_auth_error.set(None);
                        let host_name = host_for_click.clone();
                        let target_url = url_for_click.clone();
                        let target_sha = sha_for_click.clone();
                        let req = stale.bump();
                        spawn(async move {
                            let mut next_hosts = SETTINGS
                                .resolve()
                                .blossom_read_auth_hosts()
                                .peek()
                                .clone();
                            if !next_hosts
                                .iter()
                                .any(|existing| existing.eq_ignore_ascii_case(&host_name))
                            {
                                next_hosts.push(host_name.clone());
                            }
                            settings_store::update_blossom_read_auth_hosts(next_hosts).await;
                            if stale.is_stale(req) {
                                return;
                            }
                            match blossom_uri::try_reactive_read_auth_fetch(
                                &target_url,
                                Some(&target_sha),
                                read_auth_context,
                            )
                            .await
                            {
                                ReadAuthFetchOutcome::Loaded { bytes, mime_type } => {
                                    if stale.is_stale(req) {
                                        return;
                                    }
                                    let (src, obj_opt) = bytes_to_display_src(&bytes, &mime_type);
                                    replace_owned_object_url(owned_object_url, obj_opt);
                                    read_auth_consent.set(None);
                                    read_auth_unlocking.set(false);
                                    failed.set(false);
                                    active_src.set(src);
                                }
                                ReadAuthFetchOutcome::SignerRequired { host } => {
                                    if stale.is_stale(req) {
                                        return;
                                    }
                                    read_auth_consent.set(None);
                                    read_auth_signer_host.set(Some(host));
                                    read_auth_unlocking.set(false);
                                }
                                ReadAuthFetchOutcome::Failed(msg) => {
                                    if stale.is_stale(req) {
                                        return;
                                    }
                                    read_auth_error.set(Some(msg));
                                    read_auth_unlocking.set(false);
                                }
                                ReadAuthFetchOutcome::NeedsConsent { .. }
                                | ReadAuthFetchOutcome::NotApplicable => {
                                    if stale.is_stale(req) {
                                        return;
                                    }
                                    read_auth_error.set(Some(
                                        "Could not unlock protected media.".to_string(),
                                    ));
                                    read_auth_unlocking.set(false);
                                }
                            }
                        });
                    },
                    if unlocking_now {
                        "Unlocking media on {host}…"
                    } else {
                        "Unlock media on {host} (sign read auth)"
                    }
                }
                if let Some(ref err_text) = unlock_err_now {
                    span { class: "text-[11px] text-destructive max-w-xs truncate", "{err_text}" }
                }
            }
        };
    }

    if let Some(host) = signer_host_state {
        return rsx! {
            div {
                class: "relative overflow-hidden bg-muted/60 border border-border/70 rounded-xl flex items-center justify-center gap-1.5 px-3 py-3 text-xs text-muted-foreground min-h-[4rem] {props.container_class}",
                style: "{container_style}",
                LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                span { class: "truncate", "Sign in to unlock media on {host}" }
            }
        };
    }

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
                onload: move |_evt| {
                    if needs_load_state {
                        loaded.set(true);
                    }
                    let is_ephemeral = src_for_load.starts_with("blob:")
                        || src_for_load.starts_with("data:");
                    if !is_ephemeral
                        && let Some(ref sha) = sha_for_load
                        && src_for_load != url_for_load
                    {
                        blossom_uri::record_hit(sha, &src_for_load);
                    }
                    #[cfg(feature = "web")]
                    if needs_aspect_record {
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
                    if needs_aspect_record && needs_native_dim {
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
                    let checked_author = *author_servers_checked.peek();
                    if !checked_author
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
                                if let Some(first_extra) = extra.first().cloned() {
                                    let mut updated = existing;
                                    let resume_at = updated.len();
                                    updated.extend(extra);
                                    failover_candidates.set(updated);
                                    next_candidate_idx.set(resume_at + 1);
                                    active_src.set(first_extra);
                                    return;
                                }
                            }
                            if stale.is_stale(req) {
                                return;
                            }
                            // Phase-3: strictly reactive BUD-11 `401` read-auth fallback.
                            let already_tried_auth = *read_auth_tried.peek();
                            if !already_tried_auth
                                && read_auth_context == ReadAuthContext::PublicMedia
                            {
                                read_auth_tried.set(true);
                                let probe_urls = collect_read_auth_probe_urls(&primary, &existing);
                                if try_read_auth_candidates(
                                    probe_urls,
                                    &sha,
                                    read_auth_context,
                                    stale,
                                    req,
                                    owned_object_url,
                                    active_src,
                                    read_auth_consent,
                                    read_auth_signer_host,
                                )
                                .await
                                {
                                    return;
                                }
                                if stale.is_stale(req) {
                                    return;
                                }
                            }
                            failed.set(true);
                            if let Some(handler) = on_all_failed {
                                handler.call(());
                            }
                        });
                        return;
                    }
                    // Phase-3 (when no author pubkey or author servers already checked):
                    // strictly reactive BUD-11 `401` read-auth fallback.
                    let already_tried_auth = *read_auth_tried.peek();
                    if !already_tried_auth
                        && read_auth_context == ReadAuthContext::PublicMedia
                        && let Some(sha) = sha_for_err.clone()
                    {
                        read_auth_tried.set(true);
                        let primary = url_for_err.clone();
                        let existing = candidates.clone();
                        let req = stale.bump();
                        spawn(async move {
                            let probe_urls = collect_read_auth_probe_urls(&primary, &existing);
                            if try_read_auth_candidates(
                                probe_urls,
                                &sha,
                                read_auth_context,
                                stale,
                                req,
                                owned_object_url,
                                active_src,
                                read_auth_consent,
                                read_auth_signer_host,
                            )
                            .await
                            {
                                return;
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

fn collect_read_auth_probe_urls(primary: &str, candidates: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen_hosts = std::collections::HashSet::new();
    for url in std::iter::once(primary).chain(candidates.iter().map(String::as_str)) {
        if out.len() >= 3 {
            break;
        }
        if let Some(host) = blossom_store::normalize_read_auth_host(url)
            && seen_hosts.insert(host)
        {
            out.push(url.to_string());
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn try_read_auth_candidates(
    probe_urls: Vec<String>,
    sha: &str,
    context: ReadAuthContext,
    stale: crate::hooks::StaleGuard,
    req: u64,
    owned_object_url: Signal<Option<String>>,
    mut active_src: Signal<String>,
    mut read_auth_consent: Signal<Option<(String, String, String)>>,
    mut read_auth_signer_host: Signal<Option<String>>,
) -> bool {
    let mut first_consent: Option<(String, String, String)> = None;
    let mut first_signer: Option<String> = None;

    for url in probe_urls {
        if stale.is_stale(req) {
            return true;
        }
        match blossom_uri::try_reactive_read_auth_fetch(&url, Some(sha), context).await {
            ReadAuthFetchOutcome::Loaded { bytes, mime_type } => {
                if stale.is_stale(req) {
                    return true;
                }
                let (src, obj_opt) = bytes_to_display_src(&bytes, &mime_type);
                replace_owned_object_url(owned_object_url, obj_opt);
                active_src.set(src);
                return true;
            }
            ReadAuthFetchOutcome::NeedsConsent { host, url, sha256 } => {
                if first_consent.is_none() {
                    first_consent = Some((host, url, sha256));
                }
            }
            ReadAuthFetchOutcome::SignerRequired { host } => {
                if first_signer.is_none() {
                    first_signer = Some(host);
                }
            }
            ReadAuthFetchOutcome::NotApplicable | ReadAuthFetchOutcome::Failed(_) => {}
        }
    }
    if stale.is_stale(req) {
        return true;
    }
    if let Some(consent) = first_consent {
        read_auth_consent.set(Some(consent));
        return true;
    }
    if let Some(host) = first_signer {
        read_auth_signer_host.set(Some(host));
        return true;
    }
    false
}
