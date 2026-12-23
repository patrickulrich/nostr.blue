//! Event Market Detail Storefront (`/marketplace/events/:naddr`).
//!
//! Features:
//! - Event banner, occurrence switcher (single or NIP-52 `31924` calendar series),
//!   venue location + Maps link, organizer `WotAuthorCue`, and 1-tap NIP-52 RSVP (`kind 31925`)
//! - Verified Vendor Roster (`kind 3841` authorization filter)
//! - Merchant Participation Controls: Authorize / Revoke (`3841`) & Assign Catalog
//!   Products (`30410`) with occurrence stock & Pickup fulfillment
//! - Event Catalog Grid with direct **"Add for Event Pickup"** checkout integration

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    CalendarDaysIcon, CheckCircleIcon, MapPinIcon, ShoppingBagIcon, UsersIcon,
};
use crate::components::shop::{PriceDisplay, ProductCardSkeleton};
use crate::components::{ResilientImage, WotAuthorCue};
use crate::hooks::use_stale_guard;
use crate::routes::{MapQuery, Route};
use crate::stores::{auth_store, nostr_client, profiles, shop_store};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::Product;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::prelude::{EventBuilder, Kind, Tag, ToBech32};
use nostrblue_protocol::nip52::KIND_CALENDAR_RSVP;
use nostrblue_protocol::nip99_commerce::{
    EventAssignmentInventory, EventFulfillmentMethod, EventMarketAuthState,
};
use std::collections::HashMap;
use std::time::Duration;

fn format_ts(ts: u64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(ts as i64, 0)
        .map(|dt| dt.format("%a, %b %d · %H:%M UTC").to_string())
        .unwrap_or_else(|| "Scheduled".to_string())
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
    let mut auth_busy = use_signal(|| false);
    let mut assign_panel_open = use_signal(|| false);
    let mut assigning_coord = use_signal(|| Option::<String>::None);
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

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader { active_tab: ShopHubTab::Events }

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
                            to: Route::ShopEvents {},
                            class: "inline-flex px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                            "Back to Event Markets"
                        }
                    }
                } else if let Some(b) = bundle.read().clone() {
                    {
                        let now = crate::platform::timestamp::now_secs();
                        let active_occ = selected_occ_coord
                            .read()
                            .as_deref()
                            .and_then(|c| b.occurrences.iter().find(|o| o.coordinate == c))
                            .or_else(|| b.primary_occurrence(now))
                            .cloned();
                        let active_occ_coord = active_occ.as_ref().map(|o| o.coordinate.clone());
                        let org_pk = b.roster.organizer_pubkey.clone();
                        let org_name = profiles::get_profile_tracked(&org_pk)
                            .and_then(|p| p.display_name.or(p.name))
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| truncate_pubkey(&org_pk));
                        let is_invited = my_pubkey.as_deref().is_some_and(|me| {
                            b.roster.merchant_pubkeys.iter().any(|m| m.eq_ignore_ascii_case(me))
                                || b.roster.organizer_pubkey.eq_ignore_ascii_case(me)
                        });
                        let is_authorized = my_pubkey.as_deref().is_some_and(|me| {
                            b.authorized_merchants.iter().any(|m| m.eq_ignore_ascii_case(me))
                        });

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
                            .map(|g| MapQuery::geohash(g).with_label(&b.roster.title))
                            .or_else(|| {
                                b.roster
                                    .location
                                    .as_deref()
                                    .map(|l| MapQuery::search(l).with_label(&b.roster.title))
                            });

                        rsx! {
                            // Event Hero Card
                            section { class: "rounded-3xl border border-border/80 bg-card overflow-hidden",
                                if let Some(ref banner) = b.roster.banner {
                                    div { class: "aspect-[3/1] max-h-60 bg-muted/40 overflow-hidden",
                                        ResilientImage {
                                            url: banner.clone(),
                                            alt: b.roster.title.clone(),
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
                                                span { class: "text-xs text-muted-foreground inline-flex items-center gap-1",
                                                    "Hosted by "
                                                    span { class: "font-semibold text-foreground", "{org_name}" }
                                                    WotAuthorCue { author_pubkey: org_pk.clone() }
                                                }
                                            }
                                            h1 { class: "text-2xl font-bold text-foreground", "{b.roster.title}" }
                                            if let Some(ref desc) = b.roster.summary.as_ref().or(b.roster.description.as_ref()) {
                                                p { class: "text-sm text-muted-foreground max-w-2xl", "{desc}" }
                                            }
                                        }

                                        // 1-Tap NIP-52 RSVP (synced with /calendar!)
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
                                                    to: Route::Maps { query: q },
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
                                    }

                                    // Multi-date occurrence switcher (for kind 31924 series)
                                    if b.occurrences.len() > 1 {
                                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none pt-1",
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

                            // Merchant Participation Controls (Kind 3841 Auth + Kind 30410 Assignments)
                            if has_signer && is_invited {
                                section { class: "rounded-2xl border border-primary/30 bg-primary/5 p-4 space-y-3",
                                    div { class: "flex flex-wrap items-center justify-between gap-3",
                                        div {
                                            h2 { class: "text-sm font-bold text-foreground",
                                                "Vendor Participation Controls"
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                if is_authorized {
                                                    "You are authorized (kind 3841) for this Event Market. Assign products below for booth pickup."
                                                } else {
                                                    "You were invited to sell at this Event Market. Authorize participation (kind 3841) so shoppers see your booth."
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-2",
                                            {
                                                let rc = roster_coord.clone();
                                                let ro = roster_org.clone();
                                                let next_state = if is_authorized {
                                                    EventMarketAuthState::Revoked
                                                } else {
                                                    EventMarketAuthState::Active
                                                };
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        disabled: *auth_busy.read(),
                                                        class: if is_authorized {
                                                            "px-3 py-1.5 rounded-xl text-xs font-semibold border border-border bg-background hover:bg-accent cursor-pointer"
                                                        } else {
                                                            "px-3.5 py-1.5 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-700 cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            auth_busy.set(true);
                                                            let rc = rc.clone();
                                                            let ro = ro.clone();
                                                            spawn(async move {
                                                                let _ = shop_store::publish_event_market_authorization(&rc, &ro, next_state).await;
                                                                auth_busy.set(false);
                                                                reload_guard.bump();
                                                            });
                                                        },
                                                        if *auth_busy.read() {
                                                            "Updating..."
                                                        } else if is_authorized {
                                                            "Revoke Participation"
                                                        } else {
                                                            "Accept & Authorize Booth"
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
                                                                rsx! {
                                                                    div {
                                                                        key: "asg-{mp.coordinate}",
                                                                        class: "flex items-center justify-between gap-2 p-2.5 rounded-xl bg-background border border-border/70 text-xs",
                                                                        span { class: "font-medium text-foreground truncate", "{mp.title}" }
                                                                        button {
                                                                            r#type: "button",
                                                                            disabled: busy_this,
                                                                            class: if assigned {
                                                                                "px-2.5 py-1 rounded-lg font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 cursor-pointer shrink-0"
                                                                            } else {
                                                                                "px-2.5 py-1 rounded-lg font-semibold bg-primary text-primary-foreground cursor-pointer shrink-0"
                                                                            },
                                                                            onclick: move |_| {
                                                                                assigning_coord.set(Some(p_coord.clone()));
                                                                                let rc = rc.clone();
                                                                                let oc = oc.clone();
                                                                                let pc = p_coord.clone();
                                                                                let mpk = mpk.clone();
                                                                                spawn(async move {
                                                                                    let _ = shop_store::publish_event_market_product_assignment(
                                                                                        &rc,
                                                                                        &oc,
                                                                                        &pc,
                                                                                        &mpk,
                                                                                        !assigned,
                                                                                        None,
                                                                                        vec![EventFulfillmentMethod::Pickup],
                                                                                    ).await;
                                                                                    assigning_coord.set(None);
                                                                                    reload_guard.bump();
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

                            // Participating Vendors Filter Strip
                            div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none pb-1",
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
                                        let verified = b.authorized_merchants.contains(pk);
                                        let name = profiles::get_profile_tracked(pk)
                                            .and_then(|p| p.display_name.or(p.name))
                                            .filter(|s| !s.trim().is_empty())
                                            .unwrap_or_else(|| truncate_pubkey(pk));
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
                                    p { class: "text-xs text-muted-foreground", "Participating vendors can assign products to this event occurrence for booth pickup." }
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
                                                .unwrap_or_else(|| truncate_pubkey(&prod.pubkey));
                                            rsx! {
                                                article {
                                                    key: "evprod-{prod.coordinate}",
                                                    class: "rounded-2xl border border-border/80 bg-card overflow-hidden flex flex-col",
                                                    Link {
                                                        to: Route::ShopProductDetail { naddr: prod.naddr.clone() },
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
                                                                "Event Pickup"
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
                                                            to: Route::ShopProductDetail { naddr: prod.naddr.clone() },
                                                            class: "text-sm font-semibold text-foreground line-clamp-2 hover:text-primary",
                                                            "{prod.title}"
                                                        }
                                                        PriceDisplay {
                                                            price: prod.price.clone(),
                                                            compact: true,
                                                        }
                                                        Link {
                                                            to: Route::ShopStorefront { npub },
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
        Tag::custom("fb", vec![if status == "accepted" { "busy" } else { "free" }.to_string()]),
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
