//! Reusable inline Blossom Library Picker embedded in composers & uploaders.
//!
//! Lets users reuse any public (non-encrypted) blob already stored on their
//! Blossom servers without re-uploading, while registering full NIP-92 `imeta`
//! metadata (SHA-256, MIME, size, dimensions, BUD-08 `nip94` tags, and mirror
//! `fallback` URLs) into `stores::media::imeta`.

use dioxus::prelude::*;

use crate::components::icons::{
    FileIcon, FilmIcon, MusicIcon, RefreshIcon, SearchIcon,
};
use crate::components::ResilientImage;
use crate::stores::auth_store;
use crate::stores::media::blossom_store::{
    self, MediaItem, LAST_FETCH_TIME, MEDIA_ITEMS, MEDIA_LOADING,
};
use crate::stores::media::imeta::{self, ImetaAttachment};
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER, USER_RELAYS_APPLIED};

/// Register full NIP-92 `imeta` metadata (including BUD-08 `nip94` fields and
/// mirror `fallback` URLs) for an existing Blossom [`MediaItem`].
pub fn register_media_item_imeta(item: &MediaItem) {
    let mut nip94: Vec<(String, String)> = item
        .nip94
        .iter()
        .filter_map(|row| {
            let k = row.first()?.trim();
            let v = row.get(1)?.trim();
            if k.is_empty() || v.is_empty() {
                None
            } else {
                Some((k.to_string(), v.to_string()))
            }
        })
        .collect();

    for mirror in &item.mirrors {
        if !nip94
            .iter()
            .any(|(k, v)| k == "fallback" && v.eq_ignore_ascii_case(mirror))
        {
            nip94.push(("fallback".to_string(), mirror.clone()));
        }
    }
    if let Some(ref magnet) = item.magnet
        && !nip94.iter().any(|(k, _)| k == "magnet")
    {
        nip94.push(("magnet".to_string(), magnet.clone()));
    }
    if let Some(ref infohash) = item.infohash
        && !nip94.iter().any(|(k, _)| k == "i")
    {
        nip94.push(("i".to_string(), infohash.clone()));
    }

    let dim = blossom_store::dim_from_nip94(&item.nip94);
    let blurhash = nip94
        .iter()
        .find(|(k, _)| k == "blurhash")
        .map(|(_, v)| v.clone());
    let thumbhash = nip94
        .iter()
        .find(|(k, _)| k == "thumbhash")
        .map(|(_, v)| v.clone());

    imeta::register_attachment(ImetaAttachment {
        url: item.url.clone(),
        mime_type: Some(item.mime_type.clone()),
        sha256: Some(item.sha256.clone()),
        original_sha256: None,
        size: Some(item.size),
        dim,
        duration: None,
        image: None,
        blurhash,
        thumbhash,
        alt: None,
        nip94,
    });
}

fn accept_matches_item(accept: &str, item: &MediaItem) -> bool {
    let mime = item.mime_type.to_ascii_lowercase();
    let url = item.url.to_ascii_lowercase();
    for raw in accept.split(',') {
        let token = raw.trim().to_ascii_lowercase();
        if token.is_empty() || token == "*/*" {
            return true;
        }
        if let Some(prefix) = token.strip_suffix("/*") {
            if mime.starts_with(&format!("{prefix}/")) {
                return true;
            }
            if prefix == "video" && item.is_hls_playlist() {
                return true;
            }
        } else if token.starts_with('.') {
            if url.ends_with(&token) {
                return true;
            }
        } else if mime == token {
            return true;
        }
    }
    false
}

#[component]
pub fn BlossomLibraryPicker(
    /// MIME / extension accept filter matching the enclosing uploader.
    #[props(default = "*/*")]
    accept: &'static str,
    /// Invoked with the selected blob's primary URL (after registering `imeta`).
    on_select: EventHandler<String>,
) -> Element {
    let is_authenticated = auth_store::is_authenticated();
    let mut query = use_signal(String::new);
    let mut load_error = use_signal(|| None::<String>);
    let mut auto_fetch_attempted = use_signal(|| false);
    let stale = crate::hooks::use_stale_guard();

    // Hydrate user Blossom servers and inventory reactively once auth, signer,
    // client, and user relays are ready (and re-run if session resets while open).
    use_effect(move || {
        let authenticated = auth_store::is_authenticated();
        let has_signer = *HAS_SIGNER.read();
        let client_ready = *CLIENT_INITIALIZED.read();
        let user_relays_applied = *USER_RELAYS_APPLIED.read();
        let last_fetch = *LAST_FETCH_TIME.read();

        if !authenticated || !has_signer || last_fetch > 0 {
            if *auto_fetch_attempted.peek() {
                auto_fetch_attempted.set(false);
            }
            return;
        }
        if !client_ready
            || !user_relays_applied
            || *MEDIA_LOADING.peek()
            || *auto_fetch_attempted.peek()
        {
            return;
        }

        auto_fetch_attempted.set(true);
        if load_error.peek().is_some() {
            load_error.set(None);
        }
        let stamp = stale.bump();
        spawn(async move {
            if !*blossom_store::SERVERS_LOADED.peek() {
                let _ = blossom_store::fetch_user_servers().await;
                if stale.is_stale(stamp) {
                    return;
                }
            }
            if let Err(e) = blossom_store::list_files().await
                && !stale.is_stale(stamp)
            {
                load_error.set(Some(e));
            }
        });
    });

    if !is_authenticated {
        return rsx! {
            div { class: "p-6 text-center text-xs text-muted-foreground rounded-2xl border border-border bg-muted/20",
                "Sign in to browse and reuse files from your Blossom media library."
            }
        };
    }

    let loading = *MEDIA_LOADING.read();
    let q = query.read().trim().to_ascii_lowercase();
    let items: Vec<MediaItem> = MEDIA_ITEMS
        .read()
        .iter()
        .filter(|item| !item.is_encrypted)
        .filter(|item| accept_matches_item(accept, item))
        .filter(|item| {
            q.is_empty()
                || item.sha256.to_ascii_lowercase().contains(&q)
                || item.mime_type.to_ascii_lowercase().contains(&q)
                || item.url.to_ascii_lowercase().contains(&q)
        })
        .take(48)
        .cloned()
        .collect();

    rsx! {
        div { class: "space-y-3 rounded-2xl border border-border bg-card p-3",
            div { class: "flex items-center gap-2",
                div { class: "relative flex-1 min-w-0",
                    SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        r#type: "text",
                        class: "w-full pl-8 pr-3 py-1.5 text-xs rounded-lg border border-border bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        placeholder: "Filter by type or SHA-256…",
                        value: "{query}",
                        oninput: move |e| query.set(e.value()),
                    }
                }
                button {
                    r#type: "button",
                    title: "Refresh Blossom library",
                    disabled: loading,
                    class: "p-1.5 rounded-lg border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| {
                        let stamp = stale.bump();
                        load_error.set(None);
                        spawn(async move {
                            if let Err(e) = blossom_store::list_files().await
                                && !stale.is_stale(stamp)
                            {
                                load_error.set(Some(e));
                            }
                        });
                    },
                    RefreshIcon {
                        class: if loading {
                            "w-3.5 h-3.5 animate-spin".to_string()
                        } else {
                            "w-3.5 h-3.5".to_string()
                        },
                    }
                }
            }

            if let Some(err) = load_error.read().as_ref() {
                p { class: "text-xs text-destructive", "{err}" }
            }

            if loading && items.is_empty() {
                div { class: "grid grid-cols-3 sm:grid-cols-4 gap-2",
                    for idx in 0..8 {
                        div { key: "skel-{idx}", class: "aspect-square rounded-lg bg-muted animate-pulse" }
                    }
                }
            } else if items.is_empty() {
                div { class: "py-6 text-center text-xs text-muted-foreground",
                    "No matching public files in your Blossom library yet."
                }
            } else {
                div { class: "grid grid-cols-3 sm:grid-cols-4 gap-2 max-h-64 overflow-y-auto scrollbar-styled pr-0.5",
                    for item in items.iter() {
                        {
                            let item_pick = item.clone();
                            let is_image = item.mime_type.starts_with("image/");
                            let is_video = item.mime_type.starts_with("video/") || item.is_hls_playlist();
                            let is_audio = item.mime_type.starts_with("audio/");
                            let short_hash = &item.sha256[..8.min(item.sha256.len())];
                            let size_label = blossom_store::format_bytes(item.size);
                            rsx! {
                                button {
                                    key: "{item.sha256}",
                                    r#type: "button",
                                    class: "group relative aspect-square rounded-lg overflow-hidden border border-border hover:border-primary bg-muted/50 text-left transition cursor-pointer focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                    onclick: move |_| {
                                        register_media_item_imeta(&item_pick);
                                        on_select.call(item_pick.url.clone());
                                    },
                                    if is_image {
                                        ResilientImage {
                                            url: item.url.clone(),
                                            alt: format!("Blossom image {short_hash}"),
                                            class: "w-full h-full object-cover".to_string(),
                                            container_class: "w-full h-full".to_string(),
                                            fallbacks: item.mirrors.clone(),
                                            sha256: Some(item.sha256.clone()),
                                            reserve_aspect: false,
                                        }
                                    } else if is_video {
                                        div { class: "w-full h-full flex flex-col items-center justify-center gap-1 bg-muted/70 text-muted-foreground p-2",
                                            FilmIcon { class: "w-6 h-6".to_string() }
                                            span { class: "text-[10px] font-mono truncate max-w-full",
                                                if item.is_hls_playlist() { "HLS" } else { "VIDEO" }
                                            }
                                        }
                                    } else if is_audio {
                                        div { class: "w-full h-full flex flex-col items-center justify-center gap-1 bg-muted/70 text-muted-foreground p-2",
                                            MusicIcon { class: "w-6 h-6".to_string() }
                                            span { class: "text-[10px] font-mono truncate max-w-full", "AUDIO" }
                                        }
                                    } else {
                                        div { class: "w-full h-full flex flex-col items-center justify-center gap-1 bg-muted/70 text-muted-foreground p-2",
                                            FileIcon { class: "w-6 h-6".to_string() }
                                            span { class: "text-[10px] font-mono truncate max-w-full", "{short_hash}" }
                                        }
                                    }
                                    div { class: "absolute inset-x-0 bottom-0 px-1.5 py-1 bg-gradient-to-t from-black/75 to-transparent text-[10px] text-white flex items-center justify-between gap-1",
                                        span { class: "truncate", "{size_label}" }
                                        span { class: "shrink-0 px-1 rounded bg-white/20 font-medium",
                                            "{item.present_server_count()}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
