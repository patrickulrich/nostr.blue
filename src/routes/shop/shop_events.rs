//! Event Markets Timeline & Organizer Creation (`/marketplace/events`).
//!
//! Displays live, upcoming, and past Open Markets Event Markets (`kind 30409`
//! paired with NIP-52 `31922`/`31923`/`31924` schedules), filtered by Web of
//! Trust and Geohash "Around Me", plus an inline Modal for organizers to host
//! a new Event Market directly on Nostr.

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    CalendarDaysIcon, CheckCircleIcon, CloseIcon, MapPinIcon, PlusIcon, UsersIcon,
};
use crate::components::modal::{DialogDescription, DialogTitle, Modal, ModalSize};
use crate::components::{ResilientImage, WotAuthorCue};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::social::wot_store::{self, TrustVerdict};
use crate::stores::{nostr_client, profiles, shop_store};
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use nostr::prelude::{FromBech32, PublicKey};
use nostrblue_protocol::nip99_commerce::geohash_matches_with_neighbors;

fn is_wot_trusted(pk: &str) -> bool {
    if !wot_store::is_wot_active() {
        return true;
    }
    let v = wot_store::get_trust_snapshot(pk).verdict(wot_store::configured_min_score());
    matches!(
        v,
        TrustVerdict::SelfUser
            | TrustVerdict::DirectFollow { .. }
            | TrustVerdict::SecondHop { .. }
            | TrustVerdict::Nip85Trusted { .. }
    )
}

fn format_event_date(ts_secs: u64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts_secs as i64, 0)
        .map(|dt| dt.format("%b %d, %Y · %H:%M UTC").to_string())
        .unwrap_or_else(|| "Scheduled".to_string())
}

#[component]
pub fn ShopEvents() -> Element {
    let navigator = use_navigator();
    let mut bundles = use_signal(|| shop_store::EVENT_MARKETS.peek().clone());
    let mut loading = use_signal(|| bundles.peek().is_empty());
    let mut wot_only = use_signal(|| false);
    let mut geohash_filter = use_signal(|| Option::<(String, String)>::None);
    let mut query = use_signal(String::new);
    let mut show_past = use_signal(|| false);

    // Host New Event Market modal state
    let mut create_open = use_signal(|| false);
    let mut form_title = use_signal(String::new);
    let mut form_summary = use_signal(String::new);
    let mut form_description = use_signal(String::new);
    let mut form_location = use_signal(String::new);
    let mut form_geohash = use_signal(String::new);
    let mut form_pickup = use_signal(String::new);
    let mut form_banner = use_signal(String::new);
    let mut form_merchants_raw = use_signal(String::new);
    let mut form_days_from_now = use_signal(|| "7".to_string());
    let mut form_duration_hours = use_signal(|| "6".to_string());
    let mut form_saving = use_signal(|| false);
    let mut form_error = use_signal(|| Option::<String>::None);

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
        bundles
            .read()
            .iter()
            .filter(|b| !wot || is_wot_trusted(&b.roster.organizer_pubkey))
            .filter(|b| {
                if let Some(ref prefix) = gh {
                    let match_roster =
                        geohash_matches_with_neighbors(b.roster.geohash.as_deref(), prefix, 4);
                    let match_occ = b.occurrences.iter().any(|o| {
                        geohash_matches_with_neighbors(o.event.geohash.as_deref(), prefix, 4)
                    });
                    match_roster || match_occ
                } else {
                    true
                }
            })
            .filter(|b| {
                q.is_empty()
                    || b.roster.title.to_ascii_lowercase().contains(&q)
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
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader {
                active_tab: ShopHubTab::Events,
                wot_only: Some(*wot_only.read()),
                on_toggle_wot: Some(EventHandler::new(move |_| wot_only.with_mut(|v| *v = !*v))),
                around_me_label: geohash_filter.read().as_ref().map(|(_, l)| l.clone()),
                on_select_geohash: Some(EventHandler::new(move |v| geohash_filter.set(v))),
                initial_search: query.read().clone(),
                on_search_change: Some(EventHandler::new(move |val| query.set(val))),
            }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-7",
                div { class: "flex flex-wrap items-end justify-between gap-3",
                    div {
                        h1 { class: "text-xl font-bold text-foreground", "Event Markets" }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Pop-ups, Bitcoin conferences, and local vendor markets synced with NIP-52 Calendar & Maps (kinds 30409 / 3841 / 30410)."
                        }
                    }
                    if has_signer {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| {
                                form_error.set(None);
                                create_open.set(true);
                            },
                            PlusIcon { class: "w-3.5 h-3.5" }
                            "Host Event Market"
                        }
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
                            "Organize a local farmers market, conference vendor hall, or meetup pop-up with verified Nostr merchants and booth pickup."
                        }
                        if has_signer {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground cursor-pointer",
                                onclick: move |_| create_open.set(true),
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

            // Host Event Market Modal
            Modal {
                open: create_open,
                size: ModalSize::Md,
                on_close: Some(EventHandler::new(move |_| create_open.set(false))),
                div { class: "bg-card text-foreground rounded-2xl overflow-hidden max-h-[88vh] flex flex-col",
                    div { class: "px-5 py-4 border-b border-border flex items-center justify-between",
                        div {
                            DialogTitle { class: "text-base font-bold", "Host an Event Market" }
                            DialogDescription { class: "text-xs text-muted-foreground mt-0.5",
                                "Creates a NIP-52 Calendar event + Kind-30409 Event Market vendor roster."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "p-1.5 rounded-lg hover:bg-accent cursor-pointer",
                            onclick: move |_| create_open.set(false),
                            CloseIcon { class: "w-4 h-4" }
                        }
                    }

                    div { class: "p-5 overflow-y-auto scrollbar-styled space-y-3.5 text-xs",
                        if let Some(ref err) = *form_error.read() {
                            div { class: "p-3 rounded-xl bg-destructive/10 text-destructive border border-destructive/30",
                                "{err}"
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "font-semibold text-foreground", "Event Name *" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                                placeholder: "e.g., Austin Bitcoin Farmers Market",
                                value: "{form_title}",
                                oninput: move |e| form_title.set(e.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "font-semibold text-foreground", "Short Summary" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                                placeholder: "Local artisans, coffee, hardware wallets, and live demos",
                                value: "{form_summary}",
                                oninput: move |e| form_summary.set(e.value()),
                            }
                        }
                        div { class: "grid grid-cols-2 gap-3",
                            div { class: "space-y-1",
                                label { class: "font-semibold text-foreground", "Starts in (days from now)" }
                                input {
                                    r#type: "number",
                                    min: "0",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                                    value: "{form_days_from_now}",
                                    oninput: move |e| form_days_from_now.set(e.value()),
                                }
                            }
                            div { class: "space-y-1",
                                label { class: "font-semibold text-foreground", "Duration (hours)" }
                                input {
                                    r#type: "number",
                                    min: "1",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                                    value: "{form_duration_hours}",
                                    oninput: move |e| form_duration_hours.set(e.value()),
                                }
                            }
                        }
                        div { class: "grid grid-cols-2 gap-3",
                            div { class: "space-y-1",
                                label { class: "font-semibold text-foreground", "Venue / City" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                                    placeholder: "Venue address or city",
                                    value: "{form_location}",
                                    oninput: move |e| form_location.set(e.value()),
                                }
                            }
                            div { class: "space-y-1",
                                label { class: "font-semibold text-foreground", "Geohash (optional)" }
                                input {
                                    r#type: "text",
                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm font-mono",
                                    placeholder: "e.g., 9v6k",
                                    value: "{form_geohash}",
                                    oninput: move |e| form_geohash.set(e.value()),
                                }
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "font-semibold text-foreground", "Pickup Instructions" }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                                placeholder: "Show your order ID at the vendor's booth",
                                value: "{form_pickup}",
                                oninput: move |e| form_pickup.set(e.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "font-semibold text-foreground", "Banner Image URL (optional)" }
                            input {
                                r#type: "url",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm",
                                placeholder: "https://...",
                                value: "{form_banner}",
                                oninput: move |e| form_banner.set(e.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "font-semibold text-foreground", "Invited Merchant npubs / hex pubkeys (comma-separated)" }
                            textarea {
                                class: "w-full h-16 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono resize-none",
                                placeholder: "npub1..., npub1... (you are automatically included)",
                                value: "{form_merchants_raw}",
                                oninput: move |e| form_merchants_raw.set(e.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "font-semibold text-foreground", "Description" }
                            textarea {
                                class: "w-full h-20 px-3 py-2 rounded-xl border border-border bg-background text-sm resize-y",
                                placeholder: "Schedule notes, parking, booth map info...",
                                value: "{form_description}",
                                oninput: move |e| form_description.set(e.value()),
                            }
                        }
                    }

                    div { class: "px-5 py-3.5 border-t border-border flex items-center justify-end gap-2",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-xl text-xs font-medium border border-border hover:bg-accent cursor-pointer",
                            onclick: move |_| create_open.set(false),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            disabled: *form_saving.read() || form_title.read().trim().is_empty(),
                            class: "px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                            onclick: move |_| {
                                let days = form_days_from_now.read().trim().parse::<u64>().unwrap_or(7);
                                let hours = form_duration_hours.read().trim().parse::<u64>().unwrap_or(6).max(1);
                                let now_ts = crate::platform::timestamp::now_secs();
                                let start_ts = now_ts.saturating_add(days.saturating_mul(86_400));
                                let end_ts = start_ts.saturating_add(hours.saturating_mul(3600));
                                let merchant_pks: Vec<String> = form_merchants_raw
                                    .read()
                                    .split([',', '\n', ' '])
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .filter_map(|s| {
                                        PublicKey::from_bech32(s)
                                            .or_else(|_| PublicKey::from_hex(s))
                                            .ok()
                                            .map(|pk| pk.to_hex())
                                    })
                                    .collect();
                                let banner_opt = {
                                    let b = form_banner.read().trim().to_string();
                                    (!b.is_empty()).then_some(b)
                                };
                                let gh_opt = {
                                    let g = form_geohash.read().trim().to_ascii_lowercase();
                                    (!g.is_empty()).then_some(g)
                                };
                                let payload = shop_store::EventMarketFormData {
                                    title: form_title.read().clone(),
                                    summary: form_summary.read().clone(),
                                    description: form_description.read().clone(),
                                    banner: banner_opt,
                                    location: form_location.read().clone(),
                                    geohash: gh_opt,
                                    pickup_instructions: form_pickup.read().clone(),
                                    start_timestamp: start_ts,
                                    end_timestamp: end_ts,
                                    merchant_pubkeys: merchant_pks,
                                    topics: vec!["event-market".to_string()],
                                };
                                form_saving.set(true);
                                form_error.set(None);
                                spawn(async move {
                                    match shop_store::publish_event_market(payload).await {
                                        Ok(naddr) => {
                                            create_open.set(false);
                                            if !naddr.is_empty() {
                                                navigator.push(Route::ShopEventDetail { naddr });
                                            }
                                        }
                                        Err(e) => form_error.set(Some(e)),
                                    }
                                    form_saving.set(false);
                                });
                            },
                            if *form_saving.read() { "Publishing..." } else { "Publish Event Market" }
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
    let org_name = profiles::get_profile_tracked(&org_pk)
        .and_then(|p| p.display_name.or(p.name))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&org_pk));
    let verified_count = bundle.authorized_merchants.len();
    let total_invited = bundle.roster.merchant_pubkeys.len();

    rsx! {
        Link {
            to: Route::ShopEventDetail { naddr: bundle.roster.naddr.clone() },
            class: "group rounded-2xl border border-border/80 bg-card hover:border-primary/50 hover:shadow-md overflow-hidden flex flex-col transition",
            if let Some(ref banner) = bundle.roster.banner {
                div { class: "aspect-[3/1] bg-muted/40 overflow-hidden",
                    ResilientImage {
                        url: banner.clone(),
                        alt: bundle.roster.title.clone(),
                        class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                    }
                }
            }
            div { class: "p-4 space-y-2.5 flex-1 flex flex-col",
                div { class: "flex items-center justify-between gap-2",
                    span { class: if live {
                        "px-2.5 py-0.5 rounded-full text-[11px] font-bold bg-emerald-500/15 text-emerald-600 dark:text-emerald-300"
                    } else if upcoming {
                        "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-primary/12 text-primary"
                    } else {
                        "px-2.5 py-0.5 rounded-full text-[11px] font-medium bg-muted text-muted-foreground"
                    },
                        if live { "Live Now" } else if upcoming { "Upcoming" } else { "Past" }
                    }
                    span { class: "inline-flex items-center gap-1 text-xs text-muted-foreground",
                        UsersIcon { class: "w-3.5 h-3.5" }
                        if verified_count > 0 {
                            "{verified_count} verified"
                        } else {
                            "{total_invited} vendors"
                        }
                    }
                }

                h3 { class: "text-base font-bold text-foreground group-hover:text-primary transition line-clamp-1",
                    "{bundle.roster.title}"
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
                        WotAuthorCue { author_pubkey: org_pk }
                    }
                }
            }
        }
    }
}
