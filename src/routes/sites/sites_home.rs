//! `/sites` — First-class NIP-5A Static Websites & NIP-5D Interactive Napplets Hub.

use dioxus::prelude::*;
use nostrblue_protocol::nsite::{parse_address_param, NsiteManifest};

#[cfg(feature = "code_hosting")]
use crate::components::icons::CodeBracketIcon;
use crate::components::icons::{
    GlobeIcon, PinIcon, PlayIcon, PlusIcon, RefreshIcon, SearchIcon, SparklesIcon, SpinnerIcon,
};
use crate::components::nsite_card::{NsiteCard, NsiteIconOrb};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::nsite::{
    discover_sites, fetch_author_sites, get_site_cache_status, SiteCacheStatus, DISCOVERED_SITES,
    NSITE_PREFS, SITES_LOADING,
};
use crate::stores::{auth_store, nostr_client};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SitesTab {
    Explore,
    Pinned,
    OfflineCached,
    MySites,
}

#[component]
pub fn SitesHome() -> Element {
    let navigator = navigator();
    let (is_authenticated, user_pubkey) = {
        let auth = auth_store::AUTH_STATE.read();
        (auth.is_authenticated, auth.pubkey.clone())
    };
    let session_gen_snapshot = auth_store::session_generation();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();

    let mut active_tab = use_signal(|| SitesTab::Explore);
    let mut search_query = use_signal(String::new);
    let mut quick_address = use_signal(String::new);
    let mut quick_error = use_signal(|| None::<String>);
    let mut my_sites = use_signal(Vec::<NsiteManifest>::new);
    let mut my_sites_loading = use_signal(|| false);
    let mut loaded_my_sites_pubkey = use_signal(|| None::<String>);
    let reload_trigger = use_stale_guard();
    let my_sites_guard = use_stale_guard();

    // Load discovered sites on mount / refresh.
    let reload_stamp = reload_trigger.track();
    use_effect(use_reactive(
        (&client_initialized, &reload_stamp),
        move |(ready, _tick)| {
            if !ready {
                return;
            }
            spawn(async move {
                let _ = discover_sites(60).await;
            });
        },
    ));

    // Reactively load or clear `my_sites` whenever auth account, session generation,
    // client readiness, or manual refresh changes so logout / account switch never
    // retains stale sites from a prior account.
    use_effect(use_reactive(
        (&client_initialized, &reload_stamp, &user_pubkey, &session_gen_snapshot),
        move |(ready, _tick, active_pk, _session_snapshot)| {
            let stamp = my_sites_guard.bump();
            let session_gen = auth_store::session_generation();
            let Some(pk) = active_pk else {
                my_sites.set(Vec::new());
                my_sites_loading.set(false);
                loaded_my_sites_pubkey.set(None);
                return;
            };
            if loaded_my_sites_pubkey.peek().as_deref() != Some(pk.as_str()) {
                my_sites.set(Vec::new());
                loaded_my_sites_pubkey.set(None);
            }
            if !ready {
                my_sites_loading.set(false);
                return;
            }
            my_sites_loading.set(true);
            spawn(async move {
                let result = fetch_author_sites(&pk).await;
                if my_sites_guard.is_stale(stamp) || !auth_store::session_current(session_gen) {
                    return;
                }
                if let Ok(list) = result {
                    my_sites.set(list);
                    loaded_my_sites_pubkey.set(Some(pk));
                }
                my_sites_loading.set(false);
            });
        },
    ));

    let discovered = DISCOVERED_SITES.read().clone();
    let loading = *SITES_LOADING.read();
    let pinned_sites = NSITE_PREFS.read().pinned_sites.clone();
    let q_lower = search_query.read().trim().to_lowercase();

    let matches_query = |m: &NsiteManifest| -> bool {
        if q_lower.is_empty() {
            return true;
        }
        m.display_title().to_lowercase().contains(&q_lower)
            || m.description
                .as_deref()
                .is_some_and(|d| d.to_lowercase().contains(&q_lower))
            || m.d_tag
                .as_deref()
                .is_some_and(|d| d.to_lowercase().contains(&q_lower))
            || m.tags.iter().any(|t| t.contains(&q_lower))
    };

    let tab = *active_tab.read();
    let filtered_discovered: Vec<NsiteManifest> = discovered
        .iter()
        .filter(|m| matches_query(m))
        .cloned()
        .collect();
    let filtered_offline: Vec<NsiteManifest> = discovered
        .iter()
        .chain(my_sites.read().iter())
        .filter(|m| matches!(get_site_cache_status(&m.site_key()), SiteCacheStatus::Cached { .. }))
        .filter(|m| matches_query(m))
        .cloned()
        .collect();
    let filtered_mine: Vec<NsiteManifest> = my_sites
        .read()
        .iter()
        .filter(|m| matches_query(m))
        .cloned()
        .collect();

    let mut launch_quick = move || {
        let raw = quick_address.read().trim().to_string();
        if raw.is_empty() {
            return;
        }
        // Accept naddr1..., nevent1..., npub1..., nostr:..., or <kind>:<pk>:<d>
        match parse_address_param(&raw) {
            Ok(target) => {
                quick_error.set(None);
                let addr = target.to_route_address();
                quick_address.set(String::new());
                navigator.push(Route::SiteBrowser { address: addr });
            }
            Err(e) => {
                quick_error.set(Some(e));
            }
        }
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-16",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-30 bg-background/90 backdrop-blur-md border-b border-border pt-safe-top",
                div { class: "h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2 max-w-6xl mx-auto",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        div { class: "lg:hidden",
                            MobileMenuAvatarTrigger {}
                        }
                        div { class: "w-8 h-8 rounded-xl bg-cyan-500/12 text-cyan-500 flex items-center justify-center shrink-0",
                            GlobeIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            h1 { class: "text-sm sm:text-base font-bold tracking-tight text-foreground truncate",
                                "Sites & Napplets"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        button {
                            r#type: "button",
                            title: "Refresh directory",
                            aria_label: "Refresh directory",
                            class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                reload_trigger.bump();
                            },
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                        {
                            #[cfg(feature = "code_hosting")]
                            {
                                rsx! {
                                    Link {
                                        to: Route::CodePages {},
                                        class: "hidden sm:inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition",
                                        CodeBracketIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                        "Git Pages"
                                    }
                                }
                            }
                            #[cfg(not(feature = "code_hosting"))]
                            {
                                rsx! {}
                            }
                        }
                    }
                }
            }

            div { class: "max-w-6xl mx-auto px-3 sm:px-5 py-5 space-y-5",
                // Quick address launcher + filter bar
                div { class: "grid grid-cols-1 lg:grid-cols-2 gap-3",
                    // Direct nsite launcher
                    div { class: "rounded-2xl border border-border bg-card p-3.5 space-y-2",
                        div { class: "flex items-center gap-2",
                            input {
                                r#type: "text",
                                value: "{quick_address}",
                                placeholder: "Open naddr1…, nevent1…, or npub1… site directly",
                                aria_label: "Open nsite by Nostr address",
                                class: "flex-1 min-w-0 px-3 py-2 rounded-xl bg-background border border-border text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40 font-mono",
                                oninput: move |e| {
                                    quick_address.set(e.value());
                                    if quick_error.peek().is_some() {
                                        quick_error.set(None);
                                    }
                                },
                                onkeydown: move |e: KeyboardEvent| {
                                    if e.key() == Key::Enter {
                                        launch_quick();
                                    }
                                },
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground text-xs font-semibold transition cursor-pointer shrink-0",
                                onclick: move |_| launch_quick(),
                                PlayIcon { class: "w-3.5 h-3.5".to_string() }
                                "Open"
                            }
                        }
                        if let Some(ref err) = *quick_error.read() {
                            p { class: "text-xs text-destructive", "{err}" }
                        }
                    }

                    // Search directory
                    div { class: "rounded-2xl border border-border bg-card p-3.5 flex items-center",
                        div { class: "relative w-full",
                            span { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                                SearchIcon { class: "w-4 h-4".to_string() }
                            }
                            input {
                                r#type: "text",
                                value: "{search_query}",
                                placeholder: "Search sites, napplets, tags…",
                                aria_label: "Search sites",
                                class: "w-full pl-9 pr-3 py-2 rounded-xl bg-background border border-border text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                oninput: move |e| search_query.set(e.value()),
                            }
                        }
                    }
                }

                // Tabs
                div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-1",
                    for (t, label, count) in [
                        (SitesTab::Explore, "Explore", discovered.len()),
                        (SitesTab::Pinned, "Pinned", pinned_sites.len()),
                        (SitesTab::OfflineCached, "Offline Ready", filtered_offline.len()),
                        (SitesTab::MySites, "My Sites", my_sites.read().len()),
                    ] {
                        button {
                            key: "tab-{label}",
                            r#type: "button",
                            class: if tab == t {
                                "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold transition cursor-pointer shrink-0"
                            } else {
                                "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0"
                            },
                            onclick: move |_| active_tab.set(t),
                            span { "{label}" }
                            if count > 0 {
                                span { class: "px-1.5 py-0.2 rounded-full bg-background/20 text-[10px] font-bold",
                                    "{count}"
                                }
                            }
                        }
                    }
                }

                // Tab body
                match tab {
                    SitesTab::Explore => rsx! {
                        if loading && filtered_discovered.is_empty() {
                            div { class: "py-16 flex flex-col items-center justify-center gap-3 text-muted-foreground",
                                SpinnerIcon { class: "w-6 h-6 animate-spin text-primary".to_string() }
                                p { class: "text-sm", "Discovering NIP-5A sites & NIP-5D napplets…" }
                            }
                        } else if filtered_discovered.is_empty() {
                            div { class: "py-16 text-center space-y-3 rounded-2xl border border-dashed border-border bg-card/50 p-6",
                                div { class: "w-12 h-12 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-cyan-500",
                                    GlobeIcon { class: "w-6 h-6".to_string() }
                                }
                                h2 { class: "text-base font-semibold text-foreground",
                                    "No sites discovered yet"
                                }
                                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                                    "Paste any NIP-5A/5D naddr above to open it inside nostr.blue's sandboxed browser, or publish your own static site or napplet to Blossom."
                                }
                                if is_authenticated {
                                    Link {
                                        to: Route::SiteNew {},
                                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold",
                                        PlusIcon { class: "w-4 h-4".to_string() }
                                        "Publish Your First Site"
                                    }
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
                                for manifest in filtered_discovered {
                                    NsiteCard {
                                        key: "{manifest.address_key()}",
                                        manifest,
                                    }
                                }
                            }
                        }
                    },
                    SitesTab::Pinned => rsx! {
                        if pinned_sites.is_empty() {
                            div { class: "py-16 text-center space-y-3 rounded-2xl border border-dashed border-border bg-card/50 p-6",
                                div { class: "w-12 h-12 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                                    PinIcon { class: "w-6 h-6".to_string(), filled: false }
                                }
                                h2 { class: "text-base font-semibold text-foreground", "No pinned sites yet" }
                                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                                    "Tap the pin button on any site, napplet, or playable game to add it to Fast Pass and your sidebar for 1-tap launch and offline caching."
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3.5",
                                for pinned in pinned_sites {
                                    {
                                        let route_addr = pinned.address_key.clone();
                                        let is_napplet = nostrblue_protocol::nsite::is_napplet_kind(pinned.kind);
                                        let addr_unpin = pinned.address_key.clone();
                                        rsx! {
                                            div {
                                                key: "pin-{pinned.address_key}",
                                                class: "rounded-2xl border border-border bg-card p-4 flex items-center justify-between gap-3 hover:border-primary/40 transition",
                                                Link {
                                                    to: Route::SiteBrowser { address: route_addr },
                                                    class: "flex items-center gap-3 min-w-0 flex-1",
                                                    NsiteIconOrb {
                                                        site_key: pinned.site_key.clone(),
                                                        title: pinned.title.clone(),
                                                        is_napplet,
                                                        offline_cached: pinned.offline_cached,
                                                    }
                                                    div { class: "min-w-0",
                                                        div { class: "text-sm font-semibold text-foreground truncate",
                                                            "{pinned.title}"
                                                        }
                                                        div { class: "text-xs text-muted-foreground",
                                                            if pinned.offline_cached {
                                                                "Pinned · Offline ready"
                                                            } else {
                                                                "Pinned to Fast Pass"
                                                            }
                                                        }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    title: "Unpin",
                                                    aria_label: "Unpin",
                                                    class: "p-2 rounded-xl bg-primary/12 text-primary hover:bg-destructive/12 hover:text-destructive transition cursor-pointer shrink-0",
                                                    onclick: move |_| {
                                                        let ak = addr_unpin.clone();
                                                        spawn(async move {
                                                            crate::stores::sidebar_store::unpin_nsite_from_fast_pass(&ak).await;
                                                        });
                                                    },
                                                    PinIcon { class: "w-4 h-4".to_string(), filled: true }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    SitesTab::OfflineCached => rsx! {
                        if filtered_offline.is_empty() {
                            div { class: "py-16 text-center space-y-2 rounded-2xl border border-dashed border-border bg-card/50 p-6",
                                p { class: "text-sm font-semibold text-foreground", "No sites cached offline yet" }
                                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                                    "Open any site and tap Cache Offline (or pin it with auto-caching enabled) to store SHA-256 verified bundles locally."
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
                                for manifest in filtered_offline {
                                    NsiteCard {
                                        key: "off-{manifest.address_key()}",
                                        manifest,
                                    }
                                }
                            }
                        }
                    },
                    SitesTab::MySites => rsx! {
                        if user_pubkey.is_none() {
                            div { class: "py-16 text-center space-y-2 rounded-2xl border border-dashed border-border bg-card/50 p-6",
                                p { class: "text-sm font-semibold text-foreground", "Sign in to manage your sites" }
                                p { class: "text-xs text-muted-foreground", "Your published NIP-5A sites and NIP-5D napplets will appear here." }
                            }
                        } else if *my_sites_loading.read() && filtered_mine.is_empty() {
                            div { class: "py-16 flex justify-center",
                                SpinnerIcon { class: "w-6 h-6 animate-spin text-primary".to_string() }
                            }
                        } else if filtered_mine.is_empty() {
                            div { class: "py-16 text-center space-y-3 rounded-2xl border border-dashed border-border bg-card/50 p-6",
                                div { class: "w-12 h-12 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-violet-500",
                                    SparklesIcon { class: "w-6 h-6".to_string() }
                                }
                                p { class: "text-sm font-semibold text-foreground", "You haven't published a site yet" }
                                Link {
                                    to: Route::SiteNew {},
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold",
                                    PlusIcon { class: "w-4 h-4".to_string() }
                                    "Publish Site or Napplet"
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
                                for manifest in filtered_mine {
                                    NsiteCard {
                                        key: "mine-{manifest.address_key()}",
                                        manifest,
                                    }
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}
