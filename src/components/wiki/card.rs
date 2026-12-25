//! Wiki Card Components — NIP-54 (`kind 30818`)
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::icons::{BookOpenIcon, Link2Icon};
use crate::components::publication::asciidoc_content::AsciiDocPreview;
use crate::components::{NoteFollowReportBanner, UserAvatar, WotAuthorCue};
use crate::routes::Route;
use crate::stores::profiles;
use crate::stores::wiki_store::{CachedWikiPage, WikiMetadata};
use crate::utils::asciidoc::content_to_plain_text;
use crate::utils::format::format_npub_short;
use crate::utils::parsing::asciidoc::detect_content_format_for_event;
use crate::utils::time::format_relative_time_ex;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;
use nostr::types::time::Timestamp;

/// Tracked profile lookup that queues a background profile fetch when missing.
fn tracked_author_info(author_hex: &str) -> (String, Option<String>) {
    let profile = profiles::get_profile_tracked(author_hex);
    if profile.is_none() {
        profiles::queue_profile_request(author_hex.to_string());
    }
    let name = profile
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| format_npub_short(author_hex));
    let picture = profile.as_ref().and_then(|p| p.picture.clone());
    (name, picture)
}

/// Wiki page card for feed display.
#[component]
pub fn WikiCard(page: CachedWikiPage) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(page.event.clone());
    let nav = use_navigator();
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let author_hex = page.event.pubkey.to_hex();
    let (author_name, author_picture) = tracked_author_info(&author_hex);
    let identifier = page.article.identifier.clone();
    let author_npub = page
        .event
        .pubkey
        .to_bech32()
        .unwrap_or_else(|_| author_hex.clone());
    let time_ago = format_relative_time_ex(page.event.created_at, true, true);
    let naddr = page.article.naddr.clone();
    let event_id = page.event.id.to_hex();
    let format = detect_content_format_for_event(
        &page.event.content,
        Some(30818),
        page.article.mime_type.as_ref().map(|m| m.standard.as_str()),
        Some(page.event.created_at.as_secs()),
    );

    let card_click = move |_| {
        nav.push(Route::WikiDetail {
            npub: author_npub.clone(),
            identifier: identifier.clone(),
        });
    };

    rsx! {
        div {
            class: "relative rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 hover:shadow-md transition-all duration-200 p-4 cursor-pointer flex flex-col gap-3 h-full",
            onclick: card_click,
            NoteFollowReportBanner { event_id: event_id.clone() }
            div { class: "flex items-start justify-between gap-2",
                div { class: "min-w-0 flex-1 space-y-1",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-mono bg-muted/70 text-muted-foreground",
                            "{page.article.identifier}"
                        }
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-primary/10 text-primary",
                            "{format.label()}"
                        }
                        if page.article.defer_to.is_some() {
                            span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                "Deferred"
                            }
                        }
                    }
                    h3 { class: "nb-font-editorial font-bold text-lg text-foreground line-clamp-2 leading-snug",
                        "{page.article.title}"
                    }
                }
                div {
                    class: "shrink-0",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    ContentMenu {
                        content_type: ContentMenuType::Wiki,
                        author_pubkey: author_hex.clone(),
                        naddr,
                        event_id: Some(event_id),
                        title: Some(page.article.title.clone()),
                    }
                }
            }
            if let Some(ref summary) = page.article.summary {
                p { class: "text-sm text-muted-foreground line-clamp-3 leading-relaxed", "{summary}" }
            } else {
                AsciiDocPreview { content: page.event.content.clone(), max_chars: 160 }
            }
            if !page.article.topics.is_empty() || !page.forward_links.is_empty() {
                div { class: "flex flex-wrap items-center gap-1.5",
                    for topic in page.article.topics.iter().take(3) {
                        span {
                            key: "t-{topic}",
                            class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-blue-500/10 text-blue-700 dark:text-blue-300",
                            "#{topic}"
                        }
                    }
                    for link in page.forward_links.iter().take(3) {
                        span {
                            key: "w-{link}",
                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-md text-[11px] bg-muted/70 text-muted-foreground",
                            Link2Icon { class: "w-3 h-3 shrink-0".to_string() }
                            "{link}"
                        }
                    }
                    if page.forward_links.len() > 3 {
                        span { class: "text-[11px] text-muted-foreground",
                            "+{page.forward_links.len() - 3}"
                        }
                    }
                }
            }
            div { class: "mt-auto flex items-center justify-between pt-2.5 border-t border-border/50 gap-2",
                div { class: "flex items-center gap-2 min-w-0",
                    UserAvatar {
                        picture: author_picture,
                        name: author_name.clone(),
                        class: "w-6 h-6 rounded-full shrink-0".to_string(),
                        author_pubkey: Some(author_hex.clone()),
                    }
                    span { class: "text-xs font-medium text-muted-foreground truncate",
                        "{author_name}"
                    }
                    WotAuthorCue { author_pubkey: author_hex }
                }
                span { class: "text-xs text-muted-foreground shrink-0", "{time_ago}" }
            }
        }
    }
}

/// Compact wiki card for lists.
#[component]
pub fn WikiCardCompact(page: CachedWikiPage) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(page.event.clone());
    let nav = use_navigator();
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }
    let identifier = page.article.identifier.clone();
    let author_npub = page
        .event
        .pubkey
        .to_bech32()
        .unwrap_or_else(|_| page.article.pubkey.clone());
    let card_click = move |_| {
        nav.push(Route::WikiDetail {
            npub: author_npub.clone(),
            identifier: identifier.clone(),
        });
    };
    rsx! {
        div {
            class: "flex items-start gap-3 p-3 rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 transition-colors cursor-pointer",
            onclick: card_click,
            div { class: "shrink-0 w-9 h-9 rounded-xl bg-primary/10 flex items-center justify-center text-primary",
                BookOpenIcon { class: "w-4 h-4".to_string() }
            }
            div { class: "flex-1 min-w-0",
                h4 { class: "font-medium text-foreground line-clamp-1", "{page.article.title}" }
                p { class: "text-xs font-mono text-muted-foreground mt-0.5 truncate",
                    "{page.article.identifier}"
                }
            }
            if !page.forward_links.is_empty() {
                span { class: "shrink-0 text-xs text-muted-foreground",
                    "{page.forward_links.len()} links"
                }
            }
        }
    }
}

/// Wiki card for search results.
#[component]
pub fn WikiCardSearchResult(
    page: CachedWikiPage,
    #[props(default = None)] highlight: Option<String>,
) -> Element {
    let _ = &highlight;
    let nav = use_navigator();
    let author_hex = page.event.pubkey.to_hex();
    let (author_name, author_picture) = tracked_author_info(&author_hex);
    let identifier = page.article.identifier.clone();
    let author_npub = page
        .event
        .pubkey
        .to_bech32()
        .unwrap_or_else(|_| author_hex.clone());
    let time_ago = format_relative_time_ex(page.event.created_at, true, true);
    let card_click = move |_| {
        nav.push(Route::WikiDetail {
            npub: author_npub.clone(),
            identifier: identifier.clone(),
        });
    };
    rsx! {
        div {
            class: "p-4 hover:bg-accent/50 transition-colors cursor-pointer space-y-2",
            onclick: card_click,
            div { class: "flex items-baseline justify-between gap-2 flex-wrap",
                div { class: "flex items-baseline gap-2 min-w-0",
                    h3 { class: "nb-font-editorial font-bold text-base text-foreground truncate",
                        "{page.article.title}"
                    }
                    span { class: "text-xs font-mono text-muted-foreground shrink-0",
                        "/{page.article.identifier}"
                    }
                }
                span { class: "text-xs text-muted-foreground shrink-0", "{time_ago}" }
            }
            p { class: "text-sm text-muted-foreground line-clamp-2 leading-relaxed",
                if let Some(ref summary) = page.article.summary {
                    "{summary}"
                } else {
                    {get_content_preview(&page.event.content, 200)}
                }
            }
            div { class: "flex items-center justify-between gap-3 pt-1 text-xs text-muted-foreground",
                div { class: "flex items-center gap-1.5 min-w-0",
                    UserAvatar {
                        picture: author_picture,
                        name: author_name.clone(),
                        class: "w-4.5 h-4.5 rounded-full shrink-0".to_string(),
                        author_pubkey: Some(author_hex.clone()),
                    }
                    span { class: "truncate", "{author_name}" }
                    WotAuthorCue { author_pubkey: author_hex }
                }
                span { class: "shrink-0", "{page.forward_links.len()} links" }
            }
        }
    }
}

/// Skeleton loader matching `WikiCard` geometry.
#[component]
pub fn WikiCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 animate-pulse space-y-3",
            div { class: "flex items-center gap-2",
                div { class: "h-4 w-20 bg-muted rounded-full" }
                div { class: "h-4 w-12 bg-muted rounded-full" }
            }
            div { class: "h-5 bg-muted rounded w-3/4" }
            div { class: "space-y-1.5",
                div { class: "h-3.5 bg-muted rounded w-full" }
                div { class: "h-3.5 bg-muted rounded w-5/6" }
            }
            div { class: "flex items-center justify-between pt-2 border-t border-border/40",
                div { class: "flex items-center gap-2",
                    div { class: "w-6 h-6 bg-muted rounded-full" }
                    div { class: "h-3 bg-muted rounded w-24" }
                }
                div { class: "h-3 bg-muted rounded w-14" }
            }
        }
    }
}

/// Wiki page grid.
#[component]
pub fn WikiGrid(pages: Vec<CachedWikiPage>, #[props(default = false)] loading: bool) -> Element {
    rsx! {
        div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
            for page in pages.iter() {
                WikiCard { key: "{page.event.id.to_hex()}", page: page.clone() }
            }
            if loading {
                for i in 0..3 {
                    WikiCardSkeleton { key: "wsk-{i}" }
                }
            }
        }
    }
}

/// Wiki metadata card (for reader sidebar).
#[component]
pub fn WikiMetadataCard(
    metadata: WikiMetadata,
    #[props(default)] format_label: Option<String>,
    #[props(default)] seen_on: Vec<String>,
) -> Element {
    let time_ago = format_relative_time_ex(Timestamp::from(metadata.created_at), true, true);
    let (author_name, author_picture) = tracked_author_info(&metadata.author_pubkey);
    let author_npub = nostr::key::PublicKey::from_hex(&metadata.author_pubkey)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| metadata.author_pubkey.clone());

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 space-y-3",
            h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                "Page Info"
            }
            dl { class: "space-y-2.5 text-sm",
                div {
                    dt { class: "text-xs text-muted-foreground", "Topic slug" }
                    dd { class: "mt-0.5",
                        Link {
                            class: "font-mono text-xs text-foreground hover:text-primary hover:underline transition-colors break-all",
                            to: Route::WikiSlug {
                                slug: metadata.identifier.clone(),
                                prefer: None,
                            },
                            "{metadata.identifier}"
                        }
                    }
                }
                if let Some(ref fmt) = format_label {
                    div {
                        dt { class: "text-xs text-muted-foreground", "Format" }
                        dd { class: "mt-0.5",
                            span { class: "px-2 py-0.5 rounded-full text-xs font-medium bg-primary/10 text-primary",
                                "{fmt}"
                            }
                        }
                    }
                }
                div {
                    dt { class: "text-xs text-muted-foreground", "Author" }
                    dd { class: "mt-1",
                        Link {
                            class: "flex items-center gap-2 hover:text-primary transition-colors min-w-0",
                            to: Route::WikiSlug {
                                slug: author_npub,
                                prefer: None,
                            },
                            UserAvatar {
                                picture: author_picture,
                                name: author_name.clone(),
                                class: "w-5 h-5 rounded-full shrink-0".to_string(),
                                author_pubkey: Some(metadata.author_pubkey.clone()),
                            }
                            span { class: "text-xs font-medium truncate", "{author_name}" }
                        }
                    }
                }
                div {
                    dt { class: "text-xs text-muted-foreground", "Updated" }
                    dd { class: "text-xs text-foreground mt-0.5", "{time_ago}" }
                }
                if !seen_on.is_empty() {
                    div {
                        dt { class: "text-xs text-muted-foreground", "Seen on relays" }
                        dd { class: "mt-1 flex flex-wrap gap-1",
                            for relay in seen_on.iter().take(4) {
                                {
                                    let host = relay
                                        .trim_start_matches("wss://")
                                        .trim_start_matches("ws://")
                                        .trim_end_matches('/');
                                    rsx! {
                                        span {
                                            key: "rel-{relay}",
                                            class: "px-1.5 py-0.5 rounded-md text-[10px] font-mono bg-muted/70 text-muted-foreground truncate max-w-full",
                                            title: "{relay}",
                                            "{host}"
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

fn get_content_preview(content: &str, max_chars: usize) -> String {
    let plain = content_to_plain_text(content);
    if plain.chars().count() > max_chars {
        let truncated: String = plain.chars().take(max_chars).collect();
        format!("{}...", truncated.trim_end())
    } else {
        plain
    }
}
