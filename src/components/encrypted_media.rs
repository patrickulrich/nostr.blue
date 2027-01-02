//! Decrypted Close Friends media renderers (`EncryptedMediaImage` &
//! `EncryptedMediaVideo`) with BlurHash/ThumbHash placeholders, zero-CLS
//! aspect-ratio reservation, bounded LRU cache hits, and tap-to-retry fallback.

use crate::components::icons::{LockIcon, RefreshIcon};
use crate::hooks::use_stale_guard;
use crate::stores::close_friends_store::media::{
    fetch_and_decrypt_private_media, get_cached_uri,
};
use dioxus::prelude::*;
use nostrblue_protocol::close_friends::MediaEncryption;
use nostrblue_protocol::media_placeholder::media_placeholder_data_url;

#[derive(Props, Clone, PartialEq)]
pub struct EncryptedMediaImageProps {
    pub url: String,
    #[props(default)]
    pub mime: Option<String>,
    pub encryption: MediaEncryption,
    #[props(default)]
    pub sha256: Option<String>,
    #[props(default)]
    pub plain_sha256: Option<String>,
    #[props(default = "Private photo".to_string())]
    pub alt: String,
    #[props(default)]
    pub dim: Option<(u32, u32)>,
    #[props(default)]
    pub blurhash: Option<String>,
    #[props(default)]
    pub thumbhash: Option<String>,
    #[props(default = "w-full h-full object-cover".to_string())]
    pub class: String,
    #[props(default)]
    pub container_class: String,
    #[props(default = true)]
    pub reserve_aspect: bool,
    /// Called once the decrypted `blob:` / `data:` URI is ready (e.g. for lightbox).
    #[props(default)]
    pub on_resolved: Option<EventHandler<String>>,
}

#[component]
pub fn EncryptedMediaImage(props: EncryptedMediaImageProps) -> Element {
    let url_prop = props.url.clone();
    let mime_prop = props.mime.clone();
    let enc_prop = props.encryption.clone();
    let sha_prop = props.sha256.clone();
    let ox_prop = props.plain_sha256.clone();
    let bh_prop = props.blurhash.clone();
    let th_prop = props.thumbhash.clone();
    let on_resolved = props.on_resolved;

    let initial_hit = get_cached_uri(&url_prop, &enc_prop);
    let mut resolved_uri = use_signal(|| initial_hit.clone());
    let mut loading = use_signal(|| initial_hit.is_none());
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut img_loaded = use_signal(|| initial_hit.is_some());
    let mut retry_tick = use_signal(|| 0u32);
    let stale = use_stale_guard();

    let placeholder_url = use_memo(use_reactive!(|th_prop, bh_prop| {
        media_placeholder_data_url(th_prop.as_deref(), bh_prop.as_deref(), 24, 24)
    }));

    use_effect(use_reactive!(|(url_prop, mime_prop, enc_prop, sha_prop, ox_prop)| {
        let _tick = *retry_tick.read();
        if let Some(hit) = get_cached_uri(&url_prop, &enc_prop) {
            resolved_uri.set(Some(hit.clone()));
            loading.set(false);
            error_msg.set(None);
            if let Some(cb) = on_resolved {
                cb.call(hit);
            }
            return;
        }
        let generation = stale.bump();
        resolved_uri.set(None);
        img_loaded.set(false);
        loading.set(true);
        error_msg.set(None);

        let url = url_prop.clone();
        let mime = mime_prop.clone();
        let enc = enc_prop.clone();
        let sha = sha_prop.clone();
        let ox = ox_prop.clone();
        spawn(async move {
            match fetch_and_decrypt_private_media(&url, mime.as_deref(), &enc, sha, ox).await {
                Ok(uri) => {
                    if stale.is_stale(generation) {
                        return;
                    }
                    resolved_uri.set(Some(uri.clone()));
                    loading.set(false);
                    if let Some(cb) = on_resolved {
                        cb.call(uri);
                    }
                }
                Err(e) => {
                    if stale.is_stale(generation) {
                        return;
                    }
                    log::warn!("EncryptedMediaImage decrypt failed: {e}");
                    loading.set(false);
                    error_msg.set(Some("Could not decrypt private photo".to_string()));
                }
            }
        });
    }));

    let container_style = if props.reserve_aspect {
        if let Some((w, h)) = props.dim {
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

    let current_uri = resolved_uri.read().clone();
    let is_loading = *loading.read();
    let current_err = error_msg.read().clone();
    let is_loaded = *img_loaded.read();

    rsx! {
        div {
            class: "relative overflow-hidden bg-muted {props.container_class}",
            style: "{container_style}",
            if let Some(ph) = placeholder_url.read().as_ref() {
                img {
                    src: "{ph}",
                    alt: "",
                    aria_hidden: "true",
                    class: if is_loaded {
                        "absolute inset-0 w-full h-full object-cover scale-105 opacity-0 transition-opacity duration-300 pointer-events-none"
                    } else {
                        "absolute inset-0 w-full h-full object-cover scale-105 opacity-100 pointer-events-none"
                    },
                }
            }

            if let Some(uri) = current_uri {
                img {
                    src: "{uri}",
                    alt: "{props.alt}",
                    loading: "lazy",
                    class: if is_loaded {
                        "{props.class} opacity-100 transition-opacity duration-200"
                    } else {
                        "{props.class} opacity-0 transition-opacity duration-200"
                    },
                    onload: move |_| img_loaded.set(true),
                    onerror: move |_| {
                        error_msg.set(Some("Unable to display decrypted image".to_string()));
                    },
                }
            }

            if is_loading && current_err.is_none() {
                div { class: "absolute inset-0 flex items-center justify-center bg-black/15 backdrop-blur-[2px] pointer-events-none",
                    div { class: "flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-black/55 text-white text-xs font-medium",
                        LockIcon { class: "w-3.5 h-3.5 text-emerald-400".to_string() }
                        span { "Decrypting..." }
                    }
                }
            }

            if let Some(err) = current_err {
                div {
                    class: "absolute inset-0 flex flex-col items-center justify-center gap-2 p-4 bg-muted/90 text-center",
                    onclick: move |e| {
                        e.stop_propagation();
                        retry_tick.with_mut(|t| *t = t.wrapping_add(1));
                    },
                    LockIcon { class: "w-5 h-5 text-muted-foreground".to_string() }
                    p { class: "text-xs text-muted-foreground max-w-[220px]", "{err}" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-background border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Tap to retry"
                    }
                }
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct EncryptedMediaVideoProps {
    pub url: String,
    #[props(default)]
    pub mime: Option<String>,
    pub encryption: MediaEncryption,
    #[props(default)]
    pub sha256: Option<String>,
    #[props(default)]
    pub plain_sha256: Option<String>,
    #[props(default)]
    pub preview_url: Option<String>,
    #[props(default)]
    pub preview_encryption: Option<MediaEncryption>,
    #[props(default)]
    pub preview_sha256: Option<String>,
    #[props(default)]
    pub preview_plain_sha256: Option<String>,
    #[props(default)]
    pub blurhash: Option<String>,
    #[props(default)]
    pub thumbhash: Option<String>,
    #[props(default = "w-full h-full object-contain".to_string())]
    pub class: String,
    #[props(default = false)]
    pub muted: bool,
    pub video_dom_id: String,
    #[props(default)]
    pub on_ready: Option<EventHandler<()>>,
    #[props(default)]
    pub on_ended: Option<EventHandler<()>>,
}

#[component]
pub fn EncryptedMediaVideo(props: EncryptedMediaVideoProps) -> Element {
    let url_prop = props.url.clone();
    let mime_prop = props.mime.clone();
    let enc_prop = props.encryption.clone();
    let sha_prop = props.sha256.clone();
    let ox_prop = props.plain_sha256.clone();
    let prev_url_prop = props.preview_url.clone();
    let prev_enc_prop = props.preview_encryption.clone();
    let prev_sha_prop = props.preview_sha256.clone();
    let prev_ox_prop = props.preview_plain_sha256.clone();

    let mut video_uri = use_signal(|| get_cached_uri(&url_prop, &enc_prop));
    let mut poster_uri = use_signal(|| {
        prev_url_prop
            .as_deref()
            .zip(prev_enc_prop.as_ref())
            .and_then(|(u, e)| get_cached_uri(u, e))
    });
    let mut loading = use_signal(|| video_uri.peek().is_none());
    let mut error_msg = use_signal(|| Option::<String>::None);
    let mut retry_tick = use_signal(|| 0u32);
    let stale = use_stale_guard();

    let preview_props = (prev_url_prop, prev_enc_prop, prev_sha_prop, prev_ox_prop);
    use_effect(use_reactive!(|(url_prop, mime_prop, enc_prop, sha_prop, ox_prop, preview_props)| {
        let _tick = *retry_tick.read();
        let generation = stale.bump();

        if let (Some(pu), Some(pe)) = (preview_props.0.clone(), preview_props.1.clone()) {
            let psha = preview_props.2.clone();
            let pox = preview_props.3.clone();
            if get_cached_uri(&pu, &pe).is_none() {
                spawn(async move {
                    if let Ok(uri) =
                        fetch_and_decrypt_private_media(&pu, Some("image/jpeg"), &pe, psha, pox)
                            .await
                        && !stale.is_stale(generation)
                    {
                        poster_uri.set(Some(uri));
                    }
                });
            }
        }

        if let Some(hit) = get_cached_uri(&url_prop, &enc_prop) {
            video_uri.set(Some(hit));
            loading.set(false);
            error_msg.set(None);
            return;
        }
        video_uri.set(None);
        loading.set(true);
        error_msg.set(None);

        let url = url_prop.clone();
        let mime = mime_prop.clone();
        let enc = enc_prop.clone();
        let sha = sha_prop.clone();
        let ox = ox_prop.clone();
        spawn(async move {
            match fetch_and_decrypt_private_media(&url, mime.as_deref(), &enc, sha, ox).await {
                Ok(uri) => {
                    if stale.is_stale(generation) {
                        return;
                    }
                    video_uri.set(Some(uri));
                    loading.set(false);
                }
                Err(e) => {
                    if stale.is_stale(generation) {
                        return;
                    }
                    log::warn!("EncryptedMediaVideo decrypt failed: {e}");
                    loading.set(false);
                    error_msg.set(Some("Could not decrypt private video".to_string()));
                }
            }
        });
    }));

    let current_video = video_uri.read().clone();
    let current_poster = poster_uri.read().clone();
    let is_loading = *loading.read();
    let current_err = error_msg.read().clone();
    let on_ready = props.on_ready;
    let on_ended = props.on_ended;

    rsx! {
        div { class: "relative w-full h-full flex items-center justify-center bg-black",
            if let Some(src) = current_video {
                video {
                    id: "{props.video_dom_id}",
                    src: "{src}",
                    poster: current_poster.as_deref().unwrap_or(""),
                    autoplay: true,
                    playsinline: true,
                    muted: props.muted,
                    class: "{props.class}",
                    onloadeddata: move |_| {
                        if let Some(cb) = on_ready {
                            cb.call(());
                        }
                    },
                    onended: move |_| {
                        if let Some(cb) = on_ended {
                            cb.call(());
                        }
                    },
                }
            } else if let Some(poster) = current_poster {
                img {
                    src: "{poster}",
                    alt: "Private video preview",
                    class: "{props.class} opacity-75",
                }
            }

            if is_loading && current_err.is_none() {
                div { class: "absolute inset-0 flex items-center justify-center pointer-events-none",
                    div { class: "flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-black/65 text-white text-xs font-medium",
                        LockIcon { class: "w-3.5 h-3.5 text-emerald-400".to_string() }
                        span { "Decrypting private video..." }
                    }
                }
            }

            if let Some(err) = current_err {
                div {
                    class: "absolute inset-0 flex flex-col items-center justify-center gap-2 p-6 text-white text-center",
                    onclick: move |e| {
                        e.stop_propagation();
                        retry_tick.with_mut(|t| *t = t.wrapping_add(1));
                    },
                    LockIcon { class: "w-6 h-6 text-emerald-400".to_string() }
                    p { class: "text-sm text-white/80", "{err}" }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-white/15 hover:bg-white/25 text-xs font-medium transition cursor-pointer",
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        "Tap to retry"
                    }
                }
            }
        }
    }
}
