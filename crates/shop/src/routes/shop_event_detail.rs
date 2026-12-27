//! Event Market Detail Storefront (`/marketplace/events/:naddr`).
//!
//! Open Markets v2 Event Market workspace featuring:
//! - Compact Back `ShopHeader`, event banner, multi-date occurrence switcher,
//!   venue location + Maps link, organizer `WotAuthorCue` + `Nip05Badge`, 1-tap NIP-52 RSVP
//! - **Organizer v2 Authorization DAG Panel**: Inspects `EventAuthReductionState`
//!   (`Active (seq N)` / `Revoked (seq N)` / `Conflicting` / `Missing Parent` / `Deleted`)
//!   for every roster merchant and publishes organizer-signed `seq`-chained `kind 3841` grants/revocations
//! - **Merchant `30410` Assignment Panel**: Enforces Open Markets v2 suitability checks
//!   (`is_assignment_product_suitable`) with inline reasons and optional event stock
//! - **Buyer Event Catalog Grid**: Booth/handoff badges + direct **"Add for Pickup"** checkout

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    CalendarDaysIcon, CheckCircleIcon, MapPinIcon, ShoppingBagIcon, UsersIcon,
};
use crate::components::shop::{PriceDisplay, ProductCardSkeleton};
use crate::components::{Nip05Badge, ResilientImage, WotAuthorCue};
use crate::hooks::use_stale_guard;
use crate::routes::MapQuery;
use crate::stores::{auth_store, nostr_client, profiles, shop_store};
use crate::utils::format::format_npub_short;
use crate::utils::nip99::{Product, ProductType};
use dioxus::prelude::*;
use nostr::prelude::{EventBuilder, Kind, Tag, ToBech32};
use nostrblue_protocol::nip52::KIND_CALENDAR_RSVP;
use nostrblue_protocol::nip99_commerce::{
    is_assignment_product_suitable, EventAssignmentInventory, EventAuthReductionState,
    EventFulfillmentMethod, EventMarketAuthState, EventPickupHandoffMode, EventRosterMerchant,
};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::HashMap;
use std::time::Duration;

fn format_ts(ts: u64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts as i64, 0)
        .map(|dt| dt.format("%a, %b %d · %H:%M UTC").to_string())
        .unwrap_or_else(|| "Scheduled".to_string())
}

fn auth_state_badge(state: Option<&EventAuthReductionState>) -> (String, &'static str) {
    match state {
        Some(EventAuthReductionState::Active { seq, .. }) => (
            format!("Authorized (seq {seq})"),
            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
        ),
        Some(EventAuthReductionState::Revoked { seq, .. }) => (
            format!("Revoked (seq {seq})"),
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
        ),
        Some(EventAuthReductionState::Conflicting { .. }) => (
            "Conflicting DAG Fork".to_string(),
            "bg-destructive/15 text-destructive",
        ),
        Some(EventAuthReductionState::MissingParent { .. }) => (
            "Missing Parent".to_string(),
            "bg-amber-500/15 text-amber-700 dark:text-amber-300",
        ),
        Some(EventAuthReductionState::Deleted { .. })
        | Some(EventAuthReductionState::DeletedUnknown) => (
            "Deleted".to_string(),
            "bg-muted text-muted-foreground",
        ),
        Some(EventAuthReductionState::Malformed { .. }) => (
            "Malformed".to_string(),
            "bg-destructive/15 text-destructive",
        ),
        Some(EventAuthReductionState::Missing) | None => (
            "Pending Auth".to_string(),
            "bg-muted text-muted-foreground",
        ),
    }
}

fn handoff_badge(mode: EventPickupHandoffMode) -> (&'static str, &'static str) {
    match mode {
        EventPickupHandoffMode::MerchantPresent => (
            "Vendor Booth",
            "bg-primary/10 text-primary",
        ),
        EventPickupHandoffMode::OrganizerHandoff => (
            "Organizer Handoff",
            "bg-amber-500/12 text-amber-700 dark:text-amber-300",
        ),
    }
}

#[component]
pub fn ShopEventDetail(naddr: String) -> Element {
    let toast = consume_toast();
    let mut bundle = use_signal(|| Option::<shop_store::EventMarketBundle>::None);
    let mut event_products = use_signal(Vec::<Product>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| Option::<String>::None);
    let mut selected_occ_coord = use_signal(|| Option::<String>::None);
    let mut selected_merchant = use_signal(|| Option::<String>::None);
    let mut rsvp_status = use_signal(|| Option::<String>::None);
    let mut rsvp_busy = use_signal(|| false);
    let mut auth_busy_pk = use_signal(|| Option::<String>::None);
    let mut assign_panel_open = use_signal(|| false);
    let mut assigning_coord = use_signal(|| Option::<String>::None);
    let mut tracked_qty_by_coord = use_signal(HashMap::<String, String>::new);
    let reload_guard = use_stale_guard();
    let load_guard = use_stale_guard();

    let my_pubkey = auth_store::get_pubkey();
    let has_signer = *nostr_client::HAS_SIGNER.read();

    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    let naddr_key = format!("{naddr}:{}", reload_guard.track());
    use_effect(use_reactive((&client_ready, &naddr_key), move |(ready, _)| {
        if !ready {
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        error.set(None);
        let na = naddr.clone();
        spawn(async move {
            spawn(async {
                crate::services::btc_price::ensure_prices_fresh().await;
            });
            match shop_store::fetch_event_market_bundle(&na).await {
                Ok(Some(b)) => {
                    if load_guard.current() != stamp {
                        return;
                    }
                    let now = crate::platform::timestamp::now_secs();
                    if selected_occ_coord.peek().is_none()
                        && let Some(occ) = b.primary_occurrence(now)
                    {
                        selected_occ_coord.set(Some(occ.coordinate.clone()));
                    }
                    let mut pks = b.roster.merchant_pubkeys.clone();
                    pks.push(b.roster.organizer_pubkey.clone());
                    let prefetch = pks.clone();
                    spawn(async move {
                        let _ = profiles::fetch_profiles_batch(prefetch).await;
                    });

                    // Fetch products for authorized merchants (or all invited merchants if auths pending).
                    let vendors: Vec<String> = if !b.authorized_merchants.is_empty() {
                        b.authorized_merchants.iter().cloned().collect()
                    } else {
                        b.roster.merchant_pubkeys.clone()
                    };
                    let mut loaded_prods = Vec::new();
                    for vpk in vendors.into_iter().take(16) {
                        if let Ok(list) = shop_store::fetch_products_by_merchant(&vpk, 40).await {
                            loaded_prods.extend(list);
                        }
                    }
                    if load_guard.current() != stamp {
                        return;
                    }
                    event_products.set(loaded_prods);
                    bundle.set(Some(b));
                    loading.set(false);
                }
                Ok(None) => {
                    if load_guard.current() == stamp {
                        error.set(Some("Event Market not found".to_string()));
                        loading.set(false);
                    }
                }
                Err(e) => {
                    if load_guard.current() == stamp {
                        error.set(Some(e));
                        loading.set(false);
                    }
                }
            }
        });
    }));

    let page_title = bundle
        .read()
        .as_ref()
        .map(|b| b.display_title())
        .unwrap_or_else(|| "Event Market".to_string());

    rsx! {
        document::Title { "{page_title} · Event Markets · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader {
                active_tab: ShopHubTab::Events,
                back_to: Some(crate::route_paths::shop_events().into()),
                compact_title: Some(page_title.clone()),
            }

            div { class: "max-w-6xl mx-auto px-4 py-6 space-y-6",
                if *loading.read() && bundle.read().is_none() {
                    div { class: "space-y-4 animate-pulse",
                        div { class: "h-48 rounded-3xl bg-muted/60" }
                        div { class: "grid grid-cols-2 sm:grid-cols-4 gap-4",
                            for i in 0..4 {
                                ProductCardSkeleton { key: "evp-skel-{i}" }
                            }
                        }
                    }
                } else if let Some(ref err) = *error.read() {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        CalendarDaysIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        p { class: "text-sm font-semibold text-foreground", "{err}" }
                        Link {
                            to: crate::route_paths::shop_events(),
                            class: "inline-flex px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                            "Back to Event Markets"
                        }
                    }
                } else if let Some(b) = bundle.read().clone() {
                    {
                        let now = crate::platform::timestamp::now_secs();
                        let display_title = b.display_title();
                        let active_occ = selected_occ_coord
                            .read()
                            .as_deref()
                            .and_then(|c| b.occurrences.iter().find(|o| o.coordinate == c))
                            .or_else(|| b.primary_occurrence(now))
                            .cloned();
                        let active_occ_coord = active_occ.as_ref().map(|o| o.coordinate.clone());
                        let org_pk = b.roster.organizer_pubkey.clone();
                        let org_prof = profiles::get_profile_tracked(&org_pk);
                        let org_name = org_prof
                            .as_ref()
                            .and_then(|p| p.display_name.as_deref().or(p.name.as_deref()))
                            .filter(|s| !s.trim().is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format_npub_short(&org_pk));
                        let org_nip05 = org_prof.and_then(|p| p.nip05);

                        let is_organizer = my_pubkey
                            .as_deref()
                            .is_some_and(|me| b.roster.organizer_pubkey.eq_ignore_ascii_case(me));
                        let is_invited = my_pubkey.as_deref().is_some_and(|me| {
                            b.roster.merchant_pubkeys.iter().any(|m| m.eq_ignore_ascii_case(me))
                                || b.roster.organizer_pubkey.eq_ignore_ascii_case(me)
                        });
                        let is_authorized = my_pubkey.as_deref().is_some_and(|me| {
                            b.authorized_merchants.iter().any(|m| m.eq_ignore_ascii_case(me))
                        });
                        let is_v2 = b.roster.protocol_version >= 2;

                        // Roster lookup map for booth labels & handoff mode
                        let roster_meta_by_pk: HashMap<String, EventRosterMerchant> = if !b.roster.merchants.is_empty() {
                            b.roster
                                .merchants
                                .iter()
                                .map(|m| (m.pubkey.to_ascii_lowercase(), m.clone()))
                                .collect()
                        } else {
                            b.roster
                                .merchant_pubkeys
                                .iter()
                                .map(|pk| {
                                    (
                                        pk.to_ascii_lowercase(),
                                        EventRosterMerchant {
                                            pubkey: pk.to_ascii_lowercase(),
                                            handoff_mode: EventPickupHandoffMode::MerchantPresent,
                                            assignment_label: None,
                                        },
                                    )
                                })
                                .collect()
                        };

                        // Map explicit kind-30410 assignments for the selected occurrence
                        let mut assignments_by_prod: HashMap<String, &nostrblue_protocol::nip99_commerce::EventMarketAssignment> =
                            HashMap::new();
                        for a in &b.assignments {
                            if active_occ_coord
                                .as_deref()
                                .is_none_or(|c| c == a.occurrence_coordinate)
                            {
                                assignments_by_prod.insert(a.product_coordinate.clone(), a);
                            }
                        }

                        let has_explicit_assignments = !assignments_by_prod.is_empty();
                        let shown_products: Vec<Product> = event_products
                            .read()
                            .iter()
                            .filter(|p| p.is_visible())
                            .filter(|p| {
                                selected_merchant
                                    .read()
                                    .as_deref()
                                    .is_none_or(|m| p.pubkey.eq_ignore_ascii_case(m))
                            })
                            .filter(|p| {
                                !has_explicit_assignments
                                    || assignments_by_prod.contains_key(&p.coordinate)
                            })
                            .cloned()
                            .collect();

                        let roster_coord = b.roster.coordinate.clone();
                        let roster_org = b.roster.organizer_pubkey.clone();
                        let map_query = b
                            .roster
                            .geohash
                            .as_deref()
                            .filter(|g| nostrblue_protocol::places::Bounds::decode(g).is_some())
                            .map(|g| MapQuery::geohash(g).with_label(&display_title))
                            .or_else(|| {
                                b.roster
                                    .location
                                    .as_deref()
                                    .map(|l| MapQuery::search(l).with_label(&display_title))
                            });

                        rsx! {
                            // Event Hero Card
                            section { class: "rounded-3xl border border-border/80 bg-card overflow-hidden",
                                if let Some(ref banner) = b.roster.banner {
                                    div { class: "aspect-[3/1] max-h-60 bg-muted/40 overflow-hidden",
                                        ResilientImage {
                                            url: banner.clone(),
                                            alt: display_title.clone(),
                                            class: "w-full h-full object-cover".to_string(),
                                        }
                                    }
                                }
                                div { class: "p-5 space-y-4",
                                    div { class: "flex flex-wrap items-start justify-between gap-4",
                                        div { class: "space-y-1.5 min-w-0",
                                            div { class: "flex flex-wrap items-center gap-2",
                                                span { class: if b.is_live(now) {
                                                    "px-2.5 py-0.5 rounded-full text-xs font-bold bg-emerald-500/15 text-emerald-600 dark:text-emerald-300"
                                                } else {
                                                    "px-2.5 py-0.5 rounded-full text-xs font-semibold bg-primary/12 text-primary"
                                                },
                                                    if b.is_live(now) { "Live Event Market" } else { "Event Market" }
                                                }
                                                if is_v2 {
                                                    span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-muted text-muted-foreground",
                                                        "Open Markets v2"
                                                    }
                                                }
                                                span { class: "text-xs text-muted-foreground inline-flex items-center gap-1",
                                                    "Hosted by "
                                                    span { class: "font-semibold text-foreground", "{org_name}" }
                                                    if let Some(n05) = org_nip05 {
                                                        Nip05Badge { nip05: n05, pubkey: org_pk.clone() }
                                                    }
                                                    WotAuthorCue { author_pubkey: org_pk.clone() }
                                                }
                                            }
                                            h1 { class: "text-2xl font-bold text-foreground", "{display_title}" }
                                            if let Some(ref desc) = b.roster.summary.as_ref().or(b.roster.description.as_ref()) {
                                                p { class: "text-sm text-muted-foreground max-w-2xl", "{desc}" }
                                            }
                                        }

                                        // 1-Tap NIP-52 RSVP (synced with /calendar)
                                        if has_signer && active_occ_coord.is_some() {
                                            div { class: "flex items-center gap-2 shrink-0",
                                                for (status_val, lbl) in [("accepted", "Going"), ("tentative", "Maybe")] {
                                                    {
                                                        let occ_c = active_occ_coord.clone().unwrap_or_default();
                                                        let org_c = roster_org.clone();
                                                        let is_cur = rsvp_status.read().as_deref() == Some(status_val);
                                                        rsx! {
                                                            button {
                                                                key: "rsvp-{status_val}",
                                                                r#type: "button",
                                                                disabled: *rsvp_busy.read(),
                                                                class: if is_cur {
                                                                    "px-3.5 py-2 rounded-xl text-xs font-semibold bg-emerald-600 text-white cursor-pointer"
                                                                } else {
                                                                    "px-3.5 py-2 rounded-xl text-xs font-semibold border border-border bg-background hover:bg-accent cursor-pointer"
                                                                },
                                                                onclick: move |_| {
                                                                    rsvp_busy.set(true);
                                                                    let occ_c = occ_c.clone();
                                                                    let org_c = org_c.clone();
                                                                    let st = status_val.to_string();
                                                                    let t = toast;
                                                                    spawn(async move {
                                                                        if publish_event_rsvp(&occ_c, &org_c, &st).await.is_ok() {
                                                                            rsvp_status.set(Some(st));
                                                                            t.success(
                                                                                "RSVP saved to Calendar".to_string(),
                                                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                                                            );
                                                                        }
                                                                        rsvp_busy.set(false);
                                                                    });
                                                                },
                                                                "{lbl}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Schedule, Location & Pickup Bar
                                    div { class: "flex flex-wrap items-center gap-4 pt-2 border-t border-border/60 text-xs text-muted-foreground",
                                        if let Some(ref occ) = active_occ {
                                            span { class: "inline-flex items-center gap-1.5 text-foreground font-medium",
                                                CalendarDaysIcon { class: "w-4 h-4 text-primary" }
                                                "{format_ts(occ.start_secs)}"
                                            }
                                        }
                                        if let Some(ref loc) = b.roster.location {
                                            if let Some(q) = map_query {
                                                Link {
                                                    to: crate::route_paths::maps_with_query(&(q)),
                                                    class: "inline-flex items-center gap-1 text-primary font-medium hover:underline",
                                                    MapPinIcon { class: "w-3.5 h-3.5" }
                                                    "{loc} · Map →"
                                                }
                                            } else {
                                                span { class: "inline-flex items-center gap-1",
                                                    MapPinIcon { class: "w-3.5 h-3.5" }
                                                    "{loc}"
                                                }
                                            }
                                        }
                                        if let Some(ref pickup) = b.roster.pickup_instructions {
                                            span { class: "px-2.5 py-0.5 rounded-full bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 font-medium",
                                                "Pickup: {pickup}"
                                            }
                                        }
                                        if let Some(ref fee) = b.roster.organizer_fee
                                            && fee.state.eq_ignore_ascii_case("active")
                                        {
                                            {
                                                let fee_label = if let Some(bps) = fee.fee_bps {
                                                    format!("Organizer fee: {:.2}%", bps as f64 / 100.0)
                                                } else if let Some(flat) = fee.flat_sats {
                                                    format!("Organizer fee: {flat} sats")
                                                } else {
                                                    "Organizer fee applies".to_string()
                                                };
                                                rsx! {
                                                    span { class: "px-2.5 py-0.5 rounded-full bg-muted text-foreground font-medium",
                                                        "{fee_label}"
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Multi-date occurrence switcher (for kind 31924 series)
                                    if b.occurrences.len() > 1 {
                                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pt-1",
                                            for occ in b.occurrences.iter() {
                                                {
                                                    let c = occ.coordinate.clone();
                                                    let active = active_occ_coord.as_deref() == Some(c.as_str());
                                                    rsx! {
                                                        button {
                                                            key: "occ-{c}",
                                                            r#type: "button",
                                                            class: if active {
                                                                "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer"
                                                            } else {
                                                                "px-3 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground shrink-0 cursor-pointer"
                                                            },
                                                            onclick: move |_| selected_occ_coord.set(Some(c.clone())),
                                                            "{format_ts(occ.start_secs)}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Organizer v2 Authorization DAG Control Panel (`seq`-chained kind 3841)
                            if has_signer && is_organizer {
                                section { class: "rounded-2xl border border-amber-500/30 bg-amber-500/5 p-4 space-y-3",
                                    div { class: "flex flex-wrap items-center justify-between gap-2",
                                        div {
                                            h2 { class: "text-sm font-bold text-foreground",
                                                "Organizer Vendor Authorization DAG (v2 Kind 3841)"
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "Grant or revoke sequenced organizer-signed authorizations (`seq = 0`, causal parents) for each roster vendor."
                                            }
                                        }
                                    }
                                    div { class: "space-y-2",
                                        for pk in b.roster.merchant_pubkeys.iter() {
                                            {
                                                let m_lower = pk.to_ascii_lowercase();
                                                let m_name = profiles::get_profile_tracked(pk)
                                                    .and_then(|p| p.display_name.or(p.name))
                                                    .filter(|s| !s.trim().is_empty())
                                                    .unwrap_or_else(|| format_npub_short(pk));
                                                let st = b.auth_states.get(&m_lower);
                                                let (st_lbl, st_cls) = auth_state_badge(st);
                                                let is_act = st.is_some_and(EventAuthReductionState::is_active);
                                                let next_state = if is_act {
                                                    EventMarketAuthState::Revoked
                                                } else {
                                                    EventMarketAuthState::Active
                                                };
                                                let (next_seq, _) = b.next_auth_dag_cursor(&m_lower);
                                                let meta = roster_meta_by_pk.get(&m_lower);
                                                let (h_lbl, h_cls) = handoff_badge(
                                                    meta.map(|m| m.handoff_mode).unwrap_or_default(),
                                                );
                                                let booth = meta.and_then(|m| m.assignment_label.clone());
                                                let busy_this = auth_busy_pk.read().as_deref() == Some(m_lower.as_str());
                                                let b_clone = b.clone();
                                                let m_clone = m_lower.clone();
                                                rsx! {
                                                    div {
                                                        key: "org-auth-{m_lower}",
                                                        class: "p-3 rounded-xl bg-background border border-border/70 flex flex-wrap items-center justify-between gap-2 text-xs",
                                                        div { class: "flex flex-wrap items-center gap-2 min-w-0",
                                                            span { class: "font-semibold text-foreground", "{m_name}" }
                                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold {h_cls}", "{h_lbl}" }
                                                            if let Some(ref bl) = booth {
                                                                span { class: "px-2 py-0.5 rounded-full text-[10px] font-medium bg-muted text-muted-foreground", "{bl}" }
                                                            }
                                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold {st_cls}", "{st_lbl}" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            disabled: busy_this,
                                                            class: if is_act {
                                                                "px-3 py-1.5 rounded-lg font-semibold border border-border bg-card hover:bg-destructive/10 hover:text-destructive cursor-pointer"
                                                            } else {
                                                                "px-3 py-1.5 rounded-lg font-semibold bg-emerald-600 text-white hover:bg-emerald-700 cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                let b_for_call = b_clone.clone();
                                                                let m_for_call = m_clone.clone();
                                                                let t = toast;
                                                                auth_busy_pk.set(Some(m_for_call.clone()));
                                                                spawn(async move {
                                                                    match shop_store::publish_event_market_authorization_v2(
                                                                        &b_for_call,
                                                                        &m_for_call,
                                                                        next_state,
                                                                    ).await {
                                                                        Ok(()) => {
                                                                            t.success(
                                                                                format!(
                                                                                    "Published v2 {} (seq {next_seq})",
                                                                                    next_state.as_str()
                                                                                ),
                                                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                                                            );
                                                                            reload_guard.bump();
                                                                        }
                                                                        Err(e) => {
                                                                            t.error(
                                                                                e,
                                                                                ToastOptions::new().duration(Duration::from_secs(4)),
                                                                            );
                                                                        }
                                                                    }
                                                                    auth_busy_pk.set(None);
                                                                });
                                                            },
                                                            if busy_this {
                                                                "Signing..."
                                                            } else if is_act {
                                                                "Revoke (seq {next_seq})"
                                                            } else {
                                                                "Authorize (seq {next_seq})"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Merchant Participation & Kind-30410 Assignment Controls
                            if has_signer && is_invited {
                                section { class: "rounded-2xl border border-primary/30 bg-primary/5 p-4 space-y-3",
                                    div { class: "flex flex-wrap items-center justify-between gap-3",
                                        div {
                                            h2 { class: "text-sm font-bold text-foreground",
                                                "Vendor Participation Controls"
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                if is_authorized {
                                                    "You are authorized for this Event Market. Assign eligible physical products below for booth pickup."
                                                } else if is_v2 {
                                                    "You are on the v2 vendor roster. Once the organizer signs your kind-3841 authorization, you can assign products for pickup."
                                                } else {
                                                    "You were invited to sell at this Event Market. Authorize participation (kind 3841) so shoppers see your booth."
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2",
                                            // Legacy v1 self-auth button when roster is v1
                                            if !is_v2 {
                                                {
                                                    let rc = roster_coord.clone();
                                                    let ro = roster_org.clone();
                                                    let next_state = if is_authorized {
                                                        EventMarketAuthState::Revoked
                                                    } else {
                                                        EventMarketAuthState::Active
                                                    };
                                                    let busy_self = auth_busy_pk.read().as_deref() == Some("self");
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            disabled: busy_self,
                                                            class: if is_authorized {
                                                                "px-3 py-1.5 rounded-xl text-xs font-semibold border border-border bg-background hover:bg-accent cursor-pointer"
                                                            } else {
                                                                "px-3.5 py-1.5 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-700 cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                auth_busy_pk.set(Some("self".to_string()));
                                                                let rc = rc.clone();
                                                                let ro = ro.clone();
                                                                spawn(async move {
                                                                    let _ = shop_store::publish_event_market_authorization(&rc, &ro, next_state).await;
                                                                    auth_busy_pk.set(None);
                                                                    reload_guard.bump();
                                                                });
                                                            },
                                                            if busy_self {
                                                                "Updating..."
                                                            } else if is_authorized {
                                                                "Revoke Participation"
                                                            } else {
                                                                "Accept & Authorize Booth"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if is_authorized && active_occ_coord.is_some() {
                                                button {
                                                    r#type: "button",
                                                    class: "px-3 py-1.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer",
                                                    onclick: move |_| {
                                                        let next = !*assign_panel_open.peek();
                                                        assign_panel_open.set(next);
                                                        if next {
                                                            spawn(async move {
                                                                let _ = shop_store::fetch_my_products().await;
                                                            });
                                                        }
                                                    },
                                                    if *assign_panel_open.read() { "Hide My Products" } else { "Assign Products (30410)" }
                                                }
                                            }
                                        }
                                    }

                                    if *assign_panel_open.read() && is_authorized {
                                        {
                                            let my_prods = shop_store::MY_PRODUCTS.read().clone();
                                            let occ_c = active_occ_coord.clone().unwrap_or_default();
                                            let me_pk = my_pubkey.clone().unwrap_or_default();
                                            rsx! {
                                                div { class: "pt-3 border-t border-border/60 space-y-2",
                                                    if my_prods.is_empty() {
                                                        p { class: "text-xs text-muted-foreground", "List a product in Seller Studio first to assign it to this event." }
                                                    } else {
                                                        for mp in my_prods.iter() {
                                                            {
                                                                let assigned = assignments_by_prod.contains_key(&mp.coordinate);
                                                                let p_coord = mp.coordinate.clone();
                                                                let rc = roster_coord.clone();
                                                                let oc = occ_c.clone();
                                                                let mpk = me_pk.clone();
                                                                let busy_this = assigning_coord.read().as_deref() == Some(p_coord.as_str());
                                                                let qty_str = tracked_qty_by_coord
                                                                    .read()
                                                                    .get(&p_coord)
                                                                    .cloned()
                                                                    .unwrap_or_default();
                                                                let parsed_qty = qty_str.trim().parse::<u32>().ok();
                                                                let inv = match parsed_qty {
                                                                    Some(q) => EventAssignmentInventory::Tracked(q),
                                                                    None => EventAssignmentInventory::Untracked,
                                                                };
                                                                let parent_is_var = mp
                                                                    .parent_product
                                                                    .as_deref()
                                                                    .is_some_and(|pp| {
                                                                        my_prods.iter().any(|x| {
                                                                            x.coordinate.eq_ignore_ascii_case(pp)
                                                                                && x.product_type == ProductType::Variable
                                                                        })
                                                                    });
                                                                let suitability = is_assignment_product_suitable(
                                                                    mp.product_type.as_str(),
                                                                    mp.format.is_digital(),
                                                                    mp.stock,
                                                                    parent_is_var,
                                                                    inv,
                                                                    &[EventFulfillmentMethod::Pickup],
                                                                );
                                                                let coord_for_qty = p_coord.clone();
                                                                rsx! {
                                                                    div {
                                                                        key: "asg-{mp.coordinate}",
                                                                        class: "flex flex-wrap items-center justify-between gap-2 p-2.5 rounded-xl bg-background border border-border/70 text-xs",
                                                                        div { class: "min-w-0 flex-1 space-y-0.5",
                                                                            p { class: "font-medium text-foreground truncate", "{mp.title}" }
                                                                            if let Err(ref reason) = suitability {
                                                                                p { class: "text-[11px] text-amber-600 dark:text-amber-400", "{reason}" }
                                                                            }
                                                                        }
                                                                        div { class: "flex items-center gap-2 shrink-0",
                                                                            if !assigned && suitability.is_ok() {
                                                                                input {
                                                                                    r#type: "number",
                                                                                    min: "1",
                                                                                    placeholder: "Qty (opt)",
                                                                                    class: "w-20 px-2 py-1 rounded-lg border border-border bg-background text-xs font-mono",
                                                                                    value: "{qty_str}",
                                                                                    oninput: move |e| {
                                                                                        tracked_qty_by_coord
                                                                                            .write()
                                                                                            .insert(coord_for_qty.clone(), e.value());
                                                                                    },
                                                                                }
                                                                            }
                                                                            button {
                                                                                r#type: "button",
                                                                                disabled: busy_this || (!assigned && suitability.is_err()),
                                                                                class: if assigned {
                                                                                    "px-2.5 py-1 rounded-lg font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 cursor-pointer shrink-0"
                                                                                } else {
                                                                                    "px-2.5 py-1 rounded-lg font-semibold bg-primary text-primary-foreground disabled:opacity-40 cursor-pointer shrink-0"
                                                                                },
                                                                                onclick: move |_| {
                                                                                    assigning_coord.set(Some(p_coord.clone()));
                                                                                    let rc = rc.clone();
                                                                                    let oc = oc.clone();
                                                                                    let pc = p_coord.clone();
                                                                                    let mpk = mpk.clone();
                                                                                    let t = toast;
                                                                                    spawn(async move {
                                                                                        match shop_store::publish_event_market_product_assignment(
                                                                                            &rc,
                                                                                            &oc,
                                                                                            &pc,
                                                                                            &mpk,
                                                                                            !assigned,
                                                                                            parsed_qty,
                                                                                            vec![EventFulfillmentMethod::Pickup],
                                                                                        ).await {
                                                                                            Ok(()) => {
                                                                                                reload_guard.bump();
                                                                                            }
                                                                                            Err(e) => t.error(
                                                                                                e,
                                                                                                ToastOptions::new().duration(Duration::from_secs(4)),
                                                                                            ),
                                                                                        }
                                                                                        assigning_coord.set(None);
                                                                                    });
                                                                                },
                                                                                if busy_this {
                                                                                    "Saving..."
                                                                                } else if assigned {
                                                                                    "Assigned (Remove)"
                                                                                } else {
                                                                                    "Assign for Pickup"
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
                                    }
                                }
                            }

                            // Participating Vendors Filter Strip
                            div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-1",
                                span { class: "inline-flex items-center gap-1 text-xs font-semibold text-muted-foreground mr-1 shrink-0",
                                    UsersIcon { class: "w-3.5 h-3.5" }
                                    "Vendors:"
                                }
                                button {
                                    r#type: "button",
                                    class: if selected_merchant.read().is_none() {
                                        "px-3 py-1 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 cursor-pointer"
                                    } else {
                                        "px-3 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground shrink-0 cursor-pointer"
                                    },
                                    onclick: move |_| selected_merchant.set(None),
                                    "All"
                                }
                                for pk in b.roster.merchant_pubkeys.iter() {
                                    {
                                        let m_pk = pk.clone();
                                        let m_lower = pk.to_ascii_lowercase();
                                        let verified = b.authorized_merchants.contains(&m_lower)
                                            || b.authorized_merchants.contains(pk);
                                        let name = profiles::get_profile_tracked(pk)
                                            .and_then(|p| p.display_name.or(p.name))
                                            .filter(|s| !s.trim().is_empty())
                                            .unwrap_or_else(|| format_npub_short(pk));
                                        let booth = roster_meta_by_pk
                                            .get(&m_lower)
                                            .and_then(|m| m.assignment_label.clone());
                                        let active = selected_merchant
                                            .read()
                                            .as_deref()
                                            .is_some_and(|s| s.eq_ignore_ascii_case(&m_pk));
                                        rsx! {
                                            button {
                                                key: "v-{pk}",
                                                r#type: "button",
                                                class: if active {
                                                    "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer"
                                                } else {
                                                    "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground shrink-0 cursor-pointer"
                                                },
                                                onclick: move |_| selected_merchant.set(Some(m_pk.clone())),
                                                if verified {
                                                    CheckCircleIcon { class: "w-3 h-3 text-emerald-500" }
                                                }
                                                "{name}"
                                                if let Some(ref bl) = booth {
                                                    span { class: "opacity-75", "· {bl}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Event Catalog Grid (with direct Pickup Cart integration)
                            if shown_products.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                    ShoppingBagIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                    p { class: "text-sm font-semibold text-foreground", "No event products listed yet" }
                                    p { class: "text-xs text-muted-foreground", "Authorized vendors can assign products to this event occurrence for booth pickup." }
                                }
                            } else {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                                    for prod in shown_products.iter() {
                                        {
                                            let assignment = assignments_by_prod.get(&prod.coordinate).copied();
                                            let event_stock_badge = assignment.and_then(|a| match a.inventory {
                                                EventAssignmentInventory::Tracked(q) => Some(format!("{q} at event")),
                                                EventAssignmentInventory::Untracked => None,
                                            });
                                            let p_for_pickup = prod.clone();
                                            let m_coord = roster_coord.clone();
                                            let o_coord = active_occ_coord.clone();
                                            let allow_pickup_add =
                                                !prod.format.is_digital() || cfg!(feature = "direct_digital_payments");
                                            let img = prod.images.first().map(|i| i.url.clone());
                                            let npub = nostr::key::PublicKey::from_hex(&prod.pubkey)
                                                .ok()
                                                .and_then(|pk| pk.to_bech32().ok())
                                                .unwrap_or_else(|| prod.pubkey.clone());
                                            let vname = profiles::get_profile_tracked(&prod.pubkey)
                                                .and_then(|p| p.display_name.or(p.name))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| format_npub_short(&prod.pubkey));
                                            let meta = roster_meta_by_pk.get(&prod.pubkey.to_ascii_lowercase());
                                            let handoff_lbl = meta
                                                .map(|m| handoff_badge(m.handoff_mode).0)
                                                .unwrap_or("Event Pickup");
                                            rsx! {
                                                article {
                                                    key: "evprod-{prod.coordinate}",
                                                    class: "rounded-2xl border border-border/80 bg-card overflow-hidden flex flex-col",
                                                    Link {
                                                        to: crate::route_paths::shop_product_detail(&(prod.naddr.clone())),
                                                        class: "relative block aspect-[4/5] bg-muted/40 overflow-hidden",
                                                        if let Some(ref url) = img {
                                                            ResilientImage {
                                                                url: url.clone(),
                                                                alt: prod.title.clone(),
                                                                class: "w-full h-full object-cover".to_string(),
                                                            }
                                                        } else {
                                                            div { class: "w-full h-full flex items-center justify-center text-muted-foreground/40",
                                                                ShoppingBagIcon { class: "w-9 h-9" }
                                                            }
                                                        }
                                                        div { class: "absolute top-2 left-2 flex flex-wrap gap-1",
                                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-bold bg-emerald-600/90 text-white",
                                                                "{handoff_lbl}"
                                                            }
                                                            if let Some(ref qty_lbl) = event_stock_badge {
                                                                span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-background/90 text-foreground",
                                                                    "{qty_lbl}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                    div { class: "p-3 flex-1 flex flex-col gap-2",
                                                        Link {
                                                            to: crate::route_paths::shop_product_detail(&(prod.naddr.clone())),
                                                            class: "text-sm font-semibold text-foreground line-clamp-2 hover:text-primary",
                                                            "{prod.title}"
                                                        }
                                                        PriceDisplay {
                                                            price: prod.price.clone(),
                                                            compact: true,
                                                        }
                                                        Link {
                                                            to: crate::route_paths::shop_storefront(&(npub)),
                                                            class: "text-[11px] text-muted-foreground hover:text-foreground truncate",
                                                            "{vname}"
                                                        }
                                                        if allow_pickup_add {
                                                            button {
                                                                r#type: "button",
                                                                class: "mt-auto w-full py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    shop_store::add_to_cart_with_context(
                                                                        p_for_pickup.clone(),
                                                                        1,
                                                                        Some(m_coord.clone()),
                                                                        o_coord.clone(),
                                                                        Some("pickup".to_string()),
                                                                    );
                                                                    toast.success(
                                                                        "Added for Event Pickup".to_string(),
                                                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                                                    );
                                                                },
                                                                "Add for Pickup"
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
                }
            }
        }
    }
}

async fn publish_event_rsvp(
    occurrence_coordinate: &str,
    organizer_pubkey: &str,
    status: &str,
) -> Result<(), String> {
    let mut tags = vec![
        Tag::identifier(format!("rsvp-{occurrence_coordinate}")),
        Tag::custom("a", vec![occurrence_coordinate.to_string()]),
        Tag::custom("status", vec![status.to_string()]),
        Tag::custom(
            "fb",
            vec![if status == "accepted" { "busy" } else { "free" }.to_string()],
        ),
    ];
    if let Ok(pk) = nostr::key::PublicKey::from_hex(organizer_pubkey) {
        tags.push(Tag::public_key(pk));
    }
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Custom(KIND_CALENDAR_RSVP), "").tags(tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to publish RSVP: {e}"))?;
    Ok(())
}
