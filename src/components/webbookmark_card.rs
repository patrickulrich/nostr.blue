//! NIP-B0 (`kind 39701`) Web Bookmark Card component.
//!
//! Enforces strict owner gating: Edit / Favorite / Archive / Delete (with
//! `ConfirmModal`) appear ONLY on the user's own bookmarks. Foreign bookmarks
//! show a Curator Footer (`UserAvatar` + author name + optional `WotAuthorCue`)
//! and a 1-tap "Save to My Links" button.
use crate::components::icons::{
    BookmarkIcon, CheckIcon, CopyIcon, EditIcon, ExternalLinkIcon, EyeIcon, EyeOffIcon, LinkIcon,
    StarFilledIcon, StarIcon, TrashIcon,
};
#[cfg(feature = "ai_chat")]
use crate::components::icons::SparklesIcon;
use crate::components::{
    ActionMenuPanel, ActionMenuTrigger, ConfirmModal, NoteFollowReportBanner, UserAvatar,
    WotAuthorCue,
};
use crate::hooks::use_author_metadata;
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::stores::{auth_store, nostr_client, webbookmarks};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::format::format_relative_time_or;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::Event as NostrEvent;
use std::time::Duration;

#[component]
pub fn WebBookmarkCard(
    event: NostrEvent,
    #[props(default)] on_edit: Option<EventHandler<NostrEvent>>,
    #[props(default)] on_deleted: Option<EventHandler<String>>,
    #[props(default)] on_changed: Option<EventHandler<()>>,
    #[props(default)] on_tag_click: Option<EventHandler<String>>,
    #[props(default = false)] compact_list: bool,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = false)] show_report_banner: bool,
) -> Element {
    let toast = consume_toast();
    let mut show_menu = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut is_deleting = use_signal(|| false);
    let mut is_toggling_favorite = use_signal(|| false);
    let mut is_toggling_archive = use_signal(|| false);
    let mut local_favorite = use_signal(|| webbookmarks::is_favorite(&event));
    let mut local_archived = use_signal(|| webbookmarks::is_archived(&event));
    let mut saving_foreign = use_signal(|| false);
    let mut saved_foreign = use_signal(|| false);

    let author_pk = event.pubkey.to_hex();
    let is_own = auth_store::get_pubkey()
        .and_then(|pk| crate::utils::nips::nip19::normalize_pubkey(&pk).ok())
        .is_some_and(|me| me.eq_ignore_ascii_case(&author_pk));
    let has_signer = *nostr_client::HAS_SIGNER.read();

    let raw_url = webbookmarks::get_url(&event).unwrap_or_default();
    let safe_url = webbookmarks::safe_full_url(&raw_url);
    let domain = webbookmarks::get_domain(&raw_url);
    let title = webbookmarks::get_title(&event).unwrap_or_else(|| {
        if !domain.is_empty() {
            domain.clone()
        } else {
            raw_url.clone()
        }
    });
    let description = event.content.clone();
    let hashtags = webbookmarks::get_display_hashtags(&event);
    let image_url = webbookmarks::get_image(&event).filter(|u| is_valid_http_url(u));
    let is_fav = *local_favorite.read();
    let is_arch = *local_archived.read();
    let rel_time = format_relative_time_or(event.created_at.as_secs(), "just now");

    let author_meta = use_author_metadata(if is_own {
        String::new()
    } else {
        author_pk.clone()
    });
    let curator_name = author_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let curator_pic = author_meta.read().as_ref().and_then(|m| m.picture.clone());

    let event_for_fav = event.clone();
    let event_for_arch = event.clone();
    let event_for_edit = event.clone();
    let event_for_del = event.clone();
    let event_for_save = event.clone();
    let copy_url = safe_url.clone().unwrap_or_else(|| raw_url.clone());

    let card_menu = rsx! {
        div { class: "relative shrink-0",
            div { class: "opacity-100 sm:opacity-0 sm:group-hover:opacity-100 pointer-coarse:opacity-100 focus-within:opacity-100 transition-opacity",
                ActionMenuTrigger {
                    label: "Bookmark actions".to_string(),
                    is_open: show_menu,
                }
            }
            if *show_menu.read() {
                ActionMenuPanel {
                    label: "Bookmark actions".to_string(),
                    is_open: show_menu,
                    if let Some(ref href) = safe_url {
                        a {
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            onclick: move |_| show_menu.set(false),
                            ExternalLinkIcon { class: "w-4 h-4".to_string() }
                            span { class: "text-sm", "Open Link" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: crate::components::action_menu::MENU_ITEM_CLASS,
                        "role": "menuitem",
                        onclick: move |_| {
                            let url_copy = copy_url.clone();
                            let toast_api = toast;
                            show_menu.set(false);
                            spawn(async move {
                                match copy_to_clipboard(&url_copy).await {
                                    Ok(_) => {
                                        toast_api.success(
                                            "Link copied".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                    }
                                    Err(_) => {
                                        toast_api.error(
                                            "Failed to copy link".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                    }
                                }
                            });
                        },
                        CopyIcon { class: "w-4 h-4".to_string() }
                        span { class: "text-sm", "Copy URL" }
                    }
                    {
                        #[cfg(feature = "ai_chat")]
                        {
                            let ai_title = title.clone();
                            let ai_url = copy_url.clone();
                            let ai_desc = description.clone();
                            let ai_tags = hashtags.clone();
                            rsx! {
                                button {
                                    r#type: "button",
                                    class: crate::components::action_menu::MENU_ITEM_CLASS,
                                    "role": "menuitem",
                                    onclick: move |_| {
                                        show_menu.set(false);
                                        let excerpt_source = if !ai_desc.trim().is_empty() {
                                            ai_desc.trim().to_string()
                                        } else {
                                            ai_url.clone()
                                        };
                                        let excerpt = if excerpt_source.chars().count() > 280 {
                                            format!("{}…", excerpt_source.chars().take(280).collect::<String>())
                                        } else {
                                            excerpt_source
                                        };
                                        let mut system_context = format!(
                                            "Saved Web Bookmark (NIP-B0 kind 39701)\nTitle: {ai_title}\nURL: {ai_url}\n"
                                        );
                                        if !ai_desc.trim().is_empty() {
                                            system_context.push_str(&format!("\nCurator note / description:\n{}\n", ai_desc.trim()));
                                        }
                                        if !ai_tags.is_empty() {
                                            system_context.push_str(&format!("\nTags: {}\n", ai_tags.join(", ")));
                                        }
                                        crate::stores::ai_chat_seed_store::open_quick_ai(
                                            crate::stores::ai_chat_seed_store::AiContextPayload {
                                                kind: crate::stores::ai_chat_seed_store::AiContextKind::WebBookmark,
                                                title: ai_title.clone(),
                                                subtitle: Some(ai_url.clone()),
                                                excerpt,
                                                system_context,
                                                source_route: Some(Route::WebBookmarks {}),
                                                suggested_prompts: vec![
                                                    crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                        "Summarize topic",
                                                        "Based on the title, URL, and notes, summarize what this resource covers and why it's notable.",
                                                    ),
                                                    crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                        "Key questions",
                                                        "What key questions should I look for when reading this resource?",
                                                    ),
                                                    crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                        "Related topics",
                                                        "Suggest related concepts, tools, or follow-up reading tied to this link.",
                                                    ),
                                                ],
                                                auto_prompt: None,
                                            },
                                        );
                                    },
                                    SparklesIcon { class: "w-4 h-4 text-blue-500".to_string() }
                                    span { class: "text-sm", "Ask AI" }
                                }
                            }
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            rsx! {}
                        }
                    }
                    if is_own && has_signer {
                        div { class: "h-px bg-border my-1" }
                        if let Some(edit_cb) = on_edit {
                            button {
                                r#type: "button",
                                class: crate::components::action_menu::MENU_ITEM_CLASS,
                                "role": "menuitem",
                                onclick: move |_| {
                                    show_menu.set(false);
                                    edit_cb.call(event_for_edit.clone());
                                },
                                EditIcon { class: "w-4 h-4".to_string() }
                                span { class: "text-sm", "Edit" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            disabled: *is_toggling_favorite.read(),
                            onclick: move |_| {
                                show_menu.set(false);
                                if *is_toggling_favorite.peek() {
                                    return;
                                }
                                let next_fav = !*local_favorite.peek();
                                local_favorite.set(next_fav);
                                is_toggling_favorite.set(true);
                                let ev = event_for_fav.clone();
                                let toast_api = toast;
                                spawn(async move {
                                    match webbookmarks::toggle_favorite(&ev, next_fav).await {
                                        Ok(()) => {
                                            if let Some(cb) = on_changed {
                                                cb.call(());
                                            }
                                        }
                                        Err(e) => {
                                            local_favorite.set(!next_fav);
                                            toast_api.error(
                                                "Failed to update favorite".to_string(),
                                                ToastOptions::new()
                                                    .description(e)
                                                    .duration(Duration::from_secs(3)),
                                            );
                                        }
                                    }
                                    is_toggling_favorite.set(false);
                                });
                            },
                            if is_fav {
                                StarFilledIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                span { class: "text-sm", "Remove Favorite" }
                            } else {
                                StarIcon { class: "w-4 h-4".to_string() }
                                span { class: "text-sm", "Favorite" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: crate::components::action_menu::MENU_ITEM_CLASS,
                            "role": "menuitem",
                            disabled: *is_toggling_archive.read(),
                            onclick: move |_| {
                                show_menu.set(false);
                                if *is_toggling_archive.peek() {
                                    return;
                                }
                                let next_arch = !*local_archived.peek();
                                local_archived.set(next_arch);
                                is_toggling_archive.set(true);
                                let ev = event_for_arch.clone();
                                let toast_api = toast;
                                spawn(async move {
                                    match webbookmarks::toggle_archived(&ev, next_arch).await {
                                        Ok(()) => {
                                            toast_api.success(
                                                if next_arch {
                                                    "Archived link".to_string()
                                                } else {
                                                    "Restored from archive".to_string()
                                                },
                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                            );
                                            if let Some(cb) = on_changed {
                                                cb.call(());
                                            }
                                        }
                                        Err(e) => {
                                            local_archived.set(!next_arch);
                                            toast_api.error(
                                                "Failed to update archive status".to_string(),
                                                ToastOptions::new()
                                                    .description(e)
                                                    .duration(Duration::from_secs(3)),
                                            );
                                        }
                                    }
                                    is_toggling_archive.set(false);
                                });
                            },
                            if is_arch {
                                EyeIcon { class: "w-4 h-4".to_string() }
                                span { class: "text-sm", "Unarchive" }
                            } else {
                                EyeOffIcon { class: "w-4 h-4".to_string() }
                                span { class: "text-sm", "Archive" }
                            }
                        }
                        div { class: "h-px bg-border my-1" }
                        button {
                            r#type: "button",
                            class: "w-full text-left px-4 py-2 hover:bg-destructive/10 transition-colors flex items-center gap-2 text-destructive",
                            "role": "menuitem",
                            disabled: *is_deleting.read(),
                            onclick: move |_| {
                                show_menu.set(false);
                                show_delete_confirm.set(true);
                            },
                            TrashIcon { class: "w-4 h-4".to_string() }
                            span { class: "text-sm", "Delete" }
                        }
                    }
                }
            }
        }
    };

    let footer_bar = if !is_own {
        rsx! {
            div { class: "pt-2.5 mt-auto border-t border-border/50 flex items-center justify-between gap-2",
                Link {
                    to: Route::AddressViewer {
                        address: profile_route_id(&author_pk),
                    },
                    class: "flex items-center gap-2 min-w-0 flex-1 group/author",
                    UserAvatar {
                        picture: curator_pic.clone(),
                        name: curator_name.clone(),
                        class: "w-5 h-5 rounded-full shrink-0".to_string(),
                    }
                    span { class: "text-xs font-medium text-muted-foreground group-hover/author:text-foreground truncate transition",
                        "{curator_name}"
                    }
                    if show_wot_cue {
                        WotAuthorCue { author_pubkey: author_pk.clone() }
                    }
                    span { class: "text-[11px] text-muted-foreground/70 shrink-0", "· {rel_time}" }
                }
                if has_signer {
                    button {
                        r#type: "button",
                        class: if *saved_foreign.read() {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[11px] font-semibold shrink-0"
                        } else {
                            "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-blue-500/12 hover:bg-blue-500/20 text-blue-600 dark:text-blue-400 text-[11px] font-semibold shrink-0 transition cursor-pointer disabled:opacity-50"
                        },
                        disabled: *saving_foreign.read() || *saved_foreign.read(),
                        onclick: move |_| {
                            if *saving_foreign.peek() || *saved_foreign.peek() {
                                return;
                            }
                            saving_foreign.set(true);
                            let ev = event_for_save.clone();
                            let toast_api = toast;
                            spawn(async move {
                                match webbookmarks::save_foreign_webbookmark(&ev).await {
                                    Ok(()) => {
                                        saved_foreign.set(true);
                                        toast_api.success(
                                            "Saved to My Links".to_string(),
                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                        );
                                    }
                                    Err(e) => {
                                        toast_api.error(
                                            "Could not save link".to_string(),
                                            ToastOptions::new()
                                                .description(e)
                                                .duration(Duration::from_secs(3)),
                                        );
                                    }
                                }
                                saving_foreign.set(false);
                            });
                        },
                        if *saved_foreign.read() {
                            CheckIcon { class: "w-3 h-3".to_string() }
                            "Saved"
                        } else if *saving_foreign.read() {
                            "Saving..."
                        } else {
                            BookmarkIcon { class: "w-3 h-3".to_string() }
                            "Save"
                        }
                    }
                }
            }
        }
    } else {
        rsx! {
            div { class: "pt-2 mt-auto border-t border-border/50 flex items-center justify-between gap-2 text-[11px] text-muted-foreground",
                div { class: "flex items-center gap-2 min-w-0",
                    span { "{rel_time}" }
                    if is_arch {
                        span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground font-medium",
                            "Archived"
                        }
                    }
                }
                if is_fav {
                    StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                }
            }
        }
    };

    rsx! {
        div { class: "group relative flex flex-col rounded-2xl bg-card border border-border/60 shadow-xs hover:border-blue-500/40 transition overflow-hidden",
            if show_report_banner {
                NoteFollowReportBanner {
                    event_id: event.id.to_hex(),
                }
            }

            if compact_list {
                div { class: "p-3.5 flex items-center gap-3.5",
                    if let Some(ref img) = image_url {
                        div { class: "w-14 h-14 rounded-xl bg-muted overflow-hidden shrink-0",
                            img {
                                src: "{img}",
                                alt: "{title}",
                                class: "w-full h-full object-cover",
                                loading: "lazy",
                            }
                        }
                    } else {
                        div { class: "w-12 h-12 rounded-xl bg-blue-500/10 text-blue-500 flex items-center justify-center shrink-0",
                            LinkIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                    div { class: "flex-1 min-w-0 space-y-1",
                        div { class: "flex items-start justify-between gap-2",
                            if let Some(ref href) = safe_url {
                                a {
                                    href: "{href}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    class: "font-semibold text-sm text-foreground hover:text-blue-500 transition line-clamp-1 flex-1 min-w-0",
                                    "{title}"
                                }
                            } else {
                                span { class: "font-semibold text-sm text-foreground line-clamp-1 flex-1 min-w-0",
                                    "{title}"
                                }
                            }
                            {card_menu}
                        }
                        div { class: "flex items-center gap-2 text-xs text-muted-foreground flex-wrap",
                            span { class: "truncate max-w-[14rem]", "{domain}" }
                            if !hashtags.is_empty() {
                                for tag in hashtags.iter().take(3) {
                                    {
                                        let t = tag.clone();
                                        rsx! {
                                            button {
                                                key: "ltag-{t}",
                                                r#type: "button",
                                                class: "px-2 py-0.5 rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 text-[11px] hover:bg-blue-500/20 transition cursor-pointer",
                                                onclick: move |_| {
                                                    if let Some(cb) = on_tag_click {
                                                        cb.call(t.clone());
                                                    }
                                                },
                                                "#{tag}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        {footer_bar}
                    }
                }
            } else {
                if let Some(ref img) = image_url {
                    if let Some(ref href) = safe_url {
                        a {
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "block aspect-[16/9] w-full bg-muted overflow-hidden",
                            img {
                                src: "{img}",
                                alt: "{title}",
                                class: "w-full h-full object-cover group-hover:scale-[1.02] transition-transform duration-300",
                                loading: "lazy",
                            }
                        }
                    } else {
                        div { class: "aspect-[16/9] w-full bg-muted overflow-hidden",
                            img {
                                src: "{img}",
                                alt: "{title}",
                                class: "w-full h-full object-cover",
                                loading: "lazy",
                            }
                        }
                    }
                }

                div { class: "p-4 flex flex-col flex-1 gap-2",
                    div { class: "flex items-start justify-between gap-2",
                        div { class: "flex items-center gap-1.5 min-w-0 text-xs text-muted-foreground",
                            LinkIcon { class: "w-3.5 h-3.5 shrink-0 text-blue-500".to_string() }
                            span { class: "truncate", "{domain}" }
                        }
                        {card_menu}
                    }

                    if let Some(ref href) = safe_url {
                        a {
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "font-semibold text-[15px] leading-snug text-foreground hover:text-blue-500 transition line-clamp-2",
                            "{title}"
                        }
                    } else {
                        h3 { class: "font-semibold text-[15px] leading-snug text-foreground line-clamp-2",
                            "{title}"
                        }
                    }

                    if !description.trim().is_empty() {
                        p { class: "text-xs text-muted-foreground line-clamp-3 leading-relaxed",
                            "{description}"
                        }
                    }

                    if !hashtags.is_empty() {
                        div { class: "flex flex-wrap gap-1.5 pt-0.5",
                            for tag in hashtags.iter().take(5) {
                                {
                                    let t = tag.clone();
                                    rsx! {
                                        button {
                                            key: "tag-{t}",
                                            r#type: "button",
                                            class: "px-2 py-0.5 rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 text-[11px] font-medium hover:bg-blue-500/20 transition cursor-pointer",
                                            onclick: move |_| {
                                                if let Some(cb) = on_tag_click {
                                                    cb.call(t.clone());
                                                }
                                            },
                                            "#{tag}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    {footer_bar}
                }
            }
        }

        if *show_delete_confirm.read() {
            ConfirmModal {
                title: "Delete Web Bookmark?".to_string(),
                message: format!("This will request deletion of \"{}\" from your relays.", title),
                confirm_text: Some("Delete".to_string()),
                cancel_text: Some("Cancel".to_string()),
                on_confirm: move |_| {
                    show_delete_confirm.set(false);
                    is_deleting.set(true);
                    let ev = event_for_del.clone();
                    let ev_id_hex = ev.id.to_hex();
                    let toast_api = toast;
                    spawn(async move {
                        match webbookmarks::delete_webbookmark(&ev).await {
                            Ok(()) => {
                                toast_api.success(
                                    "Web bookmark deleted".to_string(),
                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                );
                                if let Some(cb) = on_deleted {
                                    cb.call(ev_id_hex);
                                }
                            }
                            Err(e) => {
                                toast_api.error(
                                    "Failed to delete bookmark".to_string(),
                                    ToastOptions::new()
                                        .description(e)
                                        .duration(Duration::from_secs(3)),
                                );
                            }
                        }
                        is_deleting.set(false);
                    });
                },
                on_cancel: move |_| show_delete_confirm.set(false),
            }
        }
    }
}

#[component]
pub fn WebBookmarkCardSkeleton(#[props(default = false)] compact_list: bool) -> Element {
    if compact_list {
        return rsx! {
            div { class: "rounded-2xl bg-card border border-border/60 p-3.5 flex items-center gap-3.5 animate-pulse",
                div { class: "w-12 h-12 rounded-xl bg-muted shrink-0" }
                div { class: "flex-1 space-y-2",
                    div { class: "h-4 bg-muted rounded w-3/5" }
                    div { class: "h-3 bg-muted rounded w-2/5" }
                }
            }
        };
    }
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 overflow-hidden animate-pulse",
            div { class: "aspect-[16/9] bg-muted" }
            div { class: "p-4 space-y-2.5",
                div { class: "h-3 bg-muted rounded w-1/3" }
                div { class: "h-4 bg-muted rounded w-4/5" }
                div { class: "h-3 bg-muted rounded w-full" }
                div { class: "h-3 bg-muted rounded w-2/3" }
            }
        }
    }
}
