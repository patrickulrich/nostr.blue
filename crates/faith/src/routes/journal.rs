//! Personal Faith Study Journal (Public NIP-84 + Private Encrypted NIP-78)
//!
//! Unified personal archive of every passage the user has highlighted or reflected
//! on — both private encrypted notes (synced via NIP-44 kind 30078) and public
//! Nostr highlights (NIP-84 kind 9802) — filterable by privacy, highlight ribbon
//! color, tradition, and keyword, with inline Edit, Delete, Verse Card, and
//! 1-click "Share to Nostr" promotion.
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    BookOpenIcon, EditIcon, GlobeIcon, ImageAltIcon, LockIcon, SearchIcon, TrashIcon,
};
use crate::components::scripture::{
    ScriptureHighlightDraft, ScriptureHighlightModal, VerseCardModal,
};
use crate::components::HighlightCard;
use crate::hooks::use_stale_guard;
use crate::route_paths;
use crate::stores::faith_store::{self, PrivateHighlight};
use crate::stores::settings_store::FaithSettings;
use crate::stores::{auth_store, bible_store, nostr_client, quran_store};
use crate::utils::format_relative_time_or;
use crate::utils::nip84::{Highlight, HighlightColor};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrivacyFilter {
    All,
    Private,
    Public,
}

#[derive(Clone)]
enum JournalEntry {
    Private(Box<PrivateHighlight>),
    Public(Box<Highlight>),
}

impl JournalEntry {
    fn created_at(&self) -> u64 {
        match self {
            Self::Private(p) => p.updated_at.max(p.created_at),
            Self::Public(h) => h.created_at,
        }
    }

    fn matches_tradition(&self, faith: &FaithSettings) -> bool {
        let show_bible = if !faith.enabled && !faith.has_bible() && !faith.has_quran() {
            true
        } else {
            faith.has_bible()
        };
        let show_quran = if !faith.enabled && !faith.has_bible() && !faith.has_quran() {
            true
        } else {
            faith.has_quran()
        };
        match self {
            Self::Private(p) => {
                (p.tradition == "bible" && show_bible)
                    || (p.tradition == "quran" && show_quran)
            }
            Self::Public(h) => match &h.scripture_ref {
                Some(r) if r.is_bible() => show_bible,
                Some(r) if r.is_quran() => show_quran,
                _ => true,
            },
        }
    }

    fn matches_color(&self, color: Option<HighlightColor>) -> bool {
        let Some(target) = color else {
            return true;
        };
        match self {
            Self::Private(p) => p.color == target,
            Self::Public(h) => h.color.unwrap_or(HighlightColor::Gold) == target,
        }
    }

    fn matches_query(&self, q_lower: &str) -> bool {
        if q_lower.is_empty() {
            return true;
        }
        match self {
            Self::Private(p) => {
                p.content.to_ascii_lowercase().contains(q_lower)
                    || p.reference.to_ascii_lowercase().contains(q_lower)
                    || p.note
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q_lower)
                    || p.tags.iter().any(|t| t.contains(q_lower))
            }
            Self::Public(h) => {
                h.content.to_ascii_lowercase().contains(q_lower)
                    || h.context
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q_lower)
                    || h.comment
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(q_lower)
                    || h.hashtags.iter().any(|t| t.contains(q_lower))
            }
        }
    }
}

#[component]
pub fn FaithJournalPanel(faith: FaithSettings) -> Element {
    let mut privacy = use_signal(|| PrivacyFilter::All);
    let mut color_filter = use_signal(|| None::<HighlightColor>);
    let mut search = use_signal(String::new);
    let mut editing_private = use_signal(|| None::<PrivateHighlight>);
    let mut saving_edit = use_signal(|| false);
    let mut promoting_id = use_signal(|| None::<String>);
    // (text, reference, reflection, share_url, is_quran)
    let mut verse_card = use_signal(|| None::<(String, String, Option<String>, String, bool)>);
    let toast = consume_toast();

    let auth_state = auth_store::AUTH_STATE.read();
    let is_authenticated = auth_state.is_authenticated;
    let active_pubkey = auth_state.pubkey.clone();
    drop(auth_state);
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let is_syncing = *faith_store::PRIVATE_HIGHLIGHTS_SYNCING.read();
    let hydrate_guard = use_stale_guard();
    let mut last_account = use_signal(|| None::<Option<String>>);

    // Reactively hydrate private & public highlights on mount, account switch, logout, or signer attach
    use_effect(use_reactive(
        (&active_pubkey, &has_signer),
        move |(pk_opt, _signer_ready)| {
            let account_changed = last_account.peek().as_ref() != Some(&pk_opt);
            if account_changed {
                last_account.set(Some(pk_opt.clone()));
                editing_private.set(None);
                verse_card.set(None);
                promoting_id.set(None);
                saving_edit.set(false);
            }
            let stamp = hydrate_guard.bump();
            let session_gen = auth_store::session_generation();
            spawn(async move {
                let _ = faith_store::load_private_highlights().await;
                if hydrate_guard.is_stale(stamp) || !auth_store::session_current(session_gen) {
                    return;
                }
                if let Some(pk_hex) = pk_opt
                    && let Ok(pubkey) = nostr_sdk::prelude::PublicKey::parse(&pk_hex)
                {
                    let _ = futures::join!(
                        bible_store::fetch_user_highlights(&pubkey),
                        quran_store::fetch_user_highlights(&pubkey),
                    );
                }
            });
        },
    ));

    let show_bible = if !faith.enabled && !faith.has_bible() && !faith.has_quran() {
        true
    } else {
        faith.has_bible()
    };
    let show_quran = if !faith.enabled && !faith.has_bible() && !faith.has_quran() {
        true
    } else {
        faith.has_quran()
    };
    let private_items = faith_store::PRIVATE_HIGHLIGHTS.read().clone();
    let mut public_items: Vec<Highlight> = Vec::new();
    let mut seen_pub = std::collections::HashSet::new();
    if show_bible {
        for h in bible_store::USER_HIGHLIGHTS.read().iter() {
            if seen_pub.insert(h.event.id) {
                public_items.push(h.clone());
            }
        }
    }
    if show_quran {
        for h in quran_store::USER_HIGHLIGHTS.read().iter() {
            if seen_pub.insert(h.event.id) {
                public_items.push(h.clone());
            }
        }
    }

    let priv_count = private_items
        .iter()
        .filter(|p| {
            (p.tradition == "bible" && show_bible)
                || (p.tradition == "quran" && show_quran)
        })
        .count();
    let pub_count = public_items.len();

    let cur_privacy = *privacy.read();
    let cur_color = *color_filter.read();
    let q_lower = search.read().trim().to_ascii_lowercase();

    let mut entries: Vec<JournalEntry> = Vec::new();
    if matches!(cur_privacy, PrivacyFilter::All | PrivacyFilter::Private) {
        for p in private_items {
            entries.push(JournalEntry::Private(Box::new(p)));
        }
    }
    if matches!(cur_privacy, PrivacyFilter::All | PrivacyFilter::Public) {
        for h in public_items {
            entries.push(JournalEntry::Public(Box::new(h)));
        }
    }
    entries.retain(|e| {
        e.matches_tradition(&faith)
            && e.matches_color(cur_color)
            && e.matches_query(&q_lower)
    });
    entries.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at()));

    rsx! {
        div { class: "space-y-4",
            // Header
            div { class: "flex flex-wrap items-center justify-between gap-3",
                div {
                    h2 { class: "text-lg font-bold text-foreground", "My Study Journal" }
                    p { class: "text-xs text-muted-foreground",
                        if is_authenticated {
                            "Your private encrypted study notes and public Nostr highlights in one place."
                        } else {
                            "Private notes are saved locally on this device. Sign in to sync encrypted across devices or share publicly."
                        }
                    }
                }
                if is_syncing {
                    span { class: "text-xs text-muted-foreground animate-pulse",
                        "Syncing encrypted notes..."
                    }
                }
            }

            // Search + Privacy Tabs
            div { class: "flex flex-col sm:flex-row gap-2.5",
                div { class: "relative flex-1",
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2".to_string() }
                    input {
                        r#type: "text",
                        placeholder: "Search your highlights, notes, or references...",
                        class: "w-full pl-9 pr-3 py-2 rounded-lg border border-border bg-background text-sm focus:outline-none focus:ring-2 focus:ring-primary",
                        value: "{search}",
                        oninput: move |evt| search.set(evt.value()),
                    }
                }
                div { class: "flex gap-1 bg-muted/50 p-1 rounded-lg shrink-0",
                    for (mode, key_id, label, count) in [
                        (PrivacyFilter::All, "all", "All".to_string(), priv_count + pub_count),
                        (PrivacyFilter::Private, "private", tr("faith.study_notes"), priv_count),
                        (PrivacyFilter::Public, "public", tr("faith.highlights"), pub_count),
                    ] {
                        button {
                            key: "{key_id}",
                            r#type: "button",
                            class: if cur_privacy == mode {
                                "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-md bg-background text-foreground shadow-xs text-xs font-semibold transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-md text-muted-foreground hover:text-foreground text-xs font-medium transition cursor-pointer"
                            },
                            onclick: move |_| privacy.set(mode),
                            if mode == PrivacyFilter::Private {
                                crate::components::icons::LockIcon { class: "w-3 h-3".to_string() }
                            } else if mode == PrivacyFilter::Public {
                                crate::components::icons::GlobeIcon { class: "w-3 h-3".to_string() }
                            }
                            "{label} ({count})"
                        }
                    }
                }
            }

            // Color Ribbon Filter Swatches
            div { class: "flex items-center gap-2 flex-wrap",
                span { class: "text-xs text-muted-foreground", "Color:" }
                button {
                    r#type: "button",
                    class: if cur_color.is_none() {
                        "px-2.5 py-0.5 rounded-full bg-primary/15 text-primary text-xs font-semibold"
                    } else {
                        "px-2.5 py-0.5 rounded-full bg-muted text-muted-foreground hover:text-foreground text-xs"
                    },
                    onclick: move |_| color_filter.set(None),
                    "Any"
                }
                for color in HighlightColor::ALL.iter().copied() {
                    {
                        let active = cur_color == Some(color);
                        rsx! {
                            button {
                                key: "{color.id()}",
                                r#type: "button",
                                title: "{color.label()}",
                                class: if active {
                                    "w-6 h-6 rounded-full {color.swatch_class()} ring-2 ring-offset-2 ring-offset-background ring-foreground transition"
                                } else {
                                    "w-5 h-5 rounded-full {color.swatch_class()} opacity-75 hover:opacity-100 transition"
                                },
                                onclick: move |_| {
                                    if active {
                                        color_filter.set(None);
                                    } else {
                                        color_filter.set(Some(color));
                                    }
                                },
                            }
                        }
                    }
                }
            }

            // Entries
            if entries.is_empty() {
                div { class: "text-center py-14 rounded-2xl border border-dashed border-border space-y-2",
                    p { class: "text-base font-semibold text-foreground",
                        if q_lower.is_empty() && cur_color.is_none() {
                            "Your study journal is empty"
                        } else {
                            "No notes match your filter"
                        }
                    }
                    p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                        "Tap any verse while reading to save a private encrypted reflection or publish a public Nostr highlight."
                    }
                }
            } else {
                div { class: "space-y-3.5",
                    for entry in entries.into_iter() {
                        match entry {
                            JournalEntry::Public(hl) => rsx! {
                                HighlightCard {
                                    key: "{hl.event.id}",
                                    event: hl.event.clone(),
                                }
                            },
                            JournalEntry::Private(priv_h) => {
                                let key = format!("priv-{}", priv_h.id);
                                let ts = format_relative_time_or(priv_h.updated_at, "Just now");
                                let is_promoting =
                                    promoting_id.read().as_deref() == Some(priv_h.id.as_str());
                                let item_for_edit = (*priv_h).clone();
                                let item_for_promote = (*priv_h).clone();
                                let id_for_delete = priv_h.id.clone();
                                let card_text = priv_h.content.clone();
                                let card_ref = priv_h.reference.clone();
                                let card_note = priv_h.note.clone();
                                let card_is_quran = priv_h.tradition == "quran";
                                let card_url = if card_is_quran {
                                    quran_store::get_nostr_blue_quran_faith_url(
                                        priv_h.chapter_num,
                                        priv_h.verses.first().copied(),
                                    )
                                } else {
                                    bible_store::get_nostr_blue_bible_verse_url(
                                        &priv_h.translation,
                                        &priv_h.book_or_surah,
                                        priv_h.chapter_num,
                                        priv_h.verses.first().copied(),
                                    )
                                };
                                let read_route = if priv_h.tradition == "bible" {
                                    route_paths::faith_bible_chapter(
                                        &priv_h.translation,
                                        &priv_h.book_or_surah,
                                        priv_h.chapter_num,
                                        priv_h.verses.first().copied(),
                                    )
                                } else {
                                    route_paths::faith_quran_surah(
                                        priv_h.chapter_num,
                                        priv_h.verses.first().copied(),
                                    )
                                };
                                rsx! {
                                    article {
                                        key: "{key}",
                                        class: "bg-card rounded-xl border border-border border-l-4 {priv_h.color.border_class()} p-4 space-y-3",
                                        div { class: "flex items-center justify-between gap-2 text-xs",
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted text-foreground font-semibold",
                                                    LockIcon { class: "w-3 h-3".to_string() }
                                                    "Private Encrypted"
                                                }
                                                span { class: "text-muted-foreground", "{ts}" }
                                            }
                                            Link {
                                                to: read_route,
                                                class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline",
                                                BookOpenIcon { class: "w-3.5 h-3.5".to_string() }
                                                "{priv_h.reference}"
                                            }
                                        }

                                        p { class: "font-serif text-base leading-relaxed text-foreground whitespace-pre-wrap",
                                            "“{priv_h.content}”"
                                        }

                                        if let Some(ref note) = priv_h.note {
                                            div { class: "px-3.5 py-2.5 rounded-lg bg-muted/40 border border-border/60 text-sm text-foreground leading-relaxed whitespace-pre-wrap",
                                                "{note}"
                                            }
                                        }

                                        if !priv_h.tags.is_empty() {
                                            div { class: "flex flex-wrap gap-1.5",
                                                for t in priv_h.tags.iter() {
                                                    span {
                                                        key: "{t}",
                                                        class: "px-2 py-0.5 rounded-full bg-secondary/70 text-muted-foreground text-[11px] font-medium",
                                                        "#{t}"
                                                    }
                                                }
                                            }
                                        }

                                        // Private entry actions
                                        div { class: "flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-border/50",
                                            div { class: "flex items-center gap-1.5",
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg hover:bg-muted text-xs text-muted-foreground hover:text-foreground transition",
                                                    onclick: move |_| editing_private.set(Some(item_for_edit.clone())),
                                                    EditIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Edit"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg hover:bg-muted text-xs text-muted-foreground hover:text-foreground transition",
                                                    onclick: move |_| {
                                                        verse_card.set(Some((
                                                            card_text.clone(),
                                                            card_ref.clone(),
                                                            card_note.clone(),
                                                            card_url.clone(),
                                                            card_is_quran,
                                                        )));
                                                    },
                                                    ImageAltIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Card"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg hover:bg-destructive/10 text-xs text-muted-foreground hover:text-destructive transition",
                                                    onclick: move |_| {
                                                        let id = id_for_delete.clone();
                                                        let toast_c = toast;
                                                        let session_gen = auth_store::session_generation();
                                                        spawn(async move {
                                                            let res = faith_store::delete_private_highlight(&id).await;
                                                            if !auth_store::session_current(session_gen) {
                                                                return;
                                                            }
                                                            match res {
                                                                Ok(()) => toast_c.info(
                                                                    "Private note deleted".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                ),
                                                                Err(e) => toast_c.error(
                                                                    "Delete failed".to_string(),
                                                                    ToastOptions::new().description(e),
                                                                ),
                                                            }
                                                        });
                                                    },
                                                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Delete"
                                                }
                                            }

                                            if is_authenticated {
                                                button {
                                                    r#type: "button",
                                                    disabled: is_promoting,
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary/12 hover:bg-primary/20 text-primary text-xs font-semibold transition disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let item = item_for_promote.clone();
                                                        let pid = item.id.clone();
                                                        let toast_c = toast;
                                                        let session_gen = auth_store::session_generation();
                                                        promoting_id.set(Some(pid));
                                                        spawn(async move {
                                                            let res = faith_store::promote_private_to_public(&item, false).await;
                                                            if !auth_store::session_current(session_gen) {
                                                                return;
                                                            }
                                                            promoting_id.set(None);
                                                            match res {
                                                                Ok(_) => toast_c.success(
                                                                    "Shared publicly to Nostr!".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                                ),
                                                                Err(e) => toast_c.error(
                                                                    "Share failed".to_string(),
                                                                    ToastOptions::new().description(e),
                                                                ),
                                                            }
                                                        });
                                                    },
                                                    GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                                                    if is_promoting { "Sharing..." } else { "Share to Nostr" }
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

            // Edit Private Highlight Modal
            if let Some(item) = editing_private.read().clone() {
                ScriptureHighlightModal {
                    content: item.content.clone(),
                    reference: item.reference.clone(),
                    initial_color: item.color,
                    initial_note: item.note.clone().unwrap_or_default(),
                    initial_tags: item.tags.clone(),
                    force_private: Some(true),
                    title: "Edit Private Study Note".to_string(),
                    submit_label: Some("Update Note".to_string()),
                    submitting: *saving_edit.read(),
                    on_cancel: move |_| editing_private.set(None),
                    on_confirm: move |draft: ScriptureHighlightDraft| {
                        let id = item.id.clone();
                        let toast_c = toast;
                        let session_gen = auth_store::session_generation();
                        saving_edit.set(true);
                        spawn(async move {
                            let res = faith_store::update_private_highlight(
                                &id,
                                draft.note,
                                draft.color,
                                draft.tags,
                            )
                            .await;
                            if !auth_store::session_current(session_gen) {
                                return;
                            }
                            saving_edit.set(false);
                            match res {
                                Ok(()) => {
                                    editing_private.set(None);
                                    toast_c.success(
                                        "Private note updated".to_string(),
                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                    );
                                }
                                Err(e) => {
                                    toast_c.error(
                                        "Update failed".to_string(),
                                        ToastOptions::new().description(e),
                                    );
                                }
                            }
                        });
                    },
                }
            }

            // Verse Card Modal
            if let Some((text, reference, refl, share_url, is_quran)) = verse_card.read().clone() {
                VerseCardModal {
                    verse_text: text,
                    reference,
                    initial_reflection: refl,
                    share_url: Some(share_url),
                    is_quran,
                    on_close: move |_| verse_card.set(None),
                }
            }
        }
    }
}
