//! NIP-51 named-list viewer (kinds 30000–30004).
//!
//! Playlist-shaped bookmark sets (kind 30003 with `t: playlist` + `a`-tags to
//! kind 36787 tracks) render through the shared playlist body with playback;
//! place guides render through `GuideBody`; general bookmark sets & curation
//! lists hydrate `e` and `a` entries into rich native cards with optional
//! NIP-44 private-member tabs for the owner.
use super::ViewerShell;
use crate::components::icons::{AlertTriangleIcon, BookmarkIcon, GlobeIcon, LockIcon};
use crate::components::{BookmarkItemCard, NoteCardSkeleton};
use crate::hooks::{use_author_metadata, use_stale_guard, use_viewer_event, ViewerEventRef};
use crate::routes::Route;
use crate::stores::{auth_store, bookmarks};
use crate::utils::event::tag_value;
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::{Event, Kind};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetVisibilityTab {
    Public,
    Private,
}

#[component]
pub fn BookmarkSetViewer(naddr: String) -> Element {
    let list_res = use_viewer_event(Some(ViewerEventRef::Naddr(naddr.clone())), None);
    let ev_opt = list_res.event.read().clone();
    let author_hex = ev_opt
        .as_ref()
        .map(|ev| ev.pubkey.to_hex())
        .unwrap_or_default();
    let author_meta = use_author_metadata(author_hex.clone());
    let author_name = author_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| {
            if author_hex.is_empty() {
                "Unknown".to_string()
            } else {
                truncate_pubkey(&author_hex)
            }
        });
    let header_title = ev_opt
        .as_ref()
        .and_then(|ev| tag_value(ev, "title").or_else(|| tag_value(ev, "name")))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Collection".to_string());

    let content = ev_opt.map(|ev| {
        #[cfg(feature = "places")]
        if matches!(ev.kind.as_u16(), 30003 | 30004)
            && ev.tags.iter().any(|t| {
                t.as_slice().first().map(String::as_str) == Some("t")
                    && t.content() == Some("place-guide")
            })
        {
            return rsx! {
                crate::routes::events_places_split::GuideBodyLazy {
                    key: "{ev.id}",
                    naddr: naddr.clone(),
                    event: Some(Box::new(ev)),
                }
            };
        }
        // Playlist-shaped bookmark sets render (and play) like any playlist.
        let looks_like_playlist = ev.kind.as_u16() == 34139
            || (ev.kind.as_u16() == 30003
                && ev.tags.iter().any(|t| {
                    t.as_slice().first().map(String::as_str) == Some("t")
                        && t.content().is_some_and(|v| v.eq_ignore_ascii_case("playlist"))
                })
                && ev.tags.iter().any(|t| {
                    t.as_slice().first().map(String::as_str) == Some("a")
                        && t.content().is_some_and(|v| v.starts_with("36787:"))
                }));
        if looks_like_playlist {
            return rsx! {
                crate::routes::audio_split::PlaylistBodyLazy { event: Box::new(ev) }
            };
        }

        rsx! {
            for ev in std::iter::once(ev) {
                HydratedBookmarkSetBody {
                    key: "{ev.id}",
                    event: ev,
                    author_name: author_name.clone(),
                }
            }
        }
    });

    rsx! {
        ViewerShell {
            back_to: Route::Bookmarks {},
            back_label: "Bookmarks".to_string(),
            title: header_title,
            what: "collection".to_string(),
            not_found_picture: String::new(),
            on_retry: Some(list_res.refresh),
            loading: list_res.loading,
            error: list_res.error,
            content,
        }
    }
}

#[component]
fn HydratedBookmarkSetBody(event: Event, author_name: String) -> Element {
    let toast = consume_toast();
    let mut tab = use_signal(|| SetVisibilityTab::Public);
    let mut public_items = use_signal(Vec::<(String, Event)>::new);
    let mut private_items = use_signal(Vec::<(String, Event)>::new);
    let mut missing_count = use_signal(|| 0usize);
    let mut hydrating = use_signal(|| true);
    let hydrate_guard = use_stale_guard();

    let is_owner = auth_store::get_pubkey()
        .and_then(|pk| crate::utils::nips::nip19::normalize_pubkey(&pk).ok())
        .is_some_and(|me| me.eq_ignore_ascii_case(&event.pubkey.to_hex()));
    let is_bookmark_set = event.kind == Kind::BookmarkSet;
    let d_tag = event.tags.identifier().unwrap_or_default().to_string();

    let kind_name = crate::utils::list_kinds::get_list_type_name(event.kind.as_u16());
    let title = tag_value(&event, "title")
        .or_else(|| tag_value(&event, "name"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            if !d_tag.is_empty() {
                d_tag.clone()
            } else {
                "Untitled Collection".to_string()
            }
        });
    let description = tag_value(&event, "description").filter(|s| !s.trim().is_empty());
    let cover_image = tag_value(&event, "image").filter(|u| is_valid_http_url(u));
    let has_private_content = !event.content.trim().is_empty();

    let public_refs: Vec<String> = event
        .tags
        .iter()
        .filter(|t| matches!(t.kind(), "e" | "a"))
        .filter_map(|t| t.content().map(str::to_string))
        .collect();
    let profile_rows: Vec<String> = event
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| t.content().map(str::to_string))
        .collect();
    let relay_rows: Vec<String> = event
        .tags
        .iter()
        .filter(|t| t.kind() == "relay")
        .filter_map(|t| t.content().map(str::to_string))
        .collect();

    // Hydrate `e` and `a` references (and owner's encrypted private tags) in batches.
    let ev_for_effect = event.clone();
    let pub_refs_for_effect = public_refs.clone();
    use_effect(move || {
        let stamp = hydrate_guard.bump();
        let ev = ev_for_effect.clone();
        let pub_refs = pub_refs_for_effect.clone();
        hydrating.set(true);
        spawn(async move {
            let mut priv_refs: Vec<String> = Vec::new();
            if is_owner && !ev.content.trim().is_empty()
                && let Ok(tags) = crate::utils::list_encryption::decrypt_private_tags(&ev).await
            {
                priv_refs = tags
                    .iter()
                    .filter(|t| matches!(t.kind(), "e" | "a"))
                    .filter_map(|t| t.content().map(str::to_string))
                    .collect();
            }
            let (pub_res, priv_res) = futures::future::join(
                bookmarks::fetch_events_for_references(&pub_refs),
                bookmarks::fetch_events_for_references(&priv_refs),
            )
            .await;
            if hydrate_guard.is_stale(stamp) {
                return;
            }
            let mut miss = 0usize;
            if let Ok((resolved, missing)) = pub_res {
                miss += missing.len();
                public_items.set(resolved);
            }
            if let Ok((resolved, missing)) = priv_res {
                miss += missing.len();
                private_items.set(resolved);
            }
            missing_count.set(miss);
            hydrating.set(false);
        });
    });

    let d_tag_for_remove = d_tag.clone();
    let handle_remove = use_callback(move |reference: String| {
        let d = d_tag_for_remove.clone();
        let toast_api = toast;
        spawn(async move {
            match bookmarks::remove_ref_from_bookmark_set(&d, &reference).await {
                Ok(()) => {
                    let mut p = public_items.peek().clone();
                    p.retain(|(r, _)| r != &reference);
                    public_items.set(p);
                    let mut pr = private_items.peek().clone();
                    pr.retain(|(r, _)| r != &reference);
                    private_items.set(pr);
                    toast_api.success(
                        "Removed from collection".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                }
                Err(e) => {
                    toast_api.error(
                        "Failed to remove item".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3)),
                    );
                }
            }
        });
    });

    let cur_tab = *tab.read();
    let active_items = match cur_tab {
        SetVisibilityTab::Public => public_items.read().clone(),
        SetVisibilityTab::Private => private_items.read().clone(),
    };
    let pub_count = public_items.read().len();
    let priv_count = private_items.read().len();

    rsx! {
        div { class: "space-y-4 pb-mobile-shell sm:pb-safe-player",
            // Collection header card
            div { class: "p-4",
                div { class: "rounded-2xl bg-card border border-border/60 overflow-hidden shadow-xs",
                    if let Some(ref img) = cover_image {
                        div { class: "h-36 w-full bg-muted overflow-hidden",
                            img {
                                src: "{img}",
                                alt: "{title}",
                                class: "w-full h-full object-cover",
                            }
                        }
                    }
                    div { class: "p-5 space-y-2.5",
                        div { class: "flex items-center gap-2 text-xs font-medium text-muted-foreground uppercase tracking-wide",
                            BookmarkIcon { class: "w-3.5 h-3.5 text-blue-500".to_string() }
                            "{kind_name}"
                        }
                        h1 { class: "text-xl font-bold text-foreground", "{title}" }
                        if let Some(desc) = description {
                            p { class: "text-sm text-muted-foreground", "{desc}" }
                        }
                        div { class: "flex items-center flex-wrap gap-2 pt-1 text-xs text-muted-foreground",
                            Link {
                                to: Route::AddressViewer {
                                    address: profile_route_id(&event.pubkey.to_hex()),
                                },
                                class: "font-medium text-foreground hover:text-blue-500 transition",
                                "by {author_name}"
                            }
                            span { "·" }
                            span { "{public_refs.len()} public" }
                            if has_private_content {
                                span { "·" }
                                span { class: "inline-flex items-center gap-1 text-amber-600 dark:text-amber-400",
                                    LockIcon { class: "w-3 h-3".to_string() }
                                    if is_owner {
                                        "{priv_count} private"
                                    } else {
                                        "Includes private entries"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if is_owner && has_private_content {
                div { class: "px-4",
                    div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                        button {
                            r#type: "button",
                            class: if cur_tab == SetVisibilityTab::Public {
                                "px-3.5 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer inline-flex items-center gap-1.5"
                            } else {
                                "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer inline-flex items-center gap-1.5"
                            },
                            onclick: move |_| tab.set(SetVisibilityTab::Public),
                            GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                            "Public ({pub_count})"
                        }
                        button {
                            r#type: "button",
                            class: if cur_tab == SetVisibilityTab::Private {
                                "px-3.5 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer inline-flex items-center gap-1.5"
                            } else {
                                "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer inline-flex items-center gap-1.5"
                            },
                            onclick: move |_| tab.set(SetVisibilityTab::Private),
                            LockIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                            "Private ({priv_count})"
                        }
                    }
                }
            }

            if *missing_count.read() > 0 {
                div { class: "mx-4 px-3.5 py-2 rounded-xl bg-amber-500/10 border border-amber-500/20 flex items-center gap-2 text-xs text-muted-foreground",
                    AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                    "{missing_count.read()} referenced item(s) could not be found on relays."
                }
            }

            if *hydrating.read() {
                div { class: "divide-y divide-border/70",
                    for i in 0..3 {
                        NoteCardSkeleton { key: "set-skel-{i}" }
                    }
                }
            } else if !active_items.is_empty() {
                div {
                    for (reference, ev) in active_items {
                        BookmarkItemCard {
                            key: "{reference}",
                            event: ev,
                            reference,
                            is_private: cur_tab == SetVisibilityTab::Private,
                            show_controls: is_owner && is_bookmark_set,
                            on_remove: (is_owner && is_bookmark_set).then_some(handle_remove),
                        }
                    }
                }
            } else if profile_rows.is_empty() && relay_rows.is_empty() {
                div { class: "flex flex-col items-center justify-center py-14 px-6 text-center space-y-2.5",
                    div { class: "w-12 h-12 rounded-full nb-orb-surface flex items-center justify-center text-muted-foreground",
                        BookmarkIcon { class: "w-6 h-6".to_string() }
                    }
                    p { class: "text-sm text-muted-foreground",
                        if cur_tab == SetVisibilityTab::Private {
                            "No private items in this collection."
                        } else {
                            "No public items in this collection yet."
                        }
                    }
                }
            }

            if cur_tab == SetVisibilityTab::Public && (!profile_rows.is_empty() || !relay_rows.is_empty()) {
                div { class: "px-4 space-y-2",
                    for pk in profile_rows.iter() {
                        Link {
                            key: "p:{pk}",
                            to: Route::AddressViewer {
                                address: profile_route_id(pk),
                            },
                            class: "flex items-center justify-between gap-3 p-3 rounded-xl border border-border/60 bg-card hover:border-blue-500/40 transition",
                            span { class: "text-xs px-2 py-0.5 bg-muted rounded-full text-muted-foreground shrink-0",
                                "Profile"
                            }
                            span { class: "text-xs text-foreground truncate font-mono flex-1",
                                "{truncate_pubkey(pk)}"
                            }
                        }
                    }
                    for url in relay_rows.iter() {
                        div {
                            key: "relay:{url}",
                            class: "flex items-center gap-3 p-3 rounded-xl border border-border/60 bg-card",
                            span { class: "text-xs px-2 py-0.5 bg-muted rounded-full text-muted-foreground shrink-0",
                                "Relay"
                            }
                            span { class: "text-xs text-muted-foreground truncate font-mono", "{url}" }
                        }
                    }
                }
            }
        }
    }
}
