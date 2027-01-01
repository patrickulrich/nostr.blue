//! Event Markets Timeline (`/marketplace/events`).
//!
//! Displays live, upcoming, and past Open Markets v2 Event Markets (`kind 30409`
//! paired with NIP-52 `31922`/`31923`/`31924` schedules), filtered by Web of
//! Trust and Geohash "Around Me".

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    CalendarDaysIcon, CheckCircleIcon, MapPinIcon, PlusIcon, UsersIcon,
};
use crate::components::{Nip05Badge, ResilientImage, WotAuthorCue};
use crate::hooks::use_stale_guard;
use crate::stores::{nostr_client, profiles, shop_store};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::geohash_matches_with_neighbors;

fn format_event_date(ts_secs: u64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts_secs as i64, 0)
        .map(|dt| dt.format("%b %d, %Y · %H:%M UTC").to_string())
        .unwrap_or_else(|| "Scheduled".to_string())
}

#[component]
pub fn ShopEvents() -> Element {
    let mut bundles = use_signal(|| shop_store::EVENT_MARKETS.peek().clone());
    let mut loading = use_signal(|| bundles.peek().is_empty());
    let mut wot_only = use_signal(|| false);
    let mut geohash_filter = use_signal(|| Option::<(String, String)>::None);
    let mut geohash_precision = use_signal(|| 4usize);
    let mut query = use_signal(String::new);
    let mut show_past = use_signal(|| false);

    let load_guard = use_stale_guard();
    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        spawn(async move {
            if let Ok(list) = shop_store::fetch_event_markets().await {
                if load_guard.current() != stamp {
                    return;
                }
                let pks: Vec<String> = list
                    .iter()
                    .map(|b| b.roster.organizer_pubkey.clone())
                    .take(32)
                    .collect();
                spawn(async move {
                    let _ = profiles::fetch_profiles_batch(pks).await;
                });
                bundles.set(list);
            }
            if load_guard.current() == stamp {
                loading.set(false);
            }
        });
    });

    let now = crate::platform::timestamp::now_secs();
    let filtered: Vec<shop_store::EventMarketBundle> = {
        let q = query.read().trim().to_ascii_lowercase();
        let wot = *wot_only.read();
        let gh = geohash_filter.read().as_ref().map(|(g, _)| g.clone());
        let geo_prec = *geohash_precision.read();
        bundles
            .read()
            .iter()
            .filter(|b| !wot || shop_store::is_wot_trusted(&b.roster.organizer_pubkey))
            .filter(|b| {
                if let Some(ref prefix) = gh {
                    let match_roster = geohash_matches_with_neighbors(
                        b.roster.geohash.as_deref(),
                        prefix,
                        geo_prec,
                    );
                    let match_occ = b.occurrences.iter().any(|o| {
                        geohash_matches_with_neighbors(
                            o.event.geohash.as_deref(),
                            prefix,
                            geo_prec,
                        )
                    });
                    match_roster || match_occ
                } else {
                    true
                }
            })
            .filter(|b| {
                q.is_empty()
                    || b.display_title().to_ascii_lowercase().contains(&q)
                    || b.roster
                        .location
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q)
                    || b.roster
                        .summary
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q)
            })
            .cloned()
            .collect()
    };

    let live_events: Vec<_> = filtered.iter().filter(|b| b.is_live(now)).cloned().collect();
    let upcoming_events: Vec<_> = filtered
        .iter()
        .filter(|b| b.is_upcoming(now))
        .cloned()
        .collect();
    let past_events: Vec<_> = filtered
        .iter()
        .filter(|b| !b.is_live(now) && !b.is_upcoming(now))
        .cloned()
        .collect();
    let has_signer = *nostr_client::HAS_SIGNER.read();

    rsx! {
        document::Title { "Event Markets · Marketplace · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader {
                active_tab: ShopHubTab::Events,
                wot_only: Some(*wot_only.read()),
                on_toggle_wot: move |_| wot_only.with_mut(|v| *v = !*v),
                around_me_label: geohash_filter.read().as_ref().map(|(_, l)| l.clone()),
                on_select_geohash: move |v| geohash_filter.set(v),
                geohash_precision: Some(*geohash_precision.read()),
                on_select_precision: move |prec| geohash_precision.set(prec),
                initial_search: query.read().clone(),
                on_search_change: move |val| query.set(val),
            }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-7",
                div {
                    h1 { class: "text-xl font-bold text-foreground", "Event Markets" }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Pop-ups, Bitcoin conferences, and local vendor markets synced with NIP-52 Calendar & Maps (kinds 30409 / 3841 / 30410)."
                    }
                }

                if *loading.read() && filtered.is_empty() {
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                        for i in 0..4 {
                            div {
                                key: "ev-skel-{i}",
                                class: "h-44 rounded-2xl border border-border bg-card animate-pulse",
                            }
                        }
                    }
                } else if filtered.is_empty() {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        CalendarDaysIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        h2 { class: "text-base font-bold text-foreground", "No Event Markets found" }
                        p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                            "Organize a local farmers market, conference vendor hall, or meetup pop-up with verified Nostr merchants and QR booth pickup."
                        }
                        if has_signer {
                            Link {
                                to: crate::route_paths::shop_event_new(),
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                PlusIcon { class: "w-3.5 h-3.5" }
                                "Host the First Event Market"
                            }
                        }
                    }
                } else {
                    if !live_events.is_empty() {
                        section { class: "space-y-3",
                            h2 { class: "text-sm font-bold uppercase tracking-wider text-emerald-600 dark:text-emerald-400",
                                "Happening Now ({live_events.len()})"
                            }
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                for b in live_events.iter() {
                                    EventMarketCard {
                                        key: "live-{b.roster.coordinate}",
                                        bundle: b.clone(),
                                        now_secs: now,
                                    }
                                }
                            }
                        }
                    }

                    if !upcoming_events.is_empty() {
                        section { class: "space-y-3",
                            h2 { class: "text-sm font-bold uppercase tracking-wider text-foreground",
                                "Upcoming ({upcoming_events.len()})"
                            }
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                for b in upcoming_events.iter() {
                                    EventMarketCard {
                                        key: "up-{b.roster.coordinate}",
                                        bundle: b.clone(),
                                        now_secs: now,
                                    }
                                }
                            }
                        }
                    }

                    if !past_events.is_empty() {
                        section { class: "space-y-3 pt-2 border-t border-border/60",
                            button {
                                r#type: "button",
                                class: "text-xs font-semibold text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| show_past.with_mut(|v| *v = !*v),
                                if *show_past.read() {
                                    "Hide Past Event Markets ({past_events.len()})"
                                } else {
                                    "Show Past Event Markets ({past_events.len()})"
                                }
                            }
                            if *show_past.read() {
                                div { class: "grid grid-cols-1 md:grid-cols-2 gap-4 opacity-85",
                                    for b in past_events.iter() {
                                        EventMarketCard {
                                            key: "past-{b.roster.coordinate}",
                                            bundle: b.clone(),
                                            now_secs: now,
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

#[component]
fn EventMarketCard(bundle: shop_store::EventMarketBundle, now_secs: u64) -> Element {
    let live = bundle.is_live(now_secs);
    let upcoming = bundle.is_upcoming(now_secs);
    let primary_occ = bundle.primary_occurrence(now_secs);
    let org_pk = bundle.roster.organizer_pubkey.clone();
    let org_prof = profiles::get_profile_tracked(&org_pk);
    let org_name = org_prof
        .as_ref()
        .and_then(|p| p.display_name.as_deref().or(p.name.as_deref()))
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format_npub_short(&org_pk));
    let org_nip05 = org_prof.and_then(|p| p.nip05);
    let verified_count = bundle.authorized_merchants.len();
    let total_invited = bundle.roster.merchant_pubkeys.len();
    let title = bundle.display_title();

    rsx! {
        Link {
            to: crate::route_paths::shop_event_detail(&(bundle.roster.naddr.clone())),
            class: "group rounded-2xl border border-border/80 bg-card hover:border-primary/50 hover:shadow-md overflow-hidden flex flex-col transition",
            if let Some(ref banner) = bundle.roster.banner {
                div { class: "aspect-[3/1] bg-muted/40 overflow-hidden",
                    ResilientImage {
                        url: banner.clone(),
                        alt: title.clone(),
                        class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                    }
                }
            }
            div { class: "p-4 space-y-2.5 flex-1 flex flex-col",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-1.5",
                        span { class: if live {
                            "px-2.5 py-0.5 rounded-full text-[11px] font-bold bg-emerald-500/15 text-emerald-600 dark:text-emerald-300"
                        } else if upcoming {
                            "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-primary/12 text-primary"
                        } else {
                            "px-2.5 py-0.5 rounded-full text-[11px] font-medium bg-muted text-muted-foreground"
                        },
                            if live { "Live Now" } else if upcoming { "Upcoming" } else { "Past" }
                        }
                        if bundle.roster.protocol_version >= 2 {
                            span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-semibold bg-muted text-muted-foreground",
                                "v2"
                            }
                        }
                    }
                    span { class: "inline-flex items-center gap-1 text-xs text-muted-foreground",
                        UsersIcon { class: "w-3.5 h-3.5" }
                        if verified_count > 0 {
                            "{verified_count} authorized"
                        } else {
                            "{total_invited} vendors"
                        }
                    }
                }

                h3 { class: "text-base font-bold text-foreground group-hover:text-primary transition line-clamp-1",
                    "{title}"
                }
                if let Some(ref summary) = bundle.roster.summary.as_ref().or(bundle.roster.description.as_ref()) {
                    p { class: "text-xs text-muted-foreground line-clamp-2", "{summary}" }
                }

                div { class: "pt-2 mt-auto border-t border-border/60 flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground",
                    div { class: "flex flex-wrap items-center gap-3",
                        if let Some(occ) = primary_occ {
                            span { class: "inline-flex items-center gap-1 text-foreground font-medium",
                                CalendarDaysIcon { class: "w-3.5 h-3.5 text-primary" }
                                "{format_event_date(occ.start_secs)}"
                            }
                        }
                        if let Some(ref loc) = bundle.roster.location {
                            span { class: "inline-flex items-center gap-1",
                                MapPinIcon { class: "w-3.5 h-3.5" }
                                "{loc}"
                            }
                        }
                    }
                    span { class: "inline-flex items-center gap-1",
                        CheckCircleIcon { class: "w-3 h-3 text-muted-foreground" }
                        "{org_name}"
                        if let Some(n05) = org_nip05 {
                            Nip05Badge { nip05: n05, pubkey: org_pk.clone() }
                        }
                        WotAuthorCue { author_pubkey: org_pk }
                    }
                }
            }
        }
    }
}
