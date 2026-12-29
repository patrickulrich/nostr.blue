use crate::components::chat_message_text::{
    aggregate_reaction_counts, ChatMessageText, QUICK_REACTIONS,
};
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CheckIcon, ClockIcon, CopyIcon, EmojiIcon, FlagIcon,
    LockIcon, MessageCircleIcon, RefreshIcon, SpinnerIcon, ZapOutlineIcon,
};
use crate::components::{SensitiveContent, UserAvatar};
use crate::stores::media::lightbox_store::{open_lightbox, LightboxImage};
use crate::stores::{dms, profiles};
use crate::utils::format::format_npub_short;
use crate::utils::time;
use dioxus::prelude::*;

#[component]
pub(super) fn MessageBubble(
    content: String,
    is_mine: bool,
    #[props(default = false)] is_group: bool,
    #[props(default = false)] grouped_with_prev: bool,
    #[props(default = false)] auto_decrypt_media: bool,
    #[props(default = String::new())] our_pubkey: String,
    timestamp: nostr::types::time::Timestamp,
    sender_pubkey: String,
    #[props(default = "NIP-17".to_string())] encryption_type: String,
    #[props(default = None)] content_warning: Option<Option<String>>,
    #[props(default = None)]
    encrypted_attachment: Option<nostrblue_protocol::nip17_media::Nip17FileAttachment>,
    #[props(default = None)] reply_to_preview: Option<String>,
    #[props(default = Vec::new())] reactions: Vec<(String, String)>,
    #[props(default = None)] delivery: Option<dms::DmDeliveryRecord>,
    #[props(default = None)] on_jump_to_reply: Option<EventHandler<()>>,
    #[props(default = None)] on_reply: Option<EventHandler<()>>,
    #[props(default = None)] on_copy: Option<EventHandler<()>>,
    #[props(default = None)] on_zap: Option<EventHandler<()>>,
    #[props(default = None)] on_report: Option<EventHandler<()>>,
    #[props(default = None)] on_inspect_delivery: Option<EventHandler<()>>,
    #[props(default = None)] on_retry_delivery: Option<EventHandler<()>>,
    #[props(default = None)] on_react: Option<EventHandler<String>>,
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

    rsx! {
        div { class: "flex gap-2.5 min-w-0 group {alignment} {spacing_cls}",
            // Avatar column (hidden on consecutive grouped bubbles to keep spacing clean)
            div { class: "w-8 shrink-0 flex items-end",
                if !grouped_with_prev && !is_mine {
                    UserAvatar {
                        picture: sender_picture,
                        name: sender_name.clone(),
                        class: "w-8 h-8 rounded-full".to_string(),
                        author_pubkey: Some(sender_pubkey.clone()),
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
                        div { class: "{bg_color} rounded-2xl px-3.5 py-2 overflow-hidden break-words",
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
                                    rsx! {
                                        if let Some(ref data_url) = *decrypted_media_url.read() {
                                            if safe_mime.starts_with("image/") {
                                                {
                                                    let zoom_url = data_url.clone();
                                                    rsx! {
                                                        img {
                                                            src: "{data_url}",
                                                            alt: "Encrypted image",
                                                            class: "max-w-full max-h-72 rounded-xl object-contain cursor-zoom-in",
                                                            onclick: move |_| {
                                                                open_lightbox(
                                                                    vec![LightboxImage::simple(
                                                                        zoom_url.clone(),
                                                                        Some("Encrypted image".to_string()),
                                                                    )],
                                                                    0,
                                                                );
                                                            },
                                                        }
                                                    }
                                                }
                                            } else if safe_mime.starts_with("audio/") {
                                                audio { src: "{data_url}", controls: true, class: "max-w-full" }
                                            } else if safe_mime.starts_with("video/") {
                                                video { src: "{data_url}", controls: true, class: "max-w-full max-h-72 rounded-xl" }
                                            } else {
                                                a {
                                                    href: "{data_url}",
                                                    download: "attachment",
                                                    class: "underline text-sm font-medium",
                                                    "Download decrypted file ({safe_mime})"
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
                                                rsx! {
                                                    div { class: "flex flex-col gap-2",
                                                        if let Some(ph) = placeholder {
                                                            img {
                                                                src: "{ph}",
                                                                alt: "Encrypted media preview",
                                                                class: "w-48 h-32 rounded-xl object-cover blur-xs opacity-85",
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-black/20 hover:bg-black/30 text-xs font-medium transition self-start cursor-pointer disabled:opacity-50",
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
                                                                SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                                                                span { "Decrypting…" }
                                                            } else {
                                                                LockIcon { class: "w-3.5 h-3.5".to_string() }
                                                                span { "Decrypt {safe_mime}" }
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
                    let agg_reactions = aggregate_reaction_counts(&reactions, &our_pubkey);
                    rsx! {
                        div { class: "flex flex-wrap items-center gap-1 px-1",
                            for (emoji, count, mine) in agg_reactions {
                                {
                                    let emoji_for_click = emoji.clone();
                                    let pill_class = if mine {
                                        "text-xs px-1.5 py-0.5 rounded-full bg-blue-500/15 border border-blue-500/40 text-blue-600 dark:text-blue-400 transition cursor-pointer"
                                    } else {
                                        "text-xs px-1.5 py-0.5 rounded-full bg-muted border border-border hover:bg-accent transition cursor-pointer"
                                    };
                                    rsx! {
                                        button {
                                            key: "rx-{emoji}",
                                            r#type: "button",
                                            class: "{pill_class}",
                                            onclick: move |_| {
                                                if let Some(handler) = on_react {
                                                    handler.call(emoji_for_click.clone());
                                                }
                                            },
                                            if count > 1 { "{emoji} {count}" } else { "{emoji}" }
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
                                            aria_label: "Quick react",
                                            title: "Quick react",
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
                                                                    react_handler.call(emoji_str.clone());
                                                                },
                                                                "{q}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(copy_handler) = on_copy {
                                    button {
                                        r#type: "button",
                                        aria_label: "Copy message",
                                        title: "Copy",
                                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-muted transition cursor-pointer",
                                        onclick: move |_| copy_handler.call(()),
                                        CopyIcon { class: "w-3.5 h-3.5".to_string() }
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
