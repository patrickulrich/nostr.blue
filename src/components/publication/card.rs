//! Publication Card Component (NKBIP-01 Kind 30040)
//!
//! Design-system aligned cards (`rounded-2xl bg-card border border-border/60 shadow-xs`) with:
//! - `SensitiveGuard` + `ResilientImage` (clean editorial book-spine fallback when no cover image)
//! - `BookOpenIcon` / `ListIcon` (replacing `FileVideoIcon`)
//! - `UserAvatar` + tracked profiles + `format_npub_short`
//! - `WotAuthorCue`, `NoteFollowReportBanner`, `ContentMenu`, and quick NKBIP-04 Bookshelf toggle.
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::icons::{BookOpenIcon, BookmarkIcon, ListIcon};
use crate::components::{
    NoteFollowReportBanner, ResilientImage, SensitiveGuard, UserAvatar, WotAuthorCue,
};
use crate::routes::Route;
use crate::stores::{directory_store, nostr_client, profiles};
use crate::stores::publication_store::{PublicationIndex, PublicationType};
use crate::utils::format::format_npub_short;
use crate::utils::nip36::get_content_warning;
use crate::utils::time::format_relative_time_ex;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

/// Publication card for grid feed display.
#[component]
pub fn PublicationCard(publication: PublicationIndex) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(publication.event.clone());
    let nav = use_navigator();
    let toast = consume_toast();
    let mut shelf_busy = use_signal(|| false);

    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let author_hex = publication.event.pubkey.to_hex();
    let author_profile = profiles::get_profile_tracked(&author_hex);
    if author_profile.is_none() {
        profiles::queue_profile_request(author_hex.clone());
    }
    let author_name = author_profile
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .or_else(|| publication.author.clone())
        .unwrap_or_else(|| format_npub_short(&author_hex));
    let author_picture = author_profile.as_ref().and_then(|p| p.picture.clone());
    let time_ago = format_relative_time_ex(publication.event.created_at, true, true);
    let content_warning = get_content_warning(&publication.event.tags);
    let section_count = publication.section_addresses.len();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let on_shelf = directory_store::is_publication_in_bookshelf(&publication.a_tag);

    let naddr = publication.naddr.clone();
    let card_click = move |_| {
        nav.push(Route::PublicationDetail {
            naddr: naddr.clone(),
        });
    };

    let pub_for_shelf = publication.clone();
    let toggle_shelf = move |evt: MouseEvent| {
        evt.stop_propagation();
        if !has_signer || *shelf_busy.peek() {
            return;
        }
        let p = pub_for_shelf.clone();
        shelf_busy.set(true);
        spawn(async move {
            match directory_store::toggle_publication_in_bookshelf(&p, false).await {
                Ok(added) => {
                    toast.success(
                        if added {
                            "Added to Bookshelf".to_string()
                        } else {
                            "Removed from Bookshelf".to_string()
                        },
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                }
                Err(e) => toast.error(
                    format!("Bookshelf update failed: {e}"),
                    ToastOptions::new().duration(Duration::from_secs(4)),
                ),
            }
            shelf_busy.set(false);
        });
    };

    let author_hex_menu = author_hex.clone();
    let naddr_menu = publication.naddr.clone();
    let event_id = publication.event.id.to_hex();
    let title_menu = publication.title.clone();

    rsx! {
        div {
            class: "group relative bg-card border border-border/60 rounded-2xl shadow-xs overflow-hidden hover:border-primary/40 hover:shadow-md transition-all cursor-pointer flex flex-col",
            onclick: card_click,

            div {
                class: "absolute top-2.5 right-2.5 z-20 flex items-center gap-1",
                onclick: move |e| e.stop_propagation(),
                if has_signer {
                    button {
                        r#type: "button",
                        disabled: *shelf_busy.read(),
                        title: if on_shelf { "Remove from Bookshelf" } else { "Add to Bookshelf" },
                        aria_label: if on_shelf { "Remove from Bookshelf" } else { "Add to Bookshelf" },
                        class: if on_shelf {
                            "p-1.5 rounded-full bg-background/85 backdrop-blur-xs text-primary border border-primary/30 shadow-xs hover:bg-background transition cursor-pointer"
                        } else {
                            "p-1.5 rounded-full bg-background/80 backdrop-blur-xs text-muted-foreground hover:text-foreground border border-border/60 shadow-xs transition cursor-pointer"
                        },
                        onclick: toggle_shelf,
                        BookmarkIcon { class: "w-3.5 h-3.5".to_string(), filled: on_shelf }
                    }
                }
                div { class: "rounded-full bg-background/80 backdrop-blur-xs",
                    ContentMenu {
                        content_type: ContentMenuType::Publication,
                        author_pubkey: author_hex_menu,
                        naddr: naddr_menu,
                        event_id: Some(event_id.clone()),
                        title: Some(title_menu),
                    }
                }
            }

            SensitiveGuard {
                reason: content_warning,
                if let Some(ref image) = publication.cover_image {
                    div { class: "aspect-[2/1] overflow-hidden bg-muted/50",
                        ResilientImage {
                            url: image.clone(),
                            alt: publication.title.clone(),
                            class: "w-full h-full object-cover group-hover:scale-[1.02] transition-transform duration-300".to_string(),
                            container_class: "w-full h-full".to_string(),
                            author_pubkey: Some(author_hex.clone()),
                            reserve_aspect: false,
                        }
                    }
                } else {
                    // Clean editorial book-spine cover fallback
                    div { class: "aspect-[2/1] relative overflow-hidden bg-gradient-to-br from-primary/14 via-card to-accent/20 border-b border-border/50 flex items-center justify-center px-5",
                        div { class: "absolute left-3 inset-y-0 w-1 bg-primary/25 rounded-full my-3" }
                        div { class: "flex flex-col items-center gap-2 text-center",
                            BookOpenIcon { class: "w-9 h-9 text-primary/65".to_string() }
                            span { class: "text-[11px] uppercase tracking-[0.14em] font-semibold text-muted-foreground",
                                "{publication.pub_type.as_str()}"
                            }
                        }
                    }
                }
            }

            div { class: "p-4 flex-1 flex flex-col gap-2.5",
                NoteFollowReportBanner { event_id: event_id.clone() }

                div { class: "flex items-center gap-1.5 flex-wrap",
                    if publication.pub_type != PublicationType::default() {
                        span { class: "px-2 py-0.5 text-[11px] font-medium rounded-full bg-primary/10 text-primary capitalize",
                            "{publication.pub_type.as_str()}"
                        }
                    }
                    if let Some(ref ver) = publication.version {
                        span { class: "px-2 py-0.5 text-[11px] font-mono rounded-full bg-muted/70 text-muted-foreground",
                            "v{ver}"
                        }
                    }
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-[11px] rounded-full bg-muted/60 text-muted-foreground",
                        ListIcon { class: "w-3 h-3".to_string() }
                        if section_count == 1 { "1 section" } else { "{section_count} sections" }
                    }
                }

                h3 { class: "nb-font-editorial text-base font-bold text-foreground group-hover:text-primary transition line-clamp-2 leading-snug",
                    "{publication.title}"
                }

                if let Some(ref summary) = publication.summary {
                    p { class: "text-xs sm:text-sm text-muted-foreground line-clamp-2 leading-relaxed",
                        "{summary}"
                    }
                }

                if !publication.topics.is_empty() {
                    div { class: "flex flex-wrap gap-1 pt-0.5",
                        for topic in publication.topics.iter().take(3) {
                            span {
                                key: "t-{topic}",
                                class: "px-2 py-0.5 text-[11px] rounded-full bg-muted/60 text-muted-foreground",
                                "#{topic}"
                            }
                        }
                    }
                }

                div { class: "mt-auto pt-3 border-t border-border/50 flex items-center justify-between gap-2 text-xs text-muted-foreground",
                    div { class: "flex items-center gap-2 min-w-0",
                        UserAvatar {
                            picture: author_picture,
                            name: author_name.clone(),
                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                            author_pubkey: Some(author_hex.clone()),
                        }
                        span { class: "font-medium text-foreground/90 truncate", "{author_name}" }
                        WotAuthorCue { author_pubkey: author_hex.clone() }
                    }
                    span { class: "shrink-0 text-[11px]", "{time_ago}" }
                }
            }
        }
    }
}

/// Compact publication card for list / bookshelf / embed views.
#[component]
pub fn PublicationCardCompact(publication: PublicationIndex) -> Element {
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(publication.event.clone());
    let nav = use_navigator();
    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let author_hex = publication.event.pubkey.to_hex();
    let author_profile = profiles::get_profile_tracked(&author_hex);
    if author_profile.is_none() {
        profiles::queue_profile_request(author_hex.clone());
    }
    let author_name = publication
        .author
        .clone()
        .or_else(|| author_profile.as_ref().and_then(profiles::display_name_or_name))
        .unwrap_or_else(|| format_npub_short(&author_hex));
    let naddr = publication.naddr.clone();
    let section_count = publication.section_addresses.len();
    let content_warning = get_content_warning(&publication.event.tags);
    let event_id = publication.event.id.to_hex();

    let card_click = move |_| {
        nav.push(Route::PublicationDetail {
            naddr: naddr.clone(),
        });
    };

    rsx! {
        div {
            class: "group flex items-start gap-3.5 p-3.5 bg-card border border-border/60 rounded-2xl shadow-xs hover:border-primary/40 transition cursor-pointer",
            onclick: card_click,
            SensitiveGuard {
                reason: content_warning,
                div { class: "shrink-0 w-16 h-20 rounded-xl overflow-hidden bg-muted/60 border border-border/50",
                    if let Some(ref image) = publication.cover_image {
                        ResilientImage {
                            url: image.clone(),
                            alt: publication.title.clone(),
                            class: "w-full h-full object-cover".to_string(),
                            container_class: "w-full h-full".to_string(),
                            author_pubkey: Some(author_hex.clone()),
                            reserve_aspect: false,
                        }
                    } else {
                        div { class: "w-full h-full bg-gradient-to-br from-primary/15 to-accent/20 flex items-center justify-center",
                            BookOpenIcon { class: "w-6 h-6 text-primary/70".to_string() }
                        }
                    }
                }
            }
            div { class: "flex-1 min-w-0 space-y-1",
                NoteFollowReportBanner { event_id: event_id.clone() }
                div { class: "flex items-center gap-2",
                    h4 { class: "nb-font-editorial font-bold text-sm sm:text-base text-foreground group-hover:text-primary transition line-clamp-1 flex-1",
                        "{publication.title}"
                    }
                    span { class: "px-2 py-0.5 text-[10px] font-medium rounded-full bg-primary/10 text-primary capitalize shrink-0",
                        "{publication.pub_type.as_str()}"
                    }
                }
                div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                    span { class: "truncate", "by {author_name}" }
                    WotAuthorCue { author_pubkey: author_hex.clone() }
                }
                if let Some(ref summary) = publication.summary {
                    p { class: "text-xs text-muted-foreground line-clamp-1", "{summary}" }
                }
                div { class: "flex items-center gap-2 text-[11px] text-muted-foreground pt-0.5",
                    span { class: "inline-flex items-center gap-1",
                        ListIcon { class: "w-3 h-3".to_string() }
                        if section_count == 1 { "1 section" } else { "{section_count} sections" }
                    }
                }
            }
            div {
                class: "shrink-0",
                onclick: move |e| e.stop_propagation(),
                ContentMenu {
                    content_type: ContentMenuType::Publication,
                    author_pubkey: author_hex,
                    naddr: publication.naddr.clone(),
                    event_id: Some(event_id),
                    title: Some(publication.title.clone()),
                }
            }
        }
    }
}

/// Skeleton loader for publication card.
#[component]
pub fn PublicationCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card border border-border/60 rounded-2xl overflow-hidden animate-pulse",
            div { class: "aspect-[2/1] bg-muted" }
            div { class: "p-4 space-y-3",
                div { class: "h-4 bg-muted rounded-full w-20" }
                div { class: "h-5 bg-muted rounded w-3/4" }
                div { class: "h-3.5 bg-muted rounded w-full" }
                div { class: "h-3.5 bg-muted rounded w-2/3" }
                div { class: "flex items-center gap-2 pt-2",
                    div { class: "w-6 h-6 bg-muted rounded-full" }
                    div { class: "h-3 bg-muted rounded w-24" }
                }
            }
        }
    }
}

/// Publication feed grid.
#[component]
pub fn PublicationGrid(
    publications: Vec<PublicationIndex>,
    #[props(default = false)] loading: bool,
) -> Element {
    rsx! {
        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
            for publication in publications.iter() {
                PublicationCard {
                    key: "{publication.a_tag}",
                    publication: publication.clone(),
                }
            }
            if loading {
                for i in 0..3 {
                    PublicationCardSkeleton { key: "pub-skel-{i}" }
                }
            }
        }
    }
}
