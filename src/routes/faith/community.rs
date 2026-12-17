//! Faith Community Reflections Feed (NIP-84 Kind 9802)
//!
//! Social fellowship feed of scripture highlights & reflections across Nostr,
//! automatically scoped to the user's selected tradition(s) (Bible-only,
//! Quran-only, or switchable when both are enabled).
use crate::components::{
    ClientInitializing, FeedTypeDropdown, FeedTypeOption, HighlightCard, HighlightCardSkeleton,
    LoadMoreNotice, MenuAlign,
};
use crate::hooks::{use_paginated_feed, FeedPage, Paint};
use crate::stores::settings_store::{FaithSettings, FaithTradition};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip84::{self, Highlight, SCRIPTURE_MOOD_TAGS};
use dioxus::prelude::*;
use nostr::key::PublicKey;

const PAGE_SIZE: usize = 25;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CommunityScope {
    Following,
    Global,
}

impl CommunityScope {
    fn label(self) -> &'static str {
        match self {
            Self::Following => "Following",
            Self::Global => "Global",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TraditionFilter {
    All,
    Bible,
    Quran,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct FeedQueryKey {
    scope: CommunityScope,
    tradition: TraditionFilter,
    mood: Option<String>,
    with_reflections_only: bool,
}

fn highlights_page(highlights: Vec<Highlight>) -> FeedPage<Highlight> {
    FeedPage::sized(
        highlights,
        |h: &Highlight| h.created_at.saturating_sub(1),
        PAGE_SIZE,
    )
}

#[component]
pub fn FaithCommunityPanel(faith: FaithSettings) -> Element {
    let show_tradition_filter = faith.has_both();
    let default_tradition = if faith.is_bible_only() {
        TraditionFilter::Bible
    } else if faith.is_quran_only() {
        TraditionFilter::Quran
    } else {
        TraditionFilter::All
    };

    let mut requested_scope = use_signal(|| CommunityScope::Global);
    let mut effective_scope = use_signal(|| CommunityScope::Global);
    let mut tradition_filter = use_signal(move || default_tradition);
    let mut selected_mood = use_signal(|| None::<String>);
    let mut reflections_only = use_signal(|| false);

    // Sync default tradition when FaithSettings changes
    use_effect(use_reactive(&default_tradition, move |def| {
        if !show_tradition_filter {
            tradition_filter.set(def);
        }
    }));

    let query_key = FeedQueryKey {
        scope: *requested_scope.read(),
        tradition: *tradition_filter.read(),
        mood: selected_mood.read().clone(),
        with_reflections_only: *reflections_only.read(),
    };

    let feed = use_paginated_feed(
        query_key,
        || true,
        move |key: FeedQueryKey, until: Option<u64>, paint: Paint<Highlight>| {
            let mut effective_scope = effective_scope;
            async move {
                let tradition_tags: &[&str] = match key.tradition {
                    TraditionFilter::All => &["bible", "quran", "faith"],
                    TraditionFilter::Bible => &["bible"],
                    TraditionFilter::Quran => &["quran"],
                };
                let (authors, fell_back_to_global) = match key.scope {
                    CommunityScope::Global => (None, false),
                    CommunityScope::Following => match load_followed_pubkeys().await {
                        Ok(list) if !list.is_empty() => (Some(list), false),
                        _ => (None, true),
                    },
                };

                if fell_back_to_global && until.is_some() {
                    return Ok(highlights_page(Vec::new()));
                }

                let raw = nip84::fetch_scripture_highlights_feed(
                    tradition_tags,
                    authors,
                    key.mood.as_deref(),
                    PAGE_SIZE,
                    until,
                )
                .await?;

                let filtered: Vec<Highlight> = if key.with_reflections_only {
                    raw.into_iter()
                        .filter(|h| h.comment.as_deref().is_some_and(|c| !c.trim().is_empty()))
                        .collect()
                } else {
                    raw
                };

                if until.is_none() {
                    let eff = if fell_back_to_global {
                        CommunityScope::Global
                    } else {
                        key.scope
                    };
                    paint.if_current(|| effective_scope.set(eff));
                }

                Ok(highlights_page(filtered))
            }
        },
        |h: &Highlight| h.event.id,
    );

    if !*feed.ready.read() {
        return rsx! { ClientInitializing {} };
    }

    let is_quran_theme = faith.effective_primary() == FaithTradition::Quran && faith.is_quran_only();
    let active_pill = if is_quran_theme {
        "bg-emerald-600 text-white"
    } else {
        "bg-amber-600 text-white"
    };

    rsx! {
        div { class: "space-y-4",
            // Top Controls Row
            div { class: "flex flex-wrap items-center justify-between gap-3",
                div {
                    h2 { class: "text-lg font-bold text-foreground",
                        if faith.is_bible_only() {
                            "Bible Fellowship & Reflections"
                        } else if faith.is_quran_only() {
                            "Quran Reflections"
                        } else {
                            "Faith Community"
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Passages, prayers, and reflections shared on Nostr (NIP-84)"
                    }
                }
                FeedTypeDropdown {
                    selected: *effective_scope.read(),
                    align: MenuAlign::Right,
                    trigger_class: "px-3 py-1.5 rounded-lg bg-accent hover:bg-accent/80 flex items-center gap-2 text-xs sm:text-sm font-medium transition-colors cursor-pointer".to_string(),
                    options: vec![
                        FeedTypeOption::new(CommunityScope::Global, CommunityScope::Global.label()),
                        FeedTypeOption::new(
                            CommunityScope::Following,
                            CommunityScope::Following.label(),
                        ),
                    ],
                    on_select: move |next: CommunityScope| {
                        requested_scope.set(next);
                        effective_scope.set(next);
                    },
                }
            }

            // Filter Bar: Tradition (when both enabled) + With Reflections + Mood Pills
            div { class: "flex flex-wrap items-center gap-1.5",
                if show_tradition_filter {
                    for (t_val, t_label) in [
                        (TraditionFilter::All, "All Scripture"),
                        (TraditionFilter::Bible, "Bible"),
                        (TraditionFilter::Quran, "Quran"),
                    ] {
                        button {
                            key: "{t_label}",
                            r#type: "button",
                            class: if *tradition_filter.read() == t_val {
                                "px-2.5 py-1 rounded-full text-xs font-semibold transition {active_pill}"
                            } else {
                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted hover:bg-muted/80 text-muted-foreground transition"
                            },
                            onclick: move |_| tradition_filter.set(t_val),
                            "{t_label}"
                        }
                    }
                    span { class: "w-px h-4 bg-border mx-1" }
                }

                button {
                    r#type: "button",
                    class: if *reflections_only.read() {
                        "px-2.5 py-1 rounded-full text-xs font-semibold transition {active_pill}"
                    } else {
                        "px-2.5 py-1 rounded-full text-xs font-medium bg-muted hover:bg-muted/80 text-muted-foreground transition"
                    },
                    onclick: move |_| {
                        let cur = *reflections_only.read();
                        reflections_only.set(!cur);
                    },
                    "With Reflections"
                }

                for (tag_id, tag_label) in SCRIPTURE_MOOD_TAGS.iter().take(6) {
                    {
                        let is_active = selected_mood.read().as_deref() == Some(*tag_id);
                        let id_owned = (*tag_id).to_string();
                        rsx! {
                            button {
                                key: "{tag_id}",
                                r#type: "button",
                                class: if is_active {
                                    "px-2.5 py-1 rounded-full text-xs font-semibold transition {active_pill}"
                                } else {
                                    "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/70 hover:bg-muted text-muted-foreground transition"
                                },
                                onclick: move |_| {
                                    if is_active {
                                        selected_mood.set(None);
                                    } else {
                                        selected_mood.set(Some(id_owned.clone()));
                                    }
                                },
                                "#{tag_label}"
                            }
                        }
                    }
                }
            }

            // Feed List
            if let Some(err) = feed.error.read().as_ref() {
                div { class: "text-center py-8 text-destructive text-sm",
                    "Error loading community reflections: {err}"
                }
            } else if (*feed.loading.read() || !*feed.settled.read()) && feed.items.read().is_empty() {
                div { class: "space-y-4",
                    for _ in 0..4 {
                        HighlightCardSkeleton {}
                    }
                }
            } else if feed.items.read().is_empty() {
                div { class: "text-center py-14 rounded-2xl border border-dashed border-border space-y-2",
                    p { class: "text-base font-semibold text-foreground",
                        "No reflections found for this filter yet"
                    }
                    p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                        "Open any chapter, tap verses that speak to you, and share your first reflection with the Nostr community."
                    }
                }
            } else {
                div { class: "space-y-4",
                    for hl in feed.items.read().iter() {
                        HighlightCard {
                            key: "{hl.event.id}",
                            event: hl.event.clone(),
                        }
                    }
                    if feed.load_more_error.read().is_some() {
                        LoadMoreNotice {
                            on_retry: move |_| feed.retry_load_more.call(()),
                        }
                    }
                    div { id: "{feed.sentinel_id}", class: "h-4" }
                    if (*feed.loading.read() || *feed.loading_more.read()) && !feed.items.read().is_empty() {
                        div { class: "py-2", HighlightCardSkeleton {} }
                    }
                    if !*feed.has_more.read() && !feed.items.read().is_empty() {
                        div { class: "text-center py-6 text-muted-foreground text-xs",
                            "You've reached the end of reflections"
                        }
                    }
                }
            }
        }
    }
}

async fn load_followed_pubkeys() -> Result<Vec<PublicKey>, String> {
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        return Ok(Vec::new());
    };
    let contacts = nostr_client::fetch_contacts(pubkey_str).await?;
    let mut pubkeys: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|pk| PublicKey::from_hex(pk).ok())
        .collect();
    if let Ok(me) = nostr_client::get_cached_pubkey()
        && !pubkeys.contains(&me)
    {
        pubkeys.push(me);
    }
    Ok(pubkeys)
}
