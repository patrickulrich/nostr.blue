use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::{NoteFollowReportBanner, UserAvatar, WotAuthorCue};
use crate::hooks::{use_author_metadata, use_content_filter};
use crate::routes::Route;
use crate::utils::format::format_npub_short;
use crate::utils::{format::truncate_with_word_break, time::format_relative_time};
use dioxus::prelude::*;
use nostr_sdk::prelude::{Coordinate, Event as NostrEvent, Nip19Coordinate, RelayUrl, ToBech32};
use std::collections::HashSet;
use std::rc::Rc;

/// Card component for displaying a custom NIP (`kind 30817`) from Nostr.
#[component]
pub fn CustomNipCard(
    event: NostrEvent,
    #[props(default = None)] author_name: Option<String>,
    #[props(default = None)] author_picture: Option<String>,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
) -> Element {
    let identifier = event.tags.identifier().unwrap_or_default().to_string();
    let event_id_hex = event.id.to_hex();
    let author_pubkey = event.pubkey.to_hex();
    let hashtags: Vec<String> = event
        .tags
        .iter()
        .filter(|t| t.kind() == "t")
        .filter_map(|t| t.content().map(str::to_string))
        .collect();
    let content_filter = use_content_filter(
        event_id_hex.clone(),
        author_pubkey.clone(),
        event.content.clone(),
        hashtags,
        cached_muted_posts,
        cached_blocked_users,
        cached_muted_words,
    );
    let author_metadata = use_author_metadata(author_pubkey.clone());

    if identifier.trim().is_empty() {
        return rsx! {};
    }

    if content_filter.hidden()
        && let Some(reason) = content_filter.hidden_reason()
    {
        return rsx! {
            div { class: "rounded-2xl bg-card/70 border border-border/50 p-4 flex items-center justify-between gap-3 text-sm text-muted-foreground",
                span { "{reason.label()}" }
                if reason.allow_reveal() {
                    button {
                        r#type: "button",
                        class: "text-xs font-medium text-primary hover:underline cursor-pointer shrink-0",
                        onclick: move |_| content_filter.show_anyway(),
                        "Show anyway"
                    }
                }
            }
        };
    }

    let title = event
        .tags
        .iter()
        .find(|t| t.kind() == "title")
        .and_then(|t| t.content().map(|s| s.to_string()))
        .unwrap_or_else(|| format!("Custom NIP: {identifier}"));
    let related_kinds: Vec<String> = event
        .tags
        .iter()
        .filter(|t| t.kind() == "k")
        .filter_map(|t| {
            let slice = t.as_slice();
            let num = slice.get(1)?;
            if let Some(name) = slice.get(2).filter(|n| !n.trim().is_empty()) {
                Some(format!("{num} · {name}"))
            } else {
                Some(num.to_string())
            }
        })
        .collect();

    let display_name = author_name
        .or_else(|| {
            author_metadata
                .read()
                .as_ref()
                .and_then(crate::stores::profiles::display_name_or_name)
        })
        .unwrap_or_else(|| format_npub_short(&author_pubkey));
    let profile_picture = author_picture.or_else(|| {
        author_metadata
            .read()
            .as_ref()
            .and_then(|m| m.picture.clone())
    });

    let naddr = {
        let coord = Coordinate::new(event.kind, event.pubkey).identifier(&identifier);
        let relays: Vec<RelayUrl> = vec![];
        Nip19Coordinate::new(coord, relays)
            .to_bech32()
            .unwrap_or_else(|_| identifier.clone())
    };
    let timestamp = format_relative_time(event.created_at);
    let preview = truncate_with_word_break(&event.content, 160);
    let extra_count = related_kinds.len().saturating_sub(3);

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 hover:shadow-md transition-all duration-200 p-4 flex flex-col gap-3 h-full",
            NoteFollowReportBanner { event_id: event_id_hex.clone() }
            div { class: "flex items-center gap-2.5",
                Link {
                    to: Route::Profile {
                        pubkey: author_pubkey.clone(),
                    },
                    class: "shrink-0",
                    UserAvatar {
                        picture: profile_picture,
                        name: display_name.clone(),
                        class: "w-8 h-8 rounded-full".to_string(),
                        author_pubkey: Some(author_pubkey.clone()),
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center gap-1.5 min-w-0",
                        Link {
                            to: Route::Profile {
                                pubkey: author_pubkey.clone(),
                            },
                            class: "text-sm font-medium text-foreground hover:text-primary transition truncate",
                            "{display_name}"
                        }
                        WotAuthorCue { author_pubkey: author_pubkey.clone() }
                    }
                    span { class: "text-xs text-muted-foreground block", "{timestamp}" }
                }
                span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-violet-500/12 text-violet-700 dark:text-violet-300 border border-violet-500/25 shrink-0",
                    "30817"
                }
                ContentMenu {
                    content_type: ContentMenuType::Article,
                    author_pubkey: author_pubkey.clone(),
                    naddr: naddr.clone(),
                    event_id: Some(event_id_hex),
                    title: Some(title.clone()),
                }
            }
            Link {
                to: Route::AddressViewer {
                    address: naddr,
                },
                class: "group flex-1 flex flex-col gap-2",
                h3 { class: "text-[15px] font-semibold text-foreground group-hover:text-primary transition-colors line-clamp-2 leading-snug",
                    "{title}"
                }
                if !preview.is_empty() {
                    p { class: "text-sm text-muted-foreground line-clamp-2 leading-relaxed",
                        "{preview}"
                    }
                }
                if !related_kinds.is_empty() {
                    div { class: "mt-auto pt-1 flex flex-wrap items-center gap-1",
                        for kind in related_kinds.iter().take(3) {
                            span {
                                key: "{kind}",
                                class: "text-[11px] px-2 py-0.5 rounded-md bg-muted/70 text-muted-foreground font-mono",
                                "kind:{kind}"
                            }
                        }
                        if extra_count > 0 {
                            span { class: "text-[11px] text-muted-foreground font-mono pl-0.5",
                                "+{extra_count}"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Skeleton component matching `CustomNipCard` geometry.
#[component]
pub fn NipCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 animate-pulse flex flex-col gap-3",
            div { class: "flex items-center gap-2.5",
                div { class: "w-8 h-8 rounded-full bg-muted shrink-0" }
                div { class: "flex-1 space-y-1.5",
                    div { class: "h-3.5 bg-muted rounded w-28" }
                    div { class: "h-3 bg-muted rounded w-16" }
                }
                div { class: "h-5 w-12 bg-muted rounded-full" }
            }
            div { class: "h-4 bg-muted rounded w-3/4" }
            div { class: "space-y-1.5",
                div { class: "h-3.5 bg-muted rounded w-full" }
                div { class: "h-3.5 bg-muted rounded w-2/3" }
            }
            div { class: "flex gap-1.5 pt-1",
                div { class: "h-5 w-16 bg-muted rounded-md" }
                div { class: "h-5 w-16 bg-muted rounded-md" }
            }
        }
    }
}
