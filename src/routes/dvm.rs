//! General NIP-90 DVM Discover Hub (`/dvm`, wide layout).
//!
//! Browse, search, favorite, and invoke any NIP-90 Data Vending Machine across
//! Nostr (`kind 31990` announcing kinds `5000..=5999`):
//! - Unified `52px` frosted header with WoT filter, Online-only toggle, and refresh
//! - Category filter tabs (`All · Feeds · Text & AI · Images · Audio & Video · Discovery · Other`)
//! - Live two-stage liveness indicators (`Online` / `Recent`) & NIP-51 favorites
//! - `"Open Feed"` jumps `kind 5300` providers straight into `/explore?dvm=...`
//! - `"Run Job"` opens `DvmJobRunnerSheet` to submit live NIP-90 jobs

use crate::components::icons::{
    CompassIcon, CpuIcon, RefreshIcon, SearchIcon, SendIcon, SparklesIcon, StarFilledIcon,
    StarIcon, UserIcon,
};
use crate::components::{
    ClientInitializing, DvmJobRunnerSheet, PublishQueueIndicator, WotAuthorCue, WotTogglePill,
};
use crate::hooks::use_stale_guard;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::dvm_store::{
    self, dvm_kind_label, DvmCategory, DvmLiveness, DvmProvider, DVM_PROVIDERS,
    DVM_PROVIDERS_LOADING, FAVORITE_DVMS, KIND_CONTENT_DISCOVERY,
};
use crate::stores::social::wot_store;
use crate::stores::{nostr_client, relay};
use crate::utils::is_valid_http_url;
use dioxus::prelude::*;

#[component]
pub fn DVM() -> Element {
    let mut active_category = use_signal(|| DvmCategory::All);
    let mut query = use_signal(String::new);
    let mut online_only = use_signal(|| false);
    let mut favorites_only = use_signal(|| false);
    let mut wot_only = use_signal(|| false);
    let mut active_runner_provider = use_signal(|| None::<DvmProvider>);
    let refresh_guard = use_stale_guard();

    use_effect(move || {
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *relay::USER_RELAYS_APPLIED.read();
        dvm_store::load_favorite_dvms();
        if has_signer && relays_ready {
            spawn(async move {
                dvm_store::sync_favorite_dvms_from_relays().await;
            });
        }
    });

    use_effect(move || {
        refresh_guard.track();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        spawn(async move {
            if let Err(e) = dvm_store::discover_all_dvms().await {
                log::warn!("Failed to discover NIP-90 DVMs: {e}");
            }
        });
    });

    let loading = *DVM_PROVIDERS_LOADING.read();
    let all_providers = DVM_PROVIDERS.read().clone();
    let favorites = FAVORITE_DVMS.read().clone();
    let cur_cat = *active_category.read();
    let q_lower = query.read().trim().to_lowercase();
    let only_online = *online_only.read();
    let only_favs = *favorites_only.read();
    let apply_wot = *wot_only.read();

    let filtered: Vec<DvmProvider> = all_providers
        .iter()
        .filter(|p| p.supports_category(cur_cat))
        .filter(|p| !only_online || p.liveness.is_active())
        .filter(|p| !only_favs || favorites.iter().any(|k| k == &p.key))
        .filter(|p| {
            !apply_wot
                || nostr_client::is_following_cached(&p.pubkey.to_hex())
                || wot_store::is_known_or_trusted(&p.pubkey.to_hex())
        })
        .filter(|p| {
            if q_lower.is_empty() {
                return true;
            }
            p.name.to_lowercase().contains(&q_lower)
                || p.about
                    .as_deref()
                    .is_some_and(|a| a.to_lowercase().contains(&q_lower))
                || p.supported_kinds
                    .iter()
                    .any(|&k| k.to_string().contains(&q_lower) || dvm_kind_label(k).to_lowercase().contains(&q_lower))
        })
        .cloned()
        .collect();

    let online_count = all_providers
        .iter()
        .filter(|p| p.liveness.is_active())
        .count();

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header
            div { class: "sticky top-0 z-20 bg-background/90 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "max-w-6xl mx-auto h-[52px] px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        div { class: "hidden sm:flex w-7 h-7 rounded-full nb-orb-surface items-center justify-center text-blue-500 shrink-0",
                            CpuIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight truncate", "DVM Hub" }
                        if !all_providers.is_empty() {
                            span { class: "hidden md:inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 text-[11px] font-medium tabular-nums",
                                span { class: "w-1.5 h-1.5 rounded-full bg-emerald-500" }
                                "{online_count} active"
                            }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        WotTogglePill {
                            active: apply_wot,
                            on_toggle: move |_| {
                                let cur = *wot_only.peek();
                                wot_only.set(!cur);
                            },
                        }
                        button {
                            r#type: "button",
                            class: if only_online {
                                "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 border border-emerald-500/30 transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground transition cursor-pointer"
                            },
                            onclick: move |_| {
                                let cur = *online_only.peek();
                                online_only.set(!cur);
                            },
                            span { class: if only_online { "w-1.5 h-1.5 rounded-full bg-emerald-500" } else { "w-1.5 h-1.5 rounded-full bg-muted-foreground/50" } }
                            "Active"
                        }
                        button {
                            r#type: "button",
                            aria_label: "Filter favorite DVMs",
                            title: "Favorites only",
                            class: if only_favs {
                                "p-2 rounded-xl bg-amber-500/15 text-amber-500 transition cursor-pointer"
                            } else {
                                "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                            },
                            onclick: move |_| {
                                let cur = *favorites_only.peek();
                                favorites_only.set(!cur);
                            },
                            if only_favs {
                                StarFilledIcon { class: "w-4 h-4".to_string() }
                            } else {
                                StarIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Refresh DVM catalog",
                            title: "Refresh DVM catalog",
                            disabled: loading,
                            class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                refresh_guard.bump();
                            },
                            RefreshIcon {
                                class: if loading {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        PublishQueueIndicator {}
                    }
                }
            }

            if !*nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else {
                div { class: "max-w-6xl mx-auto px-4 py-5 space-y-5",
                    // Intro banner + search bar
                    div { class: "flex flex-col md:flex-row md:items-center justify-between gap-3",
                        div { class: "space-y-0.5",
                            h2 { class: "text-sm font-semibold text-foreground",
                                "NIP-90 Data Vending Machines"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Discover algorithmic feeds, AI text/image generators, summarizers, and Nostr compute services."
                            }
                        }
                        div { class: "relative w-full md:w-80 shrink-0",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "text",
                                placeholder: "Search DVMs by name, kind (5300, 5050)...",
                                class: "w-full pl-9 pr-3 py-2 rounded-xl bg-muted/40 border border-border text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{query}",
                                oninput: move |evt| query.set(evt.value()),
                            }
                        }
                    }

                    // Category pills strip
                    div { class: "flex items-center justify-between gap-3 flex-wrap",
                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none pb-0.5",
                            for cat in DvmCategory::ALL_TABS {
                                {
                                    let active = cur_cat == cat;
                                    let count = all_providers.iter().filter(|p| p.supports_category(cat)).count();
                                    rsx! {
                                        button {
                                            key: "cat-{cat.label()}",
                                            r#type: "button",
                                            class: if active {
                                                "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition cursor-pointer"
                                            } else {
                                                "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 transition cursor-pointer"
                                            },
                                            onclick: move |_| active_category.set(cat),
                                            "{cat.label()}"
                                            if count > 0 {
                                                span { class: if active { "text-[10px] opacity-80 tabular-nums" } else { "text-[10px] text-muted-foreground/80 tabular-nums" },
                                                    "{count}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        span { class: "text-xs text-muted-foreground tabular-nums",
                            "{filtered.len()} service(s)"
                        }
                    }

                    // Main catalog grid
                    if loading && all_providers.is_empty() {
                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                            for i in 0..6 {
                                div {
                                    key: "dvm-skel-{i}",
                                    class: "rounded-2xl bg-card border border-border/60 p-4 space-y-3 animate-pulse",
                                    div { class: "flex items-center gap-3",
                                        div { class: "w-11 h-11 rounded-xl bg-muted" }
                                        div { class: "flex-1 space-y-1.5",
                                            div { class: "h-4 bg-muted rounded w-2/3" }
                                            div { class: "h-3 bg-muted rounded w-1/3" }
                                        }
                                    }
                                    div { class: "space-y-1.5",
                                        div { class: "h-3 bg-muted rounded w-full" }
                                        div { class: "h-3 bg-muted rounded w-4/5" }
                                    }
                                    div { class: "flex gap-2 pt-2",
                                        div { class: "h-8 bg-muted rounded-xl flex-1" }
                                        div { class: "h-8 bg-muted rounded-xl w-24" }
                                    }
                                }
                            }
                        }
                    } else if filtered.is_empty() {
                        div { class: "py-16 px-6 text-center space-y-3",
                            div { class: "w-14 h-14 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mx-auto",
                                SparklesIcon { class: "w-7 h-7".to_string() }
                            }
                            h3 { class: "text-base font-semibold", "No matching DVM services" }
                            p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                                "Try clearing your filters or searching another NIP-90 job kind."
                            }
                            if only_online || only_favs || apply_wot || cur_cat != DvmCategory::All || !q_lower.is_empty() {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                                    onclick: move |_| {
                                        active_category.set(DvmCategory::All);
                                        online_only.set(false);
                                        favorites_only.set(false);
                                        wot_only.set(false);
                                        query.set(String::new());
                                    },
                                    "Reset Filters"
                                }
                            }
                        }
                    } else {
                        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                            for provider in filtered {
                                {
                                    let is_fav = favorites.iter().any(|k| k == &provider.key);
                                    let supports_feed = provider.supports_kind(KIND_CONTENT_DISCOVERY);
                                    let pk_hex = provider.pubkey.to_hex();
                                    let provider_for_fav = provider.clone();
                                    let provider_for_run = provider.clone();
                                    let (liveness_dot, liveness_pill_cls) = match provider.liveness {
                                        DvmLiveness::Online => (
                                            "bg-emerald-500",
                                            "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400",
                                        ),
                                        DvmLiveness::Recent => (
                                            "bg-sky-500",
                                            "bg-sky-500/10 text-sky-600 dark:text-sky-400",
                                        ),
                                        DvmLiveness::Unknown => (
                                            "bg-muted-foreground/40",
                                            "bg-muted text-muted-foreground",
                                        ),
                                    };
                                    rsx! {
                                        article {
                                            key: "{provider.key}",
                                            class: "group rounded-2xl bg-card border border-border/70 hover:border-border transition overflow-hidden flex flex-col",
                                            if let Some(banner) = provider.banner.as_deref().filter(|u| is_valid_http_url(u)) {
                                                div { class: "h-20 w-full overflow-hidden bg-muted/50",
                                                    img {
                                                        src: "{banner}",
                                                        alt: "",
                                                        class: "w-full h-full object-cover group-hover:scale-[1.02] transition duration-300",
                                                        loading: "lazy",
                                                    }
                                                }
                                            }
                                            div { class: "p-4 flex-1 flex flex-col gap-3",
                                                div { class: "flex items-start justify-between gap-2.5",
                                                    div { class: "flex items-center gap-3 min-w-0",
                                                        div { class: "w-11 h-11 rounded-xl bg-muted border border-border/60 overflow-hidden flex items-center justify-center shrink-0",
                                                            if let Some(pic) = provider.picture.as_deref().filter(|u| is_valid_http_url(u)) {
                                                                img {
                                                                    src: "{pic}",
                                                                    alt: "{provider.name}",
                                                                    class: "w-full h-full object-cover",
                                                                    loading: "lazy",
                                                                }
                                                            } else {
                                                                CpuIcon { class: "w-5 h-5 text-blue-500".to_string() }
                                                            }
                                                        }
                                                        div { class: "min-w-0",
                                                            div { class: "flex items-center gap-1.5",
                                                                h3 { class: "text-sm font-bold text-foreground truncate", "{provider.name}" }
                                                                WotAuthorCue { author_pubkey: pk_hex.clone() }
                                                            }
                                                            div { class: "flex items-center gap-1.5 mt-0.5 flex-wrap",
                                                                span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full text-[10px] font-medium {liveness_pill_cls}",
                                                                    span { class: "w-1.5 h-1.5 rounded-full {liveness_dot}" }
                                                                    "{provider.liveness.label()}"
                                                                }
                                                                span { class: "text-[11px] text-muted-foreground", "{provider.price_label()}" }
                                                            }
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: if is_fav { "Remove from favorites" } else { "Favorite DVM" },
                                                        class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-amber-500 transition cursor-pointer shrink-0",
                                                        onclick: move |_| dvm_store::toggle_favorite_dvm(&provider_for_fav),
                                                        if is_fav {
                                                            StarFilledIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                                        } else {
                                                            StarIcon { class: "w-4 h-4".to_string() }
                                                        }
                                                    }
                                                }

                                                if let Some(about) = &provider.about {
                                                    p { class: "text-xs text-muted-foreground line-clamp-2 leading-relaxed", "{about}" }
                                                }

                                                // Supported NIP-90 kind badges
                                                div { class: "flex flex-wrap gap-1 mt-auto pt-1",
                                                    for &k in provider.supported_kinds.iter().take(4) {
                                                        span {
                                                            key: "k-{provider.key}-{k}",
                                                            class: "px-2 py-0.5 rounded-md bg-muted/70 text-[10px] font-medium text-muted-foreground",
                                                            "{dvm_kind_label(k)}"
                                                        }
                                                    }
                                                    if provider.supported_kinds.len() > 4 {
                                                        span { class: "px-2 py-0.5 rounded-md bg-muted/70 text-[10px] font-medium text-muted-foreground",
                                                            "+{provider.supported_kinds.len() - 4}"
                                                        }
                                                    }
                                                }

                                                // Card action bar
                                                div { class: "pt-2 border-t border-border/50 flex items-center gap-2",
                                                    if supports_feed {
                                                        Link {
                                                            to: Route::Explore { dvm: Some(pk_hex.clone()) },
                                                            class: "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition",
                                                            CompassIcon { class: "w-3.5 h-3.5".to_string() }
                                                            "Open Feed"
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: if supports_feed {
                                                            "inline-flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer"
                                                        } else {
                                                            "flex-1 inline-flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer"
                                                        },
                                                        onclick: move |_| active_runner_provider.set(Some(provider_for_run.clone())),
                                                        SendIcon { class: "w-3.5 h-3.5".to_string() }
                                                        "Run Job"
                                                    }
                                                    Link {
                                                        to: Route::Profile { pubkey: pk_hex },
                                                        title: "View operator profile",
                                                        class: "p-1.5 rounded-xl bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground transition",
                                                        UserIcon { class: "w-4 h-4".to_string() }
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

            if let Some(provider) = active_runner_provider.read().clone() {
                DvmJobRunnerSheet {
                    provider,
                    on_close: move |_| active_runner_provider.set(None),
                }
            }
        }
    }
}
