use crate::components::chat_message_text::{ChatMessageText, QUICK_REACTIONS};
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CheckIcon, ClockIcon, CopyIcon, DownloadIcon, EmojiIcon,
    FlagIcon, LockIcon, MessageCircleIcon, RefreshIcon, SpinnerIcon, TrashIcon, ZapOutlineIcon,
};
use crate::components::{EmojiPicker, SensitiveContent, UserAvatar};
use crate::stores::media::lightbox_store::{open_lightbox, LightboxImage};
use crate::stores::{dms, profiles};
use crate::utils::custom_emoji::EmojiSelection;
use crate::utils::format::{format_bytes, format_npub_short};
use crate::utils::time;
use dioxus::prelude::*;
use nostr::prelude::EventId;

/// Resample NIP-17 kind-15 waveform amplitude values (`0..=100`) into `target_bars`
/// visual bar height percentages (`16..=100`) for encrypted audio bubbles.
fn resample_waveform_bars(samples: &[u8], target_bars: usize) -> Vec<u8> {
    if samples.is_empty() || target_bars == 0 {
        return Vec::new();
    }
    let bar_count = target_bars.min(samples.len().max(12));
    (0..bar_count)
        .map(|i| {
            let start = (i * samples.len()) / bar_count;
            let end = (((i + 1) * samples.len()) / bar_count)
                .max(start + 1)
                .min(samples.len());
            let peak = samples[start..end]
                .iter()
                .copied()
                .max()
                .unwrap_or(0)
                .min(100);
            let pct = 16u16 + ((u16::from(peak) * 84) / 100);
            pct.clamp(16, 100) as u8
        })
        .collect()
}

#[component]
pub(super) fn MessageBubble(
    content: String,
    is_mine: bool,
    #[props(default = false)] is_group: bool,
    #[props(default = false)] grouped_with_prev: bool,
    #[props(default = false)] withhold_remote: bool,
    #[props(default = false)] auto_decrypt_media: bool,
    #[props(default = String::new())] our_pubkey: String,
    timestamp: nostr::types::time::Timestamp,
    sender_pubkey: String,
    #[props(default = "NIP-17".to_string())] encryption_type: String,
    #[props(default = None)] content_warning: Option<Option<String>>,
    #[props(default = None)]
    encrypted_attachment: Option<nostrblue_protocol::nip17_media::Nip17FileAttachment>,
    #[props(default = None)] reply_to_preview: Option<String>,
    #[props(default = Vec::new())] reactions: Vec<dms::DmReaction>,
    #[props(default = None)] delivery: Option<dms::DmDeliveryRecord>,
    #[props(default = None)] decrypt_error: Option<(String, bool)>,
    #[props(default = false)] retrying_decrypt: bool,
    #[props(default = false)] is_search_match: bool,
    #[props(default = false)] is_active_search_match: bool,
    #[props(default = false)] deleting: bool,
    #[props(default = None)] on_retry_decrypt: Option<EventHandler<()>>,
    #[props(default = None)] on_jump_to_reply: Option<EventHandler<()>>,
    #[props(default = None)] on_reply: Option<EventHandler<()>>,
    #[props(default = None)] on_copy: Option<EventHandler<()>>,
    #[props(default = None)] on_zap: Option<EventHandler<()>>,
    #[props(default = None)] on_report: Option<EventHandler<()>>,
    #[props(default = None)] on_delete: Option<EventHandler<()>>,
    #[props(default = None)] on_inspect_delivery: Option<EventHandler<()>>,
    #[props(default = None)] on_retry_delivery: Option<EventHandler<()>>,
    #[props(default = None)] on_react: Option<EventHandler<EmojiSelection>>,
    #[props(default = None)] on_unreact: Option<EventHandler<EventId>>,
) -> Element {
    let mut decrypted_media_url = use_signal(|| None::<String>);
    let mut media_decrypt_err = use_signal(|| None::<String>);
    let mut media_loading = use_signal(|| false);
    let mut show_react_picker = use_signal(|| false);
    let mut auto_attempted = use_signal(|| false);

    // Revoke any Web `blob:` Object URL on unmount so decrypted media never leaks memory.
    use_drop(move || {
        if let Some(url) = decrypted_media_url.peek().as_ref()
            && url.starts_with("blob:")
        {
            crate::platform::download::revoke_object_url(Some(url));
        }
    });

    // Auto-decrypt NIP-17 encrypted media on Known threads from trusted senders
    // with concurrency & size caps (`C7`).
    let att_for_auto = encrypted_attachment.clone();
    use_effect(use_reactive(
        (&auto_decrypt_media, &att_for_auto),
        move |(should_auto, att_opt)| {
            if !should_auto
                || *auto_attempted.peek()
                || decrypted_media_url.peek().is_some()
                || *media_loading.peek()
            {
                return;
            }
            if let Some(att) = att_opt {
                auto_attempted.set(true);
                media_loading.set(true);
                spawn(async move {
                    match dms::fetch_and_decrypt_nip17_media_auto(&att).await {
                        Ok(url) => {
                            if let Some(prev) = decrypted_media_url.peek().as_ref()
                                && prev.starts_with("blob:")
                            {
                                crate::platform::download::revoke_object_url(Some(prev));
                            }
                            decrypted_media_url.set(Some(url));
                        }
                        Err(e) => media_decrypt_err.set(Some(e)),
                    }
                    media_loading.set(false);
                });
            }
        },
    ));

    let sender_profile = profiles::get_cached_profile_tracked(&sender_pubkey);
    let sender_name = sender_profile
        .as_ref()
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| format_npub_short(&sender_pubkey));
    let sender_picture = sender_profile.as_ref().and_then(|p| p.picture.clone());

    let time_ago = time::format_relative_time(timestamp);
    let alignment = if is_mine { "flex-row-reverse" } else { "flex-row" };
    let bg_color = if is_mine {
        "bg-blue-500 text-white"
    } else {
        "bg-muted/85 text-foreground border border-border/50"
    };
    let items_align = if is_mine { "items-end" } else { "items-start" };
    let spacing_cls = if grouped_with_prev { "mt-0.5" } else { "mt-3" };
    let search_ring = if is_active_search_match {
        "ring-2 ring-amber-400 dark:ring-amber-300 shadow-md"
    } else if is_search_match {
        "ring-1 ring-amber-400/60"
    } else {
        ""
    };

    rsx! {
        div { class: "flex gap-2.5 min-w-0 group {alignment} {spacing_cls}",
            // Avatar column (hidden on consecutive grouped bubbles to keep spacing clean)
            div { class: "w-8 shrink-0 flex items-end",
                if !grouped_with_prev && !is_mine {
                    // W2-P1-13: Never fetch remote avatar URLs while remote fetches are withheld.
                    UserAvatar {
                        picture: (!withhold_remote).then_some(sender_picture).flatten(),
                        name: sender_name.clone(),
                        class: "w-8 h-8 rounded-full".to_string(),
                        author_pubkey: (!withhold_remote).then_some(sender_pubkey.clone()),
                    }
                }
            }

            div { class: "flex flex-col gap-1 max-w-[78%] sm:max-w-[72%] min-w-0 {items_align}",
                if !is_mine && is_group && !grouped_with_prev {
                    span { class: "text-[11px] font-semibold text-muted-foreground px-1",
                        "{sender_name}"
                    }
                }
                {
                    let message_content = rsx! {
                        div { class: "{bg_color} {search_ring} rounded-2xl px-3.5 py-2 overflow-hidden break-words",
                            if let Some(ref reply_preview) = reply_to_preview {
                                button {
                                    r#type: "button",
                                    class: "w-full text-left text-[11px] opacity-85 hover:opacity-100 mb-1.5 border-l-2 border-current/50 pl-2 truncate cursor-pointer block",
                                    title: "Jump to replied message",
                                    onclick: move |_| {
                                        if let Some(h) = on_jump_to_reply {
                                            h.call(());
                                        }
                                    },
                                    "{reply_preview}"
                                }
                            }
                            if let Some(ref att) = encrypted_attachment {
                                {
                                    // Always branch preview elements on the allowlisted sanitized MIME
                                    // (`C13`), never raw untrusted `file-type` tags (e.g. `image/svg+xml`).
                                    let safe_mime =
                                        crate::stores::social::marmot_store::sanitize_encrypted_media_mime(
                                            &att.file_type,
                                        );
                                    let download_name =
                                        att.filename.as_deref().unwrap_or("attachment");
                                    let media_alt = att
                                        .alt
                                        .as_deref()
                                        .or(att.summary.as_deref())
                                        .unwrap_or("Encrypted image");
                                    let caption_primary =
                                        att.summary.as_deref().or(att.alt.as_deref());
                                    let caption_secondary = match (&att.summary, &att.alt) {
                                        (Some(s), Some(a)) if s != a => Some(a.as_str()),
                                        _ => None,
                                    };
                                    let waveform_bars = if safe_mime.starts_with("audio/")
                                        && !att.waveform.is_empty()
                                    {
                                        resample_waveform_bars(&att.waveform, 36)
                                    } else {
                                        Vec::new()
                                    };
                                    let size_suffix = att
                                        .size
                                        .map(|sz| format!(" ({})", format_bytes(sz as usize)))
                                        .unwrap_or_default();
                                    rsx! {
                                        if let Some(ref data_url) = *decrypted_media_url.read() {
                                            div { class: "flex flex-col gap-1.5",
                                                if safe_mime.starts_with("image/") {
                                                    {
                                                        let zoom_url = data_url.clone();
                                                        let zoom_caption = media_alt.to_string();
                                                        rsx! {
                                                            img {
                                                                src: "{data_url}",
                                                                alt: "{media_alt}",
                                                                class: "max-w-full max-h-72 rounded-xl object-contain cursor-zoom-in",
                                                                onclick: move |_| {
                                                                    open_lightbox(
                                                                        vec![LightboxImage::simple(
                                                                            zoom_url.clone(),
                                                                            Some(zoom_caption.clone()),
                                                                        )],
                                                                        0,
                                                                    );
                                                                },
                                                            }
                                                            if let Some(ref fname) = att.filename {
                                                                a {
                                                                    href: "{data_url}",
                                                                    download: "{download_name}",
                                                                    class: "inline-flex items-center gap-1 text-[11px] opacity-80 hover:opacity-100 underline self-start break-all",
                                                                    DownloadIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                                    span { "{fname}" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else if safe_mime.starts_with("audio/") {
                                                    div { class: "flex flex-col gap-1.5 min-w-[200px]",
                                                        if !waveform_bars.is_empty() {
                                                            div {
                                                                class: "h-8 flex items-center gap-[2px] px-1 select-none",
                                                                aria_label: "Audio waveform",
                                                                for (idx, bar_pct) in waveform_bars.iter().copied().enumerate() {
                                                                    div {
                                                                        key: "wf-dec-{idx}",
                                                                        class: "flex-1 rounded-full bg-current/75",
                                                                        style: "height: {bar_pct}%; min-height: 3px;",
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        audio { src: "{data_url}", controls: true, class: "max-w-full" }
                                                        if let Some(ref fname) = att.filename {
                                                            a {
                                                                href: "{data_url}",
                                                                download: "{download_name}",
                                                                class: "inline-flex items-center gap-1 text-[11px] opacity-80 hover:opacity-100 underline self-start break-all",
                                                                DownloadIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                                span { "{fname}{size_suffix}" }
                                                            }
                                                        }
                                                    }
                                                } else if safe_mime.starts_with("video/") {
                                                    div { class: "flex flex-col gap-1",
                                                        video { src: "{data_url}", controls: true, class: "max-w-full max-h-72 rounded-xl" }
                                                        if let Some(ref fname) = att.filename {
                                                            a {
                                                                href: "{data_url}",
                                                                download: "{download_name}",
                                                                class: "inline-flex items-center gap-1 text-[11px] opacity-80 hover:opacity-100 underline self-start break-all",
                                                                DownloadIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                                span { "{fname}{size_suffix}" }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    a {
                                                        href: "{data_url}",
                                                        download: "{download_name}",
                                                        class: "inline-flex items-center gap-1.5 underline text-sm font-medium break-all",
                                                        DownloadIcon { class: "w-4 h-4 shrink-0".to_string() }
                                                        if let Some(ref fname) = att.filename {
                                                            span { "{fname}{size_suffix}" }
                                                        } else {
                                                            span { "Download decrypted file ({safe_mime}){size_suffix}" }
                                                        }
                                                    }
                                                }
                                                if let Some(cap) = caption_primary {
                                                    p { class: "text-xs opacity-90 whitespace-pre-wrap break-words",
                                                        "{cap}"
                                                    }
                                                }
                                                if let Some(alt_extra) = caption_secondary {
                                                    p { class: "text-[11px] opacity-75 italic whitespace-pre-wrap break-words",
                                                        "{alt_extra}"
                                                    }
                                                }
                                                if att.ciphertext_sha256.is_none() {
                                                    span {
                                                        class: "inline-flex items-center gap-1 text-[10px] opacity-75",
                                                        title: "Optional ciphertext hash (x tag) was omitted; AES-GCM authenticated encryption verified payload integrity.",
                                                        AlertTriangleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                        "Optional x hash omitted (AES-GCM verified)"
                                                    }
                                                }
                                            }
                                        } else {
                                            {
                                                let att_for_click = att.clone();
                                                let placeholder = nostrblue_protocol::media_placeholder::media_placeholder_data_url(
                                                    att.thumbhash.as_deref(),
                                                    att.blurhash.as_deref(),
                                                    24,
                                                    24,
                                                );
                                                let decrypt_label = if let Some(ref fname) = att.filename {
                                                    format!("Decrypt {fname}{size_suffix}")
                                                } else {
                                                    format!("Decrypt {safe_mime}{size_suffix}")
                                                };
                                                rsx! {
                                                    div { class: "flex flex-col gap-2",
                                                        if let Some(ph) = placeholder {
                                                            img {
                                                                src: "{ph}",
                                                                alt: "{media_alt}",
                                                                class: "w-48 h-32 rounded-xl object-cover blur-xs opacity-85",
                                                            }
                                                        }
                                                        if !waveform_bars.is_empty() {
                                                            div {
                                                                class: "h-7 flex items-center gap-[2px] px-1 opacity-75 min-w-[180px] select-none",
                                                                aria_label: "Encrypted audio waveform preview",
                                                                for (idx, bar_pct) in waveform_bars.iter().copied().enumerate() {
                                                                    div {
                                                                        key: "wf-pre-{idx}",
                                                                        class: "flex-1 rounded-full bg-current/70",
                                                                        style: "height: {bar_pct}%; min-height: 3px;",
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-black/20 hover:bg-black/30 text-xs font-medium transition self-start cursor-pointer disabled:opacity-50 max-w-full",
                                                            disabled: *media_loading.read(),
                                                            onclick: move |_| {
                                                                let att_clone = att_for_click.clone();
                                                                media_loading.set(true);
                                                                media_decrypt_err.set(None);
                                                                spawn(async move {
                                                                    match dms::fetch_and_decrypt_nip17_media(&att_clone).await {
                                                                        Ok(url) => {
                                                                            if let Some(prev) = decrypted_media_url.peek().as_ref()
                                                                                && prev.starts_with("blob:")
                                                                            {
                                                                                crate::platform::download::revoke_object_url(Some(prev));
                                                                            }
                                                                            decrypted_media_url.set(Some(url));
                                                                        }
                                                                        Err(e) => media_decrypt_err.set(Some(e)),
                                                                    }
                                                                    media_loading.set(false);
                                                                });
                                                            },
                                                            if *media_loading.read() {
                                                                SpinnerIcon { class: "w-3.5 h-3.5 animate-spin shrink-0".to_string() }
                                                                span { class: "truncate", "Decrypting…" }
                                                            } else {
                                                                LockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                                span { class: "truncate", "{decrypt_label}" }
                                                            }
                                                        }
                                                        if let Some(cap) = caption_primary {
                                                            p { class: "text-xs opacity-90 whitespace-pre-wrap break-words",
                                                                "{cap}"
                                                            }
                                                        }
                                                        if let Some(alt_extra) = caption_secondary {
                                                            p { class: "text-[11px] opacity-75 italic whitespace-pre-wrap break-words",
                                                                "{alt_extra}"
                                                            }
                                                        }
                                                        if att.ciphertext_sha256.is_none() {
                                                            span {
                                                                class: "inline-flex items-center gap-1 text-[10px] opacity-75",
                                                                title: "Optional ciphertext hash (x tag) was omitted; AES-GCM authentication will still verify integrity on decrypt.",
                                                                AlertTriangleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                                "Unverified hash (optional x tag omitted)"
                                                            }
                                                        }
                                                        if let Some(ref err) = *media_decrypt_err.read() {
                                                            p { class: "text-xs text-destructive-foreground/90", "{err}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else if let Some((ref err_reason, retryable)) = decrypt_error {
                                div { class: "flex flex-col gap-1.5 text-xs",
                                    div { class: "inline-flex items-center gap-1.5 font-medium",
                                        AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        span { "Unable to decrypt message" }
                                    }
                                    p { class: "text-[11px] opacity-80 break-words", "{err_reason}" }
                                    if retryable
                                        && let Some(retry_handler) = on_retry_decrypt
                                    {
                                        button {
                                            r#type: "button",
                                            disabled: retrying_decrypt,
                                            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-background/20 hover:bg-background/30 border border-current/25 text-[11px] font-medium self-start transition cursor-pointer disabled:opacity-50",
                                            onclick: move |_| retry_handler.call(()),
                                            if retrying_decrypt {
                                                SpinnerIcon { class: "w-3 h-3 animate-spin".to_string() }
                                                span { "Retrying…" }
                                            } else {
                                                RefreshIcon { class: "w-3 h-3".to_string() }
                                                span { "Retry decrypt" }
                                            }
                                        }
                                    }
                                }
                            } else {
                                ChatMessageText {
                                    content: content.clone(),
                                    on_primary_bg: is_mine,
                                }
                            }
                        }
                    };
                    if let Some(reason) = content_warning {
                        rsx! { SensitiveContent { reason, {message_content} } }
                    } else {
                        message_content
                    }
                }

                // Reactions + SVG quick action strip
                {
                    let agg_reactions = dms::aggregate_dm_reactions(&reactions, &our_pubkey);
                    rsx! {
                        div { class: "flex flex-wrap items-center gap-1 px-1",
                            for rx in agg_reactions {
                                {
                                    let mine = rx.my_reaction_id.is_some();
                                    let my_rx_id = rx.my_reaction_id;
                                    let emoji_for_click = rx.emoji.clone();
                                    let url_for_click = rx.emoji_url.clone();
                                    let pill_title = if mine {
                                        format!("Remove {} reaction", rx.emoji)
                                    } else {
                                        format!("React with {}", rx.emoji)
                                    };
                                    let pill_class = if mine {
                                        "inline-flex items-center gap-1 text-xs px-1.5 py-0.5 rounded-full bg-blue-500/15 border border-blue-500/40 text-blue-600 dark:text-blue-400 hover:bg-blue-500/25 transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1 text-xs px-1.5 py-0.5 rounded-full bg-muted border border-border hover:bg-accent transition cursor-pointer"
                                    };
                                    rsx! {
                                        button {
                                            key: "rx-{rx.emoji}",
                                            r#type: "button",
                                            title: "{pill_title}",
                                            class: "{pill_class}",
                                            onclick: move |_| {
                                                if let Some(rid) = my_rx_id {
                                                    if let Some(unreact_handler) = on_unreact {
                                                        unreact_handler.call(rid);
                                                    }
                                                } else if let Some(handler) = on_react {
                                                    let sel = if let Some(ref url) = url_for_click
                                                        && let Some(sc) = emoji_for_click
                                                            .strip_prefix(':')
                                                            .and_then(|s| s.strip_suffix(':'))
                                                    {
                                                        EmojiSelection::Custom {
                                                            shortcode: sc.to_string(),
                                                            url: url.clone(),
                                                            pack_coordinate: None,
                                                        }
                                                    } else {
                                                        EmojiSelection::Native {
                                                            emoji: emoji_for_click.clone(),
                                                        }
                                                    };
                                                    handler.call(sel);
                                                }
                                            },
                                            if !withhold_remote && let Some(ref url) = rx.emoji_url {
                                                img {
                                                    src: "{url}",
                                                    alt: "{rx.emoji}",
                                                    class: "inline-block w-4 h-4 object-contain align-middle",
                                                    loading: "lazy",
                                                }
                                                if rx.count > 1 {
                                                    span { "{rx.count}" }
                                                }
                                            } else if rx.count > 1 {
                                                "{rx.emoji} {rx.count}"
                                            } else {
                                                "{rx.emoji}"
                                            }
                                        }
                                    }
                                }
                            }

                            div { class: "flex items-center gap-0.5 opacity-80 sm:opacity-0 sm:group-hover:opacity-100 focus-within:opacity-100 transition",
                                if encryption_type == "NIP-17" {
                                    if let Some(reply_handler) = on_reply {
                                        button {
                                            r#type: "button",
                                            aria_label: "Reply",
                                            title: "Reply",
                                            class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer",
                                            onclick: move |_| reply_handler.call(()),
                                            MessageCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                    if let Some(react_handler) = on_react {
                                        button {
                                            r#type: "button",
                                            aria_label: "Add reaction",
                                            title: "Add reaction",
                                            class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer",
                                            onclick: move |_| {
                                                let next = !*show_react_picker.peek();
                                                show_react_picker.set(next);
                                            },
                                            EmojiIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                        if *show_react_picker.read() {
                                            div { class: "flex items-center gap-0.5 px-1.5 py-0.5 rounded-full bg-card border border-border shadow-sm",
                                                for q in QUICK_REACTIONS.iter() {
                                                    {
                                                        let emoji_str = (*q).to_string();
                                                        rsx! {
                                                            button {
                                                                key: "qr-{q}",
                                                                r#type: "button",
                                                                class: "text-xs px-1 hover:scale-110 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    show_react_picker.set(false);
                                                                    react_handler.call(EmojiSelection::Native {
                                                                        emoji: emoji_str.clone(),
                                                                    });
                                                                },
                                                                "{q}"
                                                            }
                                                        }
                                                    }
                                                }
                                                div { class: "h-3.5 w-px bg-border mx-0.5" }
                                                EmojiPicker {
                                                    icon_only: true,
                                                    aria_label: "Choose any emoji or custom emoji".to_string(),
                                                    on_emoji_selected: move |sel: EmojiSelection| {
                                                        show_react_picker.set(false);
                                                        react_handler.call(sel);
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                                if decrypt_error.is_none()
                                    && let Some(copy_handler) = on_copy
                                {
                                    button {
                                        r#type: "button",
                                        aria_label: "Copy message",
                                        title: "Copy",
                                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer",
                                        onclick: move |_| copy_handler.call(()),
                                        CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                if is_mine
                                    && encryption_type == "NIP-17"
                                    && let Some(delete_handler) = on_delete
                                {
                                    button {
                                        r#type: "button",
                                        aria_label: "Delete message",
                                        title: "Delete message",
                                        disabled: deleting,
                                        class: "p-1 rounded-full text-muted-foreground hover:text-destructive hover:bg-muted transition cursor-pointer disabled:opacity-50",
                                        onclick: move |_| delete_handler.call(()),
                                        if deleting {
                                            SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                        } else {
                                            TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                }
                                if !is_mine && let Some(zap_handler) = on_zap {
                                    button {
                                        r#type: "button",
                                        aria_label: "Zap sender",
                                        title: "Zap",
                                        class: "p-1 rounded-full text-muted-foreground hover:text-amber-500 hover:bg-muted transition cursor-pointer",
                                        onclick: move |_| zap_handler.call(()),
                                        ZapOutlineIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                if !is_mine && let Some(report_handler) = on_report {
                                    button {
                                        r#type: "button",
                                        aria_label: "Report message",
                                        title: "Report",
                                        class: "p-1 rounded-full text-muted-foreground hover:text-destructive hover:bg-muted transition cursor-pointer",
                                        onclick: move |_| report_handler.call(()),
                                        FlagIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }
                        }
                    }
                }

                // Timestamp, protocol badge, and delivery ticks
                div { class: "flex items-center gap-1.5 px-1 text-[11px] text-muted-foreground",
                    span { "{time_ago}" }
                    if encryption_type == "NIP-04" {
                        span {
                            class: "inline-flex items-center text-amber-500",
                            title: "Legacy NIP-04 encryption",
                            AlertTriangleIcon { class: "w-3 h-3".to_string() }
                        }
                    } else {
                        span {
                            class: "inline-flex items-center text-blue-500/80",
                            title: "NIP-17 gift-wrapped encryption",
                            LockIcon { class: "w-3 h-3".to_string() }
                        }
                    }
                    if let Some(ref rec) = delivery {
                        match &rec.status {
                            dms::DmDeliveryStatus::Sending => rsx! {
                                span { class: "inline-flex items-center text-muted-foreground", title: "Sending…",
                                    ClockIcon { class: "w-3 h-3".to_string() }
                                }
                            },
                            dms::DmDeliveryStatus::Sent { relay_count } => rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-0.5 text-blue-500 hover:underline cursor-pointer",
                                    title: "Delivered to {relay_count} inbox relay(s) — click for details",
                                    onclick: move |_| {
                                        if let Some(h) = on_inspect_delivery {
                                            h.call(());
                                        }
                                    },
                                    CheckCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            },
                            dms::DmDeliveryStatus::Partial { ok, total } => rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-0.5 text-amber-500 hover:underline cursor-pointer",
                                    title: "Partial delivery ({ok}/{total}) — click for details",
                                    onclick: move |_| {
                                        if let Some(h) = on_inspect_delivery {
                                            h.call(());
                                        }
                                    },
                                    CheckIcon { class: "w-3 h-3".to_string() }
                                    span { "{ok}/{total}" }
                                }
                            },
                            dms::DmDeliveryStatus::Failed(err) => rsx! {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-destructive hover:underline font-medium cursor-pointer",
                                    title: "{err}",
                                    onclick: move |_| {
                                        if let Some(h) = on_retry_delivery {
                                            h.call(());
                                        }
                                    },
                                    RefreshIcon { class: "w-3 h-3".to_string() }
                                    span { "Retry" }
                                }
                            },
                        }
                    }
                }
            }
        }
    }
}
