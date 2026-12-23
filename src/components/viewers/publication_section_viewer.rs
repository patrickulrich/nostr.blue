//! Standalone viewer for NKBIP-01 Publication Section events (`kind 30041`).
//!
//! Features:
//! - 52px frosted sticky header with `Aa` (`ArticleDisplayModal`), Refresh, Share
//! - Reverse `#a` lookup (`fetch_containing_publications`) displaying clickable
//!   **"Containing Publications"** chips linking directly to parent `kind 30040` books
//! - Unified `AsciiDocContent` renderer (AsciiDoc default, wikilinks + `book::` + citations)
//! - Non-blocking NKBIP-02 **"Related via Embeddings"** panel (`RelatedEmbeddingsPanel`,
//!   hidden automatically when 0 embeddings exist)
//! - Author trust header (`UserAvatar`, `Nip05Badge`, `ProfileTrustBadge`/`Sheet`, `WotAuthorCue`,
//!   `NoteFollowReportBanner`, `ContentMenu`).
use crate::components::content_menu::{ContentMenu, ContentMenuType};
use crate::components::icons::{
    ArrowLeftIcon, BookOpenIcon, RefreshIcon, ShareIcon, SpinnerIcon,
};
use crate::components::viewers::article_viewer::display_modal::{
    article_measure_class, article_prose_classes, article_prose_style, article_surface_class,
    ArticleDisplayModal,
};
use crate::components::{
    AsciiDocContent, Nip05Badge, NoteFollowReportBanner, ProfileTrustBadge, ProfileTrustSheet,
    RelatedEmbeddingsPanel, ShareModal, ShareTarget, UserAvatar, WotAuthorCue,
};
use crate::hooks::{use_stale_guard, use_viewer_event, ViewerEventRef};
use crate::routes::Route;
use crate::stores::publication_store::{self, PublicationIndex};
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
use crate::stores::{auth_store, profiles};
use crate::utils::format::format_npub_short;
use crate::utils::time::format_relative_time_ex;
use dioxus::prelude::*;
use nostr::nips::nip19::ToBech32;

#[component]
pub fn PublicationSectionViewer(naddr: String) -> Element {
    let nav = use_navigator();
    let mut show_share = use_signal(|| false);
    let mut show_display = use_signal(|| false);
    let mut show_trust = use_signal(|| false);
    let trust_ore = use_signal(|| None);
    let mut containing = use_signal(Vec::<PublicationIndex>::new);
    let parents_guard = use_stale_guard();

    let viewer = use_viewer_event(Some(ViewerEventRef::Naddr(naddr.clone())), None);
    let event_opt = viewer.event.read().clone();
    let is_loading = *viewer.loading.read();
    let error_msg = viewer.error.read().clone();

    let section_a_tag = event_opt.as_ref().and_then(|ev| {
        ev.tags
            .identifier()
            .map(|d| format!("{}:{}:{}", ev.kind.as_u16(), ev.pubkey.to_hex(), d))
    });

    // Reverse `#a` lookup for parent `kind 30040` Containing Publications.
    use_effect(use_reactive(&section_a_tag, move |coord_opt| {
        let Some(coord) = coord_opt else {
            containing.set(Vec::new());
            return;
        };
        let token = parents_guard.bump();
        spawn(async move {
            if let Ok(parents) =
                publication_store::fetch_containing_publications(&coord, 10).await
                && !parents_guard.is_stale(token)
            {
                containing.set(parents);
            }
        });
    }));

    let title = event_opt
        .as_ref()
        .and_then(|ev| {
            ev.tags
                .iter()
                .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("title"))
                .and_then(|t| t.as_slice().get(1).cloned())
                .filter(|s| !s.trim().is_empty())
        })
        .or_else(|| {
            event_opt
                .as_ref()
                .and_then(|ev| ev.tags.identifier())
        })
        .unwrap_or_else(|| "Publication Section".to_string());

    let author_hex = event_opt.as_ref().map(|ev| ev.pubkey.to_hex());
    if let Some(ref pk) = author_hex
        && profiles::get_profile_tracked(pk).is_none()
    {
        profiles::queue_profile_request(pk.clone());
    }
    let author_profile = author_hex.as_deref().and_then(profiles::get_profile_tracked);
    let author_name = author_profile
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .or_else(|| author_hex.as_deref().map(format_npub_short))
        .unwrap_or_default();
    let author_picture = author_profile.as_ref().and_then(|p| p.picture.clone());
    let author_nip05 = author_profile.as_ref().and_then(|p| p.nip05.clone());
    let author_npub = event_opt.as_ref().and_then(|ev| ev.pubkey.to_bech32().ok());
    let is_own = author_hex
        .as_deref()
        .is_some_and(|pk| auth_store::get_pubkey().as_deref() == Some(pk));

    let reader_prefs = SETTINGS.resolve().articles().cloned();
    let surface_cls = article_surface_class(&reader_prefs);
    let measure_cls = article_measure_class(&reader_prefs);
    let prose_cls = article_prose_classes(&reader_prefs);
    let prose_style = article_prose_style(&reader_prefs);
    let parents_list = containing.read().clone();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player {surface_cls}",
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        button {
                            r#type: "button",
                            class: "p-2 -ms-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer",
                            aria_label: "Back to Publications",
                            onclick: move |_| {
                                nav.push(Route::PublicationsHome {});
                            },
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        BookOpenIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        h1 { class: "nb-font-editorial text-sm sm:text-base font-bold truncate",
                            "{title}"
                        }
                    }
                    div { class: "flex items-center gap-1 shrink-0",
                        button {
                            r#type: "button",
                            title: "Reading display settings",
                            class: "px-2.5 py-1.5 rounded-full text-xs font-serif font-bold text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| show_display.set(true),
                            "Aa"
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            aria_label: "Refresh section",
                            title: "Refresh",
                            onclick: move |_| viewer.refresh.call(()),
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            aria_label: "Share section",
                            title: "Share",
                            onclick: move |_| show_share.set(true),
                            ShareIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }

            div { class: "max-w-4xl mx-auto px-4 py-6",
                if is_loading && event_opt.is_none() {
                    div { class: "py-20 flex flex-col items-center justify-center gap-3 text-muted-foreground",
                        SpinnerIcon { class: "w-6 h-6 animate-spin text-primary".to_string() }
                        p { class: "text-sm", "Loading publication section…" }
                    }
                } else if let Some(ref ev) = event_opt {
                    div { class: "mx-auto {measure_cls} space-y-6",
                        // Containing Publications reverse `#a` strip
                        if !parents_list.is_empty() {
                            div { class: "rounded-2xl bg-primary/6 border border-primary/20 p-3.5 space-y-2",
                                p { class: "text-[11px] font-semibold uppercase tracking-wider text-primary",
                                    "Part of Publication"
                                }
                                div { class: "flex flex-wrap gap-2",
                                    for parent in parents_list.iter() {
                                        Link {
                                            key: "{parent.a_tag}",
                                            to: Route::PublicationDetail { naddr: parent.naddr.clone() },
                                            class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-background border border-border/70 hover:border-primary/50 text-xs font-medium text-foreground transition",
                                            BookOpenIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                            span { "{parent.title}" }
                                        }
                                    }
                                }
                            }
                        }

                        NoteFollowReportBanner { event_id: ev.id.to_hex() }

                        div { class: "space-y-3 border-b border-border/70 pb-5",
                            div { class: "flex items-center gap-2 text-xs text-muted-foreground flex-wrap",
                                span { class: "px-2 py-0.5 rounded-full bg-primary/10 text-primary font-medium",
                                    "NKBIP-01 · Section 30041"
                                }
                                span { "·" }
                                span { "{format_relative_time_ex(ev.created_at, true, true)}" }
                            }
                            h2 { class: "nb-font-editorial text-2xl sm:text-3xl font-bold tracking-tight text-foreground leading-tight",
                                "{title}"
                            }
                            if let Some(ref pk) = author_hex {
                                div { class: "flex items-center justify-between gap-2 pt-1",
                                    div { class: "flex items-center gap-2.5 flex-wrap min-w-0",
                                        Link {
                                            to: Route::Profile {
                                                pubkey: crate::utils::nips::nip19_urls::profile_route_id(pk),
                                            },
                                            class: "inline-flex items-center gap-2 hover:opacity-85 transition",
                                            UserAvatar {
                                                author_pubkey: Some(pk.clone()),
                                                name: author_name.clone(),
                                                picture: author_picture.clone(),
                                                class: "w-8 h-8 rounded-full".to_string(),
                                            }
                                            span { class: "text-sm font-medium text-foreground truncate", "{author_name}" }
                                        }
                                        if let Some(ref nip05) = author_nip05 {
                                            Nip05Badge {
                                                pubkey: pk.clone(),
                                                nip05: nip05.clone(),
                                                show_address: false,
                                            }
                                        }
                                        WotAuthorCue { author_pubkey: pk.clone() }
                                        ProfileTrustBadge {
                                            pubkey_hex: pk.clone(),
                                            is_own_profile: is_own,
                                            on_open_sheet: move |_| show_trust.set(true),
                                        }
                                    }
                                    ContentMenu {
                                        content_type: ContentMenuType::Publication,
                                        author_pubkey: pk.clone(),
                                        naddr: naddr.clone(),
                                        event_id: Some(ev.id.to_hex()),
                                        title: Some(title.clone()),
                                    }
                                }
                            }
                        }

                        AsciiDocContent {
                            content: ev.content.clone(),
                            event_kind: Some(30041),
                            mime_type: ev.tags.iter().find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("m")).and_then(|t| t.as_slice().get(1).cloned()),
                            created_at: Some(ev.created_at.as_secs()),
                            title: Some(title.clone()),
                            enable_wikilinks: true,
                            enable_book_links: true,
                            enable_citations: true,
                            prose_class: Some(prose_cls),
                            prose_style: Some(prose_style),
                            author_npub,
                        }

                        // NKBIP-02 Related via Embeddings (auto-hidden if 0 embeddings)
                        RelatedEmbeddingsPanel { source_event_id: ev.id.to_hex() }
                    }
                } else {
                    div { class: "py-16 text-center space-y-3",
                        BookOpenIcon { class: "w-12 h-12 mx-auto text-muted-foreground/60".to_string() }
                        h2 { class: "text-lg font-semibold", "Section Not Found" }
                        if let Some(err) = error_msg {
                            p { class: "text-sm text-muted-foreground max-w-md mx-auto", "{err}" }
                        } else {
                            p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                                "Could not locate this kind 30041 publication section on connected or knowledge-base relays."
                            }
                        }
                    }
                }
            }

            if *show_display.read() {
                ArticleDisplayModal {
                    on_close: move |_| show_display.set(false),
                }
            }

            if *show_share.read()
                && let Some(ref ev) = event_opt
            {
                ShareModal {
                    target: ShareTarget::event(ev, None),
                    on_close: move |_| show_share.set(false),
                }
            }

            if let Some(pk) = author_hex {
                ProfileTrustSheet {
                    open: show_trust,
                    pubkey_hex: pk,
                    display_name: author_name,
                    ore_stats: trust_ore,
                }
            }
        }
    }
}
