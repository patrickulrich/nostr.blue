//! Wiki Author Viewer — `/wiki/<npub>`
use crate::components::icons::{ArrowLeftIcon, BookOpenIcon, UserIcon};
use crate::components::{
    Nip05Badge, ProfileTrustBadge, ProfileTrustSheet, UserAvatar, WikiCardSkeleton, WikiGrid,
};
use crate::hooks::{use_nostr_resource_public_for, NostrResourceState};
use crate::routes::Route;
use crate::stores::{auth_store, profiles, wiki_store};
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip19::parse_pubkey;
use crate::utils::nips::nip19_urls::profile_route_id;
use dioxus::prelude::*;

/// All wiki pages published by one author (`/wiki/<npub>`).
#[component]
pub fn WikiAuthorViewer(pubkey: String) -> Element {
    let mut show_trust_sheet = use_signal(|| false);
    let trust_ore_stats = use_signal(|| None);

    let pages = use_nostr_resource_public_for(&pubkey, |pubkey: String| async move {
        match parse_pubkey(&pubkey) {
            Some(author) => wiki_store::fetch_wiki_pages_by_author(&author.to_hex(), 100).await,
            None => Err("Invalid npub".to_string()),
        }
    });
    let pages_state = pages.state();
    let article_count = match &*pages_state.read() {
        NostrResourceState::Loaded(pages) => pages.len(),
        _ => 0,
    };

    let pubkey_hex = parse_pubkey(&pubkey).map(|author| author.to_hex());
    let pubkey_hex_for_queue = pubkey_hex.clone();
    use_effect(use_reactive(&pubkey_hex_for_queue, move |pk_opt| {
        if let Some(pk) = pk_opt
            && profiles::get_cached_profile(&pk).is_none()
        {
            profiles::queue_profile_request(pk);
        }
    }));

    let author_profile = pubkey_hex
        .as_deref()
        .and_then(profiles::get_profile_tracked);
    let author_name = author_profile
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| {
            pubkey_hex
                .as_deref()
                .map(format_npub_short)
                .unwrap_or_else(|| format_npub_short(&pubkey))
        });
    let author_picture = author_profile.as_ref().and_then(|p| p.picture.clone());
    let author_nip05 = author_profile
        .as_ref()
        .and_then(|p| p.nip05.clone())
        .filter(|s| !s.trim().is_empty());
    let profile_address = profile_route_id(&pubkey);
    let is_own = pubkey_hex.as_deref().is_some_and(|pk| {
        auth_store::get_pubkey()
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(pk))
    });

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            // 52px frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-2",
                    Link {
                        to: Route::WikiHome {},
                        aria_label: "Back to Wiki",
                        class: "p-2 -ml-1 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    h1 { class: "nb-font-editorial text-base sm:text-lg font-bold tracking-tight text-foreground truncate flex-1",
                        "Wiki by {author_name}"
                    }
                    Link {
                        to: Route::AddressViewer { address: profile_address.clone() },
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/60 text-foreground hover:bg-accent transition shrink-0",
                        UserIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Profile" }
                    }
                }
            }

            div { class: "max-w-7xl mx-auto px-3 sm:px-4 py-6 space-y-6",
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-5 flex items-center gap-4 flex-wrap",
                    Link {
                        to: Route::AddressViewer { address: profile_address.clone() },
                        class: "shrink-0",
                        UserAvatar {
                            picture: author_picture,
                            name: author_name.clone(),
                            class: "w-14 h-14 rounded-full".to_string(),
                            author_pubkey: pubkey_hex.clone(),
                        }
                    }
                    div { class: "flex-1 min-w-0 space-y-1",
                        div { class: "flex items-center gap-2 flex-wrap",
                            h2 { class: "nb-font-editorial text-xl font-bold text-foreground truncate",
                                "{author_name}"
                            }
                            if let (Some(pk), Some(nip05)) = (&pubkey_hex, &author_nip05) {
                                Nip05Badge {
                                    pubkey: pk.clone(),
                                    nip05: nip05.clone(),
                                    show_address: false,
                                }
                            }
                            if let Some(ref pk) = pubkey_hex {
                                ProfileTrustBadge {
                                    pubkey_hex: pk.clone(),
                                    is_own_profile: is_own,
                                    on_open_sheet: move |_| show_trust_sheet.set(true),
                                }
                            }
                        }
                        div { class: "flex items-center gap-4 text-xs text-muted-foreground",
                            span { class: "inline-flex items-center gap-1.5",
                                BookOpenIcon { class: "w-3.5 h-3.5".to_string() }
                                "{article_count} wiki articles"
                            }
                        }
                    }
                }

                match &*pages_state.read() {
                    NostrResourceState::Initializing | NostrResourceState::Loading => rsx! {
                        div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
                            for i in 0..6 {
                                WikiCardSkeleton { key: "wauth-sk-{i}" }
                            }
                        }
                    },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "rounded-2xl p-4 bg-destructive/10 border border-destructive/30 text-sm text-destructive",
                            "Error loading articles: {e}"
                        }
                    },
                    NostrResourceState::Loaded(pages) if pages.is_empty() => rsx! {
                        div { class: "text-center py-14 px-4 space-y-3",
                            div { class: "nb-orb-surface w-14 h-14 mx-auto rounded-2xl flex items-center justify-center text-muted-foreground",
                                BookOpenIcon { class: "w-7 h-7".to_string() }
                            }
                            h3 { class: "text-base font-semibold text-foreground", "No Wiki Articles Yet" }
                            p { class: "text-sm text-muted-foreground",
                                "{author_name} hasn't published any NIP-54 wiki pages yet."
                            }
                        }
                    },
                    NostrResourceState::Loaded(pages) => rsx! {
                        WikiGrid { pages: pages.clone(), loading: false }
                    },
                    _ => rsx! {},
                }
            }

            if *show_trust_sheet.read()
                && let Some(ref pk) = pubkey_hex
            {
                ProfileTrustSheet {
                    open: show_trust_sheet,
                    pubkey_hex: pk.clone(),
                    display_name: author_name.clone(),
                    ore_stats: trust_ore_stats,
                }
            }
        }
    }
}
