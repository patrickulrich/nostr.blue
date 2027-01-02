//! Explore Page — NIP-90 Algorithmic Content Feeds (`/explore`, optional `?dvm=`)
//!
//! Focused `600px` feed stream powered by NIP-90 `kind 5300` -> `kind 6300`
//! content discovery DVMs:
//! - Unified `52px` frosted header with provider switcher, WoT filter, refresh,
//!   and quick link to `/dvm` (General DVM Discover Hub)
//! - Horizontal Favorite Feeds strip (`Default` + pinned/active `kind 5300` DVMs)
//! - Live `kind 7000` feedback progress & Play-Store-safe `LightningInvoicePanel`
//! - Rank-preserving windowed feed rendering both `NoteCard` and `ArticleCard`

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    AlertTriangleIcon, ChevronDownIcon, CompassIcon, CpuIcon, ExternalLinkIcon, RefreshIcon,
    SparklesIcon, ZapIcon,
};
use crate::components::lightning_invoice_panel::LightningInvoicePanel;
use crate::components::{
    ArticleCard, ClientInitializing, DvmSelectorModal, NoteCard, PublishQueueIndicator,
    WotTogglePill,
};
use crate::hooks::{use_mute_block_cache, use_stale_guard, use_windowed_list_scoped, WindowConfig};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::services::aggregation::{
    fetch_interaction_counts_batch, stream_interaction_counts, InteractionCounts,
    InteractionStreamHandle,
};
use crate::stores::dvm_store::{
    self, DvmJobStatus, DvmLiveness, DVM_FEED_ERROR, DVM_FEED_EVENTS, DVM_FEED_LOADING,
    DVM_FEED_STATUS, DVM_PROVIDERS, FAVORITE_DVMS, KIND_CONTENT_DISCOVERY, SELECTED_DVM_PROVIDER,
};
use crate::stores::social::wot_store;
use crate::stores::{nostr_client, relay};
use dioxus::prelude::*;
use nostr::key::PublicKey;
use std::collections::HashMap;
use std::time::Duration;

#[component]
pub fn Explore(dvm: Option<String>) -> Element {
    let mut show_selector = use_signal(|| false);
    let mut wot_only = use_signal(|| false);
    let refresh_guard = use_stale_guard();
    let interaction_stale = use_stale_guard();
    let mut interaction_counts = use_signal(HashMap::<String, InteractionCounts>::new);
    let mut interactions_loaded = use_signal(|| false);
    let mut interaction_stream_handle = use_signal(|| None::<InteractionStreamHandle>);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    // Honor `?dvm=<hex|npub|naddr>` query parameter when navigating from `/dvm` or links.
    let dvm_param_key = dvm.clone();
    use_effect(use_reactive(&dvm_param_key, move |param_opt| {
        if let Some(raw) = param_opt
            && let Some(pk) = dvm_store::resolve_provider_param(&raw)
            && *SELECTED_DVM_PROVIDER.peek() != Some(pk)
        {
            dvm_store::set_selected_provider(Some(pk));
            dvm_store::clear_feed();
            refresh_guard.bump();
        }
    }));

    // Load favorite DVMs on mount and when signer readiness changes.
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

    use_drop(move || {
        interaction_stale.bump();
        if let Some(handle) = interaction_stream_handle.write().take() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "explore_interaction_unmount",
                async move {
                    handle.unsubscribe().await;
                },
            );
        }
    });

    // Discover DVM providers + request selected content feed whenever refresh bumps or client initializes.
    use_effect(move || {
        refresh_guard.track();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let _token = interaction_stale.bump();
        if let Some(handle) = interaction_stream_handle.write().take() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "explore_interaction_refresh_close",
                async move {
                    handle.unsubscribe().await;
                },
            );
        }
        interactions_loaded.set(false);
        spawn(async move {
            if let Err(e) = dvm_store::discover_content_dvms().await {
                log::warn!("Failed to discover DVMs: {e}");
            }
        });
        let provider = *SELECTED_DVM_PROVIDER.peek();
        spawn(async move {
            if let Err(e) = dvm_store::request_content_feed(provider).await {
                log::warn!("Failed to request content feed: {e}");
            }
        });
    });

    // Batch-fetch & stream interaction counts for hydrated feed events.
    use_effect(move || {
        let events = DVM_FEED_EVENTS.read().clone();
        if events.is_empty() || *interactions_loaded.peek() {
            return;
        }
        let token = interaction_stale.current();
        spawn(async move {
            let event_ids: Vec<_> = events.iter().map(|e| e.id).collect();
            match fetch_interaction_counts_batch(event_ids.clone(), Duration::from_secs(5)).await {
                Ok(counts) => {
                    if interaction_stale.is_stale(token) {
                        return;
                    }
                    interaction_counts.set(counts);
                    interactions_loaded.set(true);
                    if let Ok(handle) =
                        stream_interaction_counts(event_ids, interaction_counts, Some(600)).await
                    {
                        if interaction_stale.is_stale(token) {
                            handle.unsubscribe().await;
                            return;
                        }
                        let prev = interaction_stream_handle.replace(Some(handle));
                        if let Some(prev) = prev {
                            prev.unsubscribe().await;
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Failed to fetch Explore interaction counts: {e}");
                }
            }
        });
    });

    let feed_loading = *DVM_FEED_LOADING.read();
    let feed_error = DVM_FEED_ERROR.read().clone();
    let feed_status = DVM_FEED_STATUS.read().clone();
    let feed_events = DVM_FEED_EVENTS.read().clone();
    let selected_provider = *SELECTED_DVM_PROVIDER.read();
    let favorites = FAVORITE_DVMS.read().clone();
    let all_providers = DVM_PROVIDERS.read().clone();

    let feed_providers: Vec<_> = all_providers
        .iter()
        .filter(|p| p.supports_kind(KIND_CONTENT_DISCOVERY))
        .cloned()
        .collect();

    // Prioritize favorites and online providers in the quick horizontal feed strip.
    let mut quick_strip_providers = feed_providers.clone();
    quick_strip_providers.sort_compact_by(|a, b| {
        let fa = favorites.iter().any(|k| k == &a.key);
        let fb = favorites.iter().any(|k| k == &b.key);
        fb.cmp(&fa).then_with(|| a.liveness.cmp(&b.liveness))
    });
    quick_strip_providers.truncate(8);

    let current_provider_name = if let Some(pubkey) = selected_provider {
        feed_providers
            .iter()
            .find(|p| p.pubkey == pubkey)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&pubkey.to_hex()))
    } else {
        "Default Feed".to_string()
    };

    let apply_wot = *wot_only.read();
    let clean_events: Vec<_> = feed_events
        .iter()
        .filter(|event| {
            let pk = event.pubkey.to_hex();
            let trusted = nostr_client::is_following_cached(&pk)
                || wot_store::is_known_or_trusted(&pk);
            if apply_wot && !trusted {
                return false;
            }
            crate::stores::social::content_policy::check_broadcast_spam_readonly(event, trusted)
                == nostrblue_protocol::anti_spam::SpamVerdict::Clean
        })
        .cloned()
        .collect();

    let explore_list_id = use_hook(|| format!("nb-explore-list-{}", uuid::Uuid::new_v4()));
    let head_key = clean_events.first().map(|e| e.id.to_hex());
    let window = use_windowed_list_scoped(
        clean_events.len(),
        head_key,
        Some(explore_list_id.clone()),
        WindowConfig::FEED,
    );
    let visible_events = &clean_events[window.range()];

    let select_provider = move |pubkey: Option<PublicKey>| {
        dvm_store::set_selected_provider(pubkey);
        dvm_store::clear_feed();
        refresh_guard.bump();
    };

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header
            div { class: "sticky top-0 z-20 bg-background/90 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        MobileMenuAvatarTrigger {}
                        button {
                            r#type: "button",
                            class: "flex items-center gap-1.5 hover:bg-accent rounded-xl px-2 py-1 transition min-w-0 cursor-pointer",
                            onclick: move |_| show_selector.set(true),
                            CompassIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                            span { class: "text-base font-bold tracking-tight truncate", "{current_provider_name}" }
                            ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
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
                        Link {
                            to: Route::DVM {},
                            class: "hidden sm:inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full bg-muted/70 hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition",
                            CpuIcon { class: "w-3.5 h-3.5".to_string() }
                            "DVM Hub"
                        }
                        button {
                            r#type: "button",
                            aria_label: "Refresh algorithmic feed",
                            title: "Refresh feed",
                            disabled: feed_loading,
                            class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                dvm_store::clear_feed();
                                refresh_guard.bump();
                            },
                            RefreshIcon {
                                class: if feed_loading {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        PublishQueueIndicator {}
                    }
                }

                // Favorite & active kind-5300 feed switcher strip
                div { class: "px-4 pb-2.5 flex items-center gap-1.5 overflow-x-auto scrollbar-none",
                    button {
                        r#type: "button",
                        class: if selected_provider.is_none() {
                            "px-3 py-1 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition cursor-pointer"
                        } else {
                            "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 transition cursor-pointer"
                        },
                        onclick: move |_| select_provider(None),
                        "Default"
                    }
                    for provider in quick_strip_providers {
                        {
                            let is_active = selected_provider == Some(provider.pubkey);
                            let pk = provider.pubkey;
                            let dot = match provider.liveness {
                                DvmLiveness::Online => Some("bg-emerald-500"),
                                DvmLiveness::Recent => Some("bg-sky-500"),
                                DvmLiveness::Unknown => None,
                            };
                            rsx! {
                                button {
                                    key: "strip-{provider.key}",
                                    r#type: "button",
                                    class: if is_active {
                                        "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 transition cursor-pointer"
                                    },
                                    onclick: move |_| select_provider(Some(pk)),
                                    if let Some(dot_cls) = dot {
                                        span { class: "w-1.5 h-1.5 rounded-full {dot_cls}" }
                                    }
                                    span { class: "max-w-[140px] truncate", "{provider.name}" }
                                }
                            }
                        }
                    }
                    Link {
                        to: Route::DVM {},
                        class: "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium text-blue-700 dark:text-blue-400 hover:bg-blue-600/10 shrink-0 transition",
                        "All DVMs"
                        ExternalLinkIcon { class: "w-3 h-3".to_string() }
                    }
                }
            }

            if !*nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else {
                // Live kind 7000 PaymentRequired prompt (renders inline if DVM requires payment)
                if let DvmJobStatus::PaymentRequired { amount_msats, bolt11, message } = &feed_status {
                    {
                        let expected_sats = amount_msats
                            .filter(|&m| m > 0)
                            .map(|m| m.div_ceil(1000));
                        let amount_label = amount_msats
                            .filter(|&m| m > 0)
                            .map(dvm_store::format_msats_as_sats);
                        let pay_err = DVM_FEED_ERROR.read().clone();
                        rsx! {
                            div { class: "m-4 p-4 rounded-2xl bg-amber-500/10 border border-amber-500/30 space-y-3",
                                div { class: "flex items-center gap-2 text-amber-600 dark:text-amber-400",
                                    ZapIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { class: "text-sm font-semibold",
                                        if let Some(ref lbl) = amount_label {
                                            "DVM Payment Required ({lbl})"
                                        } else {
                                            "DVM Payment Required"
                                        }
                                    }
                                }
                                if let Some(msg) = message {
                                    p { class: "text-xs text-muted-foreground", "{msg}" }
                                }
                                if let Some(err) = pay_err {
                                    div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/30 flex items-start gap-2 text-xs text-destructive",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                        span { "Wallet payment failed: {err}. You can retry, pick another wallet, or scan the QR invoice below." }
                                    }
                                }
                                if let Some(invoice) = bolt11.clone() {
                                    LightningInvoicePanel {
                                        invoice,
                                        expected_sats,
                                        on_paid: move |_| {
                                            *DVM_FEED_ERROR.write() = None;
                                        },
                                        on_failed: move |err: String| {
                                            // Keep `DVM_FEED_STATUS` in `PaymentRequired` so
                                            // `LightningInvoicePanel` stays mounted for retry
                                            // or external QR payment.
                                            *DVM_FEED_ERROR.write() = Some(err);
                                        },
                                    }
                                }
                            }
                        }
                    }
                }

                if feed_loading && clean_events.is_empty() {
                    div { class: "p-4 space-y-4",
                        div { class: "flex items-center gap-2.5 px-3.5 py-2.5 rounded-xl bg-muted/50 border border-border/60 text-xs text-muted-foreground",
                            SparklesIcon { class: "w-4 h-4 text-blue-500 animate-pulse shrink-0".to_string() }
                            span {
                                match &feed_status {
                                    DvmJobStatus::Processing { message: Some(m) } => m.clone(),
                                    DvmJobStatus::Processing { message: None } => format!("{current_provider_name} is ranking posts..."),
                                    DvmJobStatus::WaitingForResponse => format!("Listening for ranked feed from {current_provider_name}..."),
                                    _ => format!("Requesting ranked feed from {current_provider_name}..."),
                                }
                            }
                        }
                        for i in 0..4 {
                            div {
                                key: "exp-skel-{i}",
                                class: "p-4 rounded-2xl border border-border/50 bg-card/50 space-y-3 animate-pulse",
                                div { class: "flex items-center gap-3",
                                    div { class: "w-10 h-10 rounded-full bg-muted" }
                                    div { class: "space-y-1.5 flex-1",
                                        div { class: "h-3.5 w-32 bg-muted rounded" }
                                        div { class: "h-2.5 w-20 bg-muted rounded" }
                                    }
                                }
                                div { class: "space-y-2",
                                    div { class: "h-3.5 w-full bg-muted rounded" }
                                    div { class: "h-3.5 w-4/5 bg-muted rounded" }
                                }
                            }
                        }
                    }
                } else if let Some(error) = feed_error {
                    div { class: "p-8 text-center",
                        div { class: "max-w-sm mx-auto space-y-3",
                            div { class: "w-12 h-12 rounded-full bg-destructive/10 text-destructive flex items-center justify-center mx-auto",
                                AlertTriangleIcon { class: "w-6 h-6".to_string() }
                            }
                            h3 { class: "text-base font-semibold", "Unable to load algorithmic feed" }
                            p { class: "text-xs text-muted-foreground", "{error}" }
                            div { class: "flex items-center justify-center gap-2 pt-1",
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-blue-600 text-white text-xs font-semibold hover:bg-blue-700 transition cursor-pointer",
                                    onclick: move |_| {
                                        dvm_store::clear_feed();
                                        refresh_guard.bump();
                                    },
                                    "Try Again"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-muted hover:bg-accent text-xs font-medium transition cursor-pointer",
                                    onclick: move |_| show_selector.set(true),
                                    "Switch DVM"
                                }
                            }
                        }
                    }
                } else if clean_events.is_empty() {
                    div { class: "p-10 text-center",
                        div { class: "max-w-sm mx-auto space-y-3",
                            div { class: "w-12 h-12 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mx-auto",
                                CompassIcon { class: "w-6 h-6".to_string() }
                            }
                            h3 { class: "text-base font-semibold",
                                if apply_wot {
                                    "No posts from your Web of Trust in this feed"
                                } else {
                                    "No ranked posts returned"
                                }
                            }
                            p { class: "text-xs text-muted-foreground",
                                if apply_wot {
                                    "Turn off the Web of Trust filter or switch to another content discovery DVM."
                                } else {
                                    "This DVM didn't return any posts yet. Try another algorithm or refresh."
                                }
                            }
                            div { class: "flex items-center justify-center gap-2 pt-1",
                                if apply_wot {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 rounded-full bg-blue-600 text-white text-xs font-semibold hover:bg-blue-700 transition cursor-pointer",
                                        onclick: move |_| wot_only.set(false),
                                        "Show All Posts"
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-full bg-muted hover:bg-accent text-xs font-medium transition cursor-pointer",
                                    onclick: move |_| show_selector.set(true),
                                    "Choose Algorithm"
                                }
                            }
                        }
                    }
                } else {
                    div {
                        id: "{explore_list_id}",
                        class: "divide-y divide-border/70",
                        if window.top_spacer_px > 0.0 {
                            div { style: "height: {window.top_spacer_px}px;" }
                        }
                        for event in visible_events.iter().cloned() {
                            {
                                let event_id = event.id.to_hex();
                                let precomputed_counts = interaction_counts.read().get(&event_id).cloned();
                                let is_article = event.kind.as_u16() == 30023;
                                rsx! {
                                    div {
                                        key: "{event_id}",
                                        if is_article {
                                            div { class: "p-4",
                                                ArticleCard {
                                                    event,
                                                    counts: precomputed_counts,
                                                    show_wot_cue: true,
                                                    show_report_banner: true,
                                                }
                                            }
                                        } else {
                                            NoteCard {
                                                event,
                                                precomputed_counts,
                                                collapsible: true,
                                                cached_muted_posts: cached_muted_posts.read().clone(),
                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                cached_muted_words: cached_muted_words.read().clone(),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if window.bottom_spacer_px > 0.0 {
                            div { style: "height: {window.bottom_spacer_px}px;" }
                        }
                    }
                }
            }

            if *show_selector.read() {
                DvmSelectorModal {
                    on_close: move |_| show_selector.set(false),
                    on_select: move |pubkey: Option<PublicKey>| {
                        show_selector.set(false);
                        select_provider(pubkey);
                    },
                }
            }
        }
    }
}
