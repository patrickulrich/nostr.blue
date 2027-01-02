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
    is_assignment_product_suitable_for_handoff, is_valid_fee_lightning_address,
    EventAssignmentInventory, EventAuthReductionState, EventFulfillmentMethod,
    EventMarketAuthState, EventMarketOrganizerFee, EventMarketRoster, EventMarketStatus,
    EventPickupHandoffMode, EventRosterMerchant,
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

fn format_fee_summary(fee: &EventMarketOrganizerFee, now: u64) -> String {
    let bps = fee.fee_bps.unwrap_or(0);
    let min_sats = fee.min_fee_sats.unwrap_or(0);
    let mut parts = Vec::new();
    if bps > 0 {
        parts.push(format!("{:.2}% ({bps} bps)", bps as f64 / 100.0));
    }
    if min_sats > 0 {
        parts.push(format!("min {min_sats} sats"));
    }
    let rate = if parts.is_empty() {
        "active".to_string()
    } else {
        parts.join(" · ")
    };
    let mut summary = format!("Organizer fee: {rate}");
    if let Some(ref addr) = fee.lightning_address {
        summary.push_str(&format!(" → {addr}"));
    }
    if let Some(exp) = fee.expires_at {
        if now >= exp {
            summary.push_str(&format!(" (expired {})", format_ts(exp)));
        } else {
            summary.push_str(&format!(" (until {})", format_ts(exp)));
        }
    }
    summary
}

/// Compute the fail-closed Add-to-Cart block reason for an Event Market product (`P1-40`).
/// Active organizer fees with a valid Lightning address are UNLOCKED for split-fee checkout,
/// while malformed, expired, future-dated, or missing-address fee terms remain blocked fail-closed.
#[allow(clippy::too_many_arguments)]
fn compute_event_add_block_reason(
    roster: &EventMarketRoster,
    now: u64,
    occ_active: bool,
    fulfillment_mode_str: &str,
    is_org_handoff: bool,
    organizer_has_dm_inbox: bool,
    stock_exhausted: bool,
) -> Option<&'static str> {
    if roster.organizer_fee_malformed {
        return Some("Fee metadata invalid");
    }
    if roster.created_at > now {
        return Some("Roster timestamp in future");
    }
    if let Some(ref fee) = roster.organizer_fee
        && fee.is_active()
    {
        if fee.is_expired_at(now) {
            return Some("Event fee expired");
        }
        if fee
            .lightning_address
            .as_deref()
            .is_none_or(|a| !is_valid_fee_lightning_address(a))
        {
            return Some("Organizer fee address missing");
        }
    }
    if roster.status != EventMarketStatus::Open {
        return Some("Market closed");
    }
    if !occ_active {
        return Some("Occurrence ended");
    }
    if fulfillment_mode_str == "pickup" && is_org_handoff && !organizer_has_dm_inbox {
        return Some("Organizer inbox unavailable");
    }
    if stock_exhausted {
        return Some("Event stock limit reached");
    }
    None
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
    let mut fee_editor_open = use_signal(|| false);
    let mut fee_edit_enabled = use_signal(|| false);
    let mut fee_edit_bps = use_signal(|| "250".to_string());
    let mut fee_edit_min_sats = use_signal(|| "500".to_string());
    let mut fee_edit_address = use_signal(String::new);
    let mut fee_edit_expiry_days = use_signal(String::new);
    let mut fee_edit_busy = use_signal(|| false);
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

                    // Fetch products ONLY for organizer-authorized merchants (never fall back
                    // to unapproved/revoked roster entries).
                    let vendors: Vec<String> = b.authorized_merchants.iter().cloned().collect();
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
                        // (keyed by canonical normalized product coordinate).
                        let active_occ_norm = active_occ_coord
                            .as_deref()
                            .map(shop_store::normalize_shop_coord);
                        let mut assignments_by_prod: HashMap<
                            String,
                            &nostrblue_protocol::nip99_commerce::EventMarketAssignment,
                        > = HashMap::new();
                        for a in &b.assignments {
                            if active_occ_norm.as_deref().is_some_and(|c| {
                                shop_store::normalize_shop_coord(&a.occurrence_coordinate) == c
                            }) && b.authorized_merchants.contains(&a.merchant_pubkey)
                            {
                                assignments_by_prod
                                    .insert(shop_store::normalize_shop_coord(&a.product_coordinate), a);
                            }
                        }

                        // Event authority & fee status checks (fail closed; never bypass fees
                        // or fall back to whole-storefront listings when assignments are missing).
                        let market_open = b.roster.status == EventMarketStatus::Open;
                        let occ_active = active_occ.as_ref().is_some_and(|o| o.end_secs > now);
                        let roster_in_future = b.roster.created_at > now;
                        let fee_malformed = b.roster.organizer_fee_malformed;
                        let fee_active_effective = b
                            .roster
                            .organizer_fee
                            .as_ref()
                            .is_some_and(|f| f.is_effective_at(now));
                        let fee_missing_addr = b
                            .roster
                            .organizer_fee
                            .as_ref()
                            .is_some_and(|f| {
                                f.is_active()
                                    && f.lightning_address
                                        .as_deref()
                                        .is_none_or(|a| !is_valid_fee_lightning_address(a))
                            });
                        let fee_expired = b
                            .roster
                            .organizer_fee
                            .as_ref()
                            .is_some_and(|f| f.is_active() && f.is_expired_at(now));
                        let has_organizer_handoff_vendor = roster_meta_by_pk
                            .values()
                            .any(|m| m.handoff_mode == EventPickupHandoffMode::OrganizerHandoff);

                        let all_loaded_products = event_products.read().clone();
                        let shown_products: Vec<Product> = all_loaded_products
                            .iter()
                            .filter(|p| p.is_visible() && p.is_purchasable())
                            .filter(|p| {
                                b.authorized_merchants
                                    .contains(&p.pubkey.to_ascii_lowercase())
                            })
                            .filter(|p| {
                                selected_merchant
                                    .read()
                                    .as_deref()
                                    .is_none_or(|m| p.pubkey.eq_ignore_ascii_case(m))
                            })
                            .filter(|p| {
                                let norm_coord = shop_store::normalize_shop_coord(&p.coordinate);
                                let Some(asg) = assignments_by_prod.get(&norm_coord) else {
                                    return false;
                                };
                                let parent_is_var = p
                                    .parent_product
                                    .as_deref()
                                    .is_some_and(|pp| {
                                        let pp_norm = shop_store::normalize_shop_coord(pp);
                                        all_loaded_products.iter().any(|x| {
                                            shop_store::normalize_shop_coord(&x.coordinate) == pp_norm
                                                && x.pubkey.eq_ignore_ascii_case(&p.pubkey)
                                                && x.product_type == ProductType::Variable
                                        })
                                    });
                                let vendor_handoff = roster_meta_by_pk
                                    .get(&p.pubkey.to_ascii_lowercase())
                                    .map(|m| m.handoff_mode);
                                is_assignment_product_suitable_for_handoff(
                                    p.product_type.as_str(),
                                    p.format.is_digital(),
                                    p.listing_status(),
                                    p.price_evidence_malformed,
                                    p.stock,
                                    parent_is_var,
                                    asg.inventory,
                                    &asg.fulfillment_methods,
                                    asg.stock_pool.as_ref(),
                                    vendor_handoff,
                                )
                                .is_ok()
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
                                        if fee_malformed {
                                            span { class: "px-2.5 py-0.5 rounded-full bg-destructive/15 text-destructive font-semibold",
                                                "Malformed Organizer Fee (checkout blocked)"
                                            }
                                        } else if let Some(ref fee) = b.roster.organizer_fee
                                            && fee.is_active()
                                        {
                                            {
                                                let fee_label = format_fee_summary(fee, now);
                                                let badge_cls = if fee_expired {
                                                    "px-2.5 py-0.5 rounded-full bg-destructive/15 text-destructive font-medium"
                                                } else {
                                                    "px-2.5 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 font-medium"
                                                };
                                                rsx! {
                                                    span { class: "{badge_cls}", "{fee_label}" }
                                                }
                                            }
                                        }
                                        if !market_open {
                                            span { class: "px-2.5 py-0.5 rounded-full bg-destructive/15 text-destructive font-semibold",
                                                "Market Closed"
                                            }
                                        } else if active_occ.is_some() && !occ_active {
                                            span { class: "px-2.5 py-0.5 rounded-full bg-muted text-muted-foreground font-semibold",
                                                "Occurrence Ended"
                                            }
                                        }
                                    }

                                    // Fail-closed organizer fee / readiness advisories
                                    if fee_malformed {
                                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive",
                                            "This Event Market declares a malformed organizer fee tag. Direct cart checkout is blocked fail-closed until the organizer publishes valid fee terms."
                                        }
                                    } else if roster_in_future {
                                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive",
                                            "This Event Market roster has a future created_at timestamp. Checkout is blocked fail-closed until the roster timestamp is current."
                                        }
                                    } else if fee_expired {
                                        div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 px-3.5 py-2.5 text-xs text-amber-700 dark:text-amber-300",
                                            "This Event Market's organizer fee terms have expired. Direct cart checkout is paused until the organizer renews or disables the fee on the roster."
                                        }
                                    } else if fee_missing_addr {
                                        div { class: "rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive",
                                            "This Event Market declares an active organizer fee without a valid Lightning address. Checkout is blocked fail-closed until the organizer configures a payout address."
                                        }
                                    } else if fee_active_effective {
                                        div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 px-3.5 py-2.5 text-xs text-amber-700 dark:text-amber-300",
                                            "An organizer fee applies to this Event Market (max(ceil(subtotal × bps / 10,000), min sats)) and will be settled automatically during split-fee checkout."
                                        }
                                    }
                                    if has_organizer_handoff_vendor && !b.organizer_has_dm_inbox {
                                        div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 px-3.5 py-2.5 text-xs text-amber-700 dark:text-amber-300",
                                            "Organizer has not published NIP-17 DM inbox relays (kind 10050). Organizer Handoff booth pickups are paused until configured."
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
                                                                        Ok(published_seq) => {
                                                                            t.success(
                                                                                format!(
                                                                                    "Published v2 {} (seq {published_seq})",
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

                                    // Organizer Fee Terms Editor (update / renew / disable active fee on v2 30409)
                                    {
                                        let b_for_fee_toggle = b.clone();
                                        let b_for_fee_save = b.clone();
                                        rsx! {
                                            div { class: "pt-3 border-t border-amber-500/20 space-y-2.5",
                                                div { class: "flex flex-wrap items-center justify-between gap-2",
                                                    div {
                                                        h3 { class: "text-xs font-bold text-foreground", "Organizer Fee Terms (v2 Kind 30409)" }
                                                        p { class: "text-[11px] text-muted-foreground", "Update, renew, or disable the organizer fee on a new roster revision." }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-1.5 rounded-lg text-xs font-semibold border border-border bg-card hover:bg-accent cursor-pointer",
                                                        onclick: move |_| {
                                                            let opening = !*fee_editor_open.peek();
                                                            if opening {
                                                                if let Some(ref f) = b_for_fee_toggle.roster.organizer_fee {
                                                                    fee_edit_enabled.set(f.is_active());
                                                                    fee_edit_bps.set(f.fee_bps.unwrap_or(250).to_string());
                                                                    fee_edit_min_sats.set(f.min_fee_sats.unwrap_or(500).to_string());
                                                                    fee_edit_address.set(f.lightning_address.clone().unwrap_or_default());
                                                                    let rem_days = f.expires_at
                                                                        .filter(|&exp| exp > now)
                                                                        .map(|exp| ((exp - now).div_ceil(86_400)).to_string())
                                                                        .unwrap_or_default();
                                                                    fee_edit_expiry_days.set(rem_days);
                                                                } else {
                                                                    fee_edit_enabled.set(false);
                                                                    fee_edit_bps.set("250".to_string());
                                                                    fee_edit_min_sats.set("500".to_string());
                                                                    fee_edit_address.set(String::new());
                                                                    fee_edit_expiry_days.set(String::new());
                                                                }
                                                            }
                                                            fee_editor_open.set(opening);
                                                        },
                                                        if *fee_editor_open.read() { "Close Fee Editor" } else { "Edit Fee Terms" }
                                                    }
                                                }
                                                if *fee_editor_open.read() {
                                                    div { class: "p-3 rounded-xl bg-background border border-border/70 space-y-2.5 text-xs",
                                                        label { class: "inline-flex items-center gap-2 font-medium text-foreground cursor-pointer",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked: *fee_edit_enabled.read(),
                                                                onchange: move |e| fee_edit_enabled.set(e.checked()),
                                                            }
                                                            "Enable organizer split fee"
                                                        }
                                                        if *fee_edit_enabled.read() {
                                                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                                                div { class: "space-y-1",
                                                                    label { class: "text-[11px] text-muted-foreground", "Fee (basis points, 250 = 2.5%)" }
                                                                    input {
                                                                        r#type: "number",
                                                                        min: "0",
                                                                        max: "10000",
                                                                        class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-card text-xs text-foreground",
                                                                        value: "{fee_edit_bps}",
                                                                        oninput: move |e| fee_edit_bps.set(e.value()),
                                                                    }
                                                                }
                                                                div { class: "space-y-1",
                                                                    label { class: "text-[11px] text-muted-foreground", "Minimum fee (sats)" }
                                                                    input {
                                                                        r#type: "number",
                                                                        min: "0",
                                                                        class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-card text-xs text-foreground",
                                                                        value: "{fee_edit_min_sats}",
                                                                        oninput: move |e| fee_edit_min_sats.set(e.value()),
                                                                    }
                                                                }
                                                                div { class: "space-y-1",
                                                                    label { class: "text-[11px] text-muted-foreground", "Organizer Lightning address" }
                                                                    input {
                                                                        r#type: "text",
                                                                        placeholder: "host@example.com",
                                                                        class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-card text-xs text-foreground",
                                                                        value: "{fee_edit_address}",
                                                                        oninput: move |e| fee_edit_address.set(e.value()),
                                                                    }
                                                                }
                                                                div { class: "space-y-1",
                                                                    label { class: "text-[11px] text-muted-foreground", "Expires in days (blank = no expiry)" }
                                                                    input {
                                                                        r#type: "number",
                                                                        min: "1",
                                                                        placeholder: "Optional",
                                                                        class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-card text-xs text-foreground",
                                                                        value: "{fee_edit_expiry_days}",
                                                                        oninput: move |e| fee_edit_expiry_days.set(e.value()),
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        div { class: "flex justify-end",
                                                            button {
                                                                r#type: "button",
                                                                disabled: *fee_edit_busy.read(),
                                                                class: "px-3.5 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                onclick: move |_| {
                                                                    let enabled = *fee_edit_enabled.peek();
                                                                    let bps_raw = fee_edit_bps.peek().trim().to_string();
                                                                    let min_raw = fee_edit_min_sats.peek().trim().to_string();
                                                                    let addr_raw = fee_edit_address.peek().trim().to_string();
                                                                    let exp_raw = fee_edit_expiry_days.peek().trim().to_string();
                                                                    let next_fee = if !enabled {
                                                                        Some(EventMarketOrganizerFee {
                                                                            state: "disabled".to_string(),
                                                                            fee_bps: None,
                                                                            min_fee_sats: None,
                                                                            lightning_address: None,
                                                                            expires_at: None,
                                                                        })
                                                                    } else {
                                                                        let Ok(bps) = bps_raw.parse::<u32>() else {
                                                                            toast.error("Invalid fee basis points".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                            return;
                                                                        };
                                                                        let Ok(min_sats) = min_raw.parse::<u64>() else {
                                                                            toast.error("Invalid minimum fee sats".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                            return;
                                                                        };
                                                                        let expires_at = if exp_raw.is_empty() {
                                                                            None
                                                                        } else {
                                                                            match exp_raw.parse::<u64>().ok().filter(|&d| d > 0) {
                                                                                Some(days) => Some(crate::platform::timestamp::now_secs().saturating_add(days.saturating_mul(86_400))),
                                                                                None => {
                                                                                    toast.error("Expiry days must be a positive integer".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                    return;
                                                                                }
                                                                            }
                                                                        };
                                                                        Some(EventMarketOrganizerFee {
                                                                            state: "active".to_string(),
                                                                            fee_bps: Some(bps),
                                                                            min_fee_sats: Some(min_sats),
                                                                            lightning_address: (!addr_raw.is_empty()).then_some(addr_raw),
                                                                            expires_at,
                                                                        })
                                                                    };
                                                                    let b_call = b_for_fee_save.clone();
                                                                    let t = toast;
                                                                    fee_edit_busy.set(true);
                                                                    spawn(async move {
                                                                        match shop_store::publish_event_market_fee_update(&b_call, next_fee).await {
                                                                            Ok(()) => {
                                                                                t.success(
                                                                                    "Published updated Event Market fee terms".to_string(),
                                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                                );
                                                                                fee_editor_open.set(false);
                                                                                reload_guard.bump();
                                                                            }
                                                                            Err(e) => {
                                                                                t.error(e, ToastOptions::new().duration(Duration::from_secs(4)));
                                                                            }
                                                                        }
                                                                        fee_edit_busy.set(false);
                                                                    });
                                                                },
                                                                if *fee_edit_busy.read() { "Publishing..." } else { "Save Fee Terms" }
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
                                                                let norm_p_coord = shop_store::normalize_shop_coord(&mp.coordinate);
                                                                let existing_asg = assignments_by_prod.get(&norm_p_coord).copied();
                                                                let assigned = existing_asg.is_some();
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
                                                                let prod_methods = if mp.format.is_digital() {
                                                                    vec![EventFulfillmentMethod::Digital]
                                                                } else {
                                                                    vec![EventFulfillmentMethod::Pickup]
                                                                };
                                                                let parent_is_var = mp
                                                                    .parent_product
                                                                    .as_deref()
                                                                    .is_some_and(|pp| {
                                                                        let pp_norm = shop_store::normalize_shop_coord(pp);
                                                                        my_prods.iter().any(|x| {
                                                                            shop_store::normalize_shop_coord(&x.coordinate) == pp_norm
                                                                                && x.product_type == ProductType::Variable
                                                                        })
                                                                    });
                                                                let my_handoff = roster_meta_by_pk
                                                                    .get(&me_pk.to_ascii_lowercase())
                                                                    .map(|m| m.handoff_mode);
                                                                let suitability = is_assignment_product_suitable_for_handoff(
                                                                    mp.product_type.as_str(),
                                                                    mp.format.is_digital(),
                                                                    mp.listing_status(),
                                                                    mp.price_evidence_malformed,
                                                                    mp.stock,
                                                                    parent_is_var,
                                                                    inv,
                                                                    &prod_methods,
                                                                    existing_asg.and_then(|a| a.stock_pool.as_ref()),
                                                                    my_handoff,
                                                                );
                                                                let show_qty_input = !assigned
                                                                    && mp.stock.is_some_and(|s| s > 0)
                                                                    && mp.is_purchasable()
                                                                    && mp.product_type != ProductType::Variable;
                                                                let qty_placeholder = mp
                                                                    .stock
                                                                    .map(|s| format!("Qty (1..={s})"))
                                                                    .unwrap_or_else(|| "Qty".to_string());
                                                                let remove_tracked_marker = existing_asg.and_then(|a| match a.inventory {
                                                                    EventAssignmentInventory::Tracked(_) => Some(0u32),
                                                                    EventAssignmentInventory::Untracked => None,
                                                                });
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
                                                                            if show_qty_input {
                                                                                input {
                                                                                    r#type: "number",
                                                                                    min: "1",
                                                                                    max: "{mp.stock.unwrap_or(1)}",
                                                                                    placeholder: "{qty_placeholder}",
                                                                                    class: "w-24 px-2 py-1 rounded-lg border border-border bg-background text-xs font-mono",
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
                                                                                    let methods = if assigned {
                                                                                        Vec::new()
                                                                                    } else {
                                                                                        prod_methods.clone()
                                                                                    };
                                                                                    let qty_arg = if assigned {
                                                                                        remove_tracked_marker
                                                                                    } else {
                                                                                        parsed_qty
                                                                                    };
                                                                                    let t = toast;
                                                                                    spawn(async move {
                                                                                        match shop_store::publish_event_market_product_assignment(
                                                                                            &rc,
                                                                                            &oc,
                                                                                            &pc,
                                                                                            &mpk,
                                                                                            !assigned,
                                                                                            qty_arg,
                                                                                            methods,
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
                                                                                } else if mp.format.is_digital() {
                                                                                    "Assign Digital"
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

                            // Event Catalog Grid (strictly assigned kind-30410 products with
                            // enforced authority, fee, occurrence expiry, inbox, & tracked stock gates)
                            if shown_products.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                    ShoppingBagIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                    p { class: "text-sm font-semibold text-foreground", "No assigned event products yet" }
                                    p { class: "text-xs text-muted-foreground", "Only explicitly assigned (kind 30410) listings from organizer-authorized vendors appear for this occurrence." }
                                }
                            } else {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                                    for prod in shown_products.iter() {
                                        {
                                            let norm_coord = shop_store::normalize_shop_coord(&prod.coordinate);
                                            let assignment = assignments_by_prod.get(&norm_coord).copied();
                                            let tracked_cap = assignment.and_then(|a| match a.inventory {
                                                EventAssignmentInventory::Tracked(q) => Some(q),
                                                EventAssignmentInventory::Untracked => None,
                                            });
                                            let pool_cap = assignment.and_then(|a| {
                                                a.stock_pool
                                                    .as_ref()
                                                    .filter(|sp| sp.state.eq_ignore_ascii_case("active"))
                                                    .map(|sp| sp.quantity.saturating_sub(sp.imported_quantity))
                                            });
                                            let effective_limit = [prod.stock, tracked_cap, pool_cap]
                                                .into_iter()
                                                .flatten()
                                                .min();
                                            let in_cart_qty: u32 = shop_store::CART_ITEMS
                                                .read()
                                                .iter()
                                                .filter(|ci| {
                                                    shop_store::normalize_shop_coord(&ci.product.coordinate)
                                                        == norm_coord
                                                })
                                                .map(|ci| ci.quantity)
                                                .sum();
                                            let stock_exhausted =
                                                effective_limit.is_some_and(|cap| cap == 0 || in_cart_qty >= cap);
                                            let event_stock_badge = tracked_cap.map(|q| format!("{q} at event"));
                                            let mut p_for_add = prod.clone();
                                            p_for_add.stock = effective_limit;
                                            let m_coord = roster_coord.clone();
                                            let o_coord = active_occ_coord.clone();
                                            let is_digital = prod.format.is_digital();
                                            let fulfillment_mode_str = if is_digital {
                                                "digital"
                                            } else if assignment.is_some_and(|a| {
                                                a.fulfillment_methods.contains(&EventFulfillmentMethod::Pickup)
                                            }) {
                                                "pickup"
                                            } else {
                                                "shipping"
                                            };
                                            let allow_digital_platform =
                                                !is_digital || cfg!(feature = "direct_digital_payments");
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
                                            let is_org_handoff = meta.is_some_and(|m| {
                                                m.handoff_mode == EventPickupHandoffMode::OrganizerHandoff
                                            });
                                            let handoff_lbl = if is_digital {
                                                "Digital"
                                            } else if fulfillment_mode_str == "shipping" {
                                                "Event Shipping"
                                            } else {
                                                meta.map(|m| handoff_badge(m.handoff_mode).0)
                                                    .unwrap_or("Event Pickup")
                                            };
                                            let add_block_reason = compute_event_add_block_reason(
                                                &b.roster,
                                                now,
                                                occ_active,
                                                fulfillment_mode_str,
                                                is_org_handoff,
                                                b.organizer_has_dm_inbox,
                                                stock_exhausted,
                                            );
                                            let add_btn_label = if is_digital {
                                                "Add Digital Item"
                                            } else if fulfillment_mode_str == "shipping" {
                                                "Add for Shipping"
                                            } else {
                                                "Add for Pickup"
                                            };
                                            let toast_label = if is_digital {
                                                "Added digital item to cart"
                                            } else if fulfillment_mode_str == "shipping" {
                                                "Added for Event Shipping"
                                            } else {
                                                "Added for Event Pickup"
                                            };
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
                                                        if allow_digital_platform {
                                                            if let Some(reason) = add_block_reason {
                                                                button {
                                                                    r#type: "button",
                                                                    disabled: true,
                                                                    class: "mt-auto w-full py-2 rounded-xl text-xs font-semibold bg-muted text-muted-foreground cursor-not-allowed opacity-75",
                                                                    "{reason}"
                                                                }
                                                            } else {
                                                                button {
                                                                    r#type: "button",
                                                                    class: "mt-auto w-full py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                                    onclick: move |_| {
                                                                        shop_store::add_to_cart_with_context(
                                                                            p_for_add.clone(),
                                                                            1,
                                                                            Some(m_coord.clone()),
                                                                            o_coord.clone(),
                                                                            Some(fulfillment_mode_str.to_string()),
                                                                        );
                                                                        toast.success(
                                                                            toast_label.to_string(),
                                                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                                                        );
                                                                    },
                                                                    "{add_btn_label}"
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_roster(fee: Option<EventMarketOrganizerFee>) -> EventMarketRoster {
        EventMarketRoster {
            event_id: "1".repeat(64),
            d_tag: "fair".into(),
            coordinate: format!("30409:{}:fair", "a".repeat(64)),
            naddr: String::new(),
            organizer_pubkey: "a".repeat(64),
            schedule_coordinate: Some(format!("31923:{}:sched", "a".repeat(64))),
            status: EventMarketStatus::Open,
            title: "Fair".into(),
            summary: None,
            description: None,
            banner: None,
            location: None,
            geohash: None,
            pickup_instructions: None,
            merchant_pubkeys: Vec::new(),
            merchants: Vec::new(),
            tags: Vec::new(),
            protocol_version: 2,
            prev_event_id: None,
            organizer_fee: fee,
            organizer_fee_malformed: false,
            created_at: 1_700_000_000,
        }
    }

    #[test]
    fn event_add_to_cart_unlocks_valid_active_fee_and_blocks_missing_address_or_future_roster() {
        let now = 1_750_000_000;
        let valid_fee = EventMarketOrganizerFee {
            state: "active".into(),
            fee_bps: Some(250),
            min_fee_sats: Some(500),
            lightning_address: Some("host@example.com".into()),
            expires_at: Some(1_900_000_000),
        };
        let roster_ok = sample_roster(Some(valid_fee.clone()));
        assert_eq!(
            compute_event_add_block_reason(&roster_ok, now, true, "pickup", false, true, false),
            None
        );

        // Active fee missing Lightning address MUST stay blocked fail-closed (`P1-40`)
        let mut missing_addr = valid_fee.clone();
        missing_addr.lightning_address = None;
        let roster_no_addr = sample_roster(Some(missing_addr));
        assert_eq!(
            compute_event_add_block_reason(&roster_no_addr, now, true, "pickup", false, true, false),
            Some("Organizer fee address missing")
        );

        // Expired fee stays blocked fail-closed
        let mut expired = valid_fee;
        expired.expires_at = Some(now);
        let roster_expired = sample_roster(Some(expired));
        assert_eq!(
            compute_event_add_block_reason(&roster_expired, now, true, "pickup", false, true, false),
            Some("Event fee expired")
        );

        // Future roster.created_at > now stays blocked fail-closed
        let mut future_roster = sample_roster(None);
        future_roster.created_at = now + 10;
        assert_eq!(
            compute_event_add_block_reason(&future_roster, now, true, "pickup", false, true, false),
            Some("Roster timestamp in future")
        );
    }
}
