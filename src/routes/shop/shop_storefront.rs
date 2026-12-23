//! Dedicated Merchant Storefront (`/marketplace/store/:npub`).
//!
//! Gives every Nostr merchant a true digital storefront with:
//! - Banner, avatar, bio, NIP-05, `ProfileTrustBadge` + `ProfileTrustSheet`
//! - Message Merchant (NIP-17 DM), Zap Merchant (`ZapModal`), Share Storefront link
//! - Storefront Tabs: `Products` (grouped into Product Families, searchable),
//!   `Collections`, `Events` (participating/hosted Event Markets), `Shipping`,
//!   and `Reviews` (WoT-sorted Kind-31555 reviews with aspect breakdown bars).

use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    CalendarDaysIcon, CheckCircleIcon, GlobeIcon, MailIcon, MapPinIcon, ShareIcon,
    ShoppingBagIcon, StarFilledIcon, ZapOutlineIcon,
};
use crate::components::shop::{ProductCard, ProductCardSkeleton, ReviewCard};
use crate::components::viewers::profile::trust_sheet::{ProfileTrustBadge, ProfileTrustSheet};
use crate::components::wot::wot_author_tier;
use crate::components::{ResilientImage, ZapModal};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::stores::{auth_store, nostr_client, profiles, shop_store};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::{Product, ProductCollection, ProductReview, ShippingOption};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::prelude::{FromBech32, PublicKey, ToBech32};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StorefrontTab {
    Products,
    Collections,
    Events,
    Shipping,
    Reviews,
}

fn decode_pubkey_hex(npub_or_hex: &str) -> Option<String> {
    if let Ok(pk) = PublicKey::from_bech32(npub_or_hex) {
        return Some(pk.to_hex());
    }
    PublicKey::from_hex(npub_or_hex).ok().map(|pk| pk.to_hex())
}

#[component]
pub fn ShopStorefront(npub: String) -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();
    let pubkey_hex = decode_pubkey_hex(&npub).unwrap_or_else(|| npub.clone());
    let canonical_npub = PublicKey::from_hex(&pubkey_hex)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| npub.clone());
    let my_pubkey = auth_store::get_pubkey();
    let is_own_store = my_pubkey
        .as_deref()
        .is_some_and(|me| me.eq_ignore_ascii_case(&pubkey_hex));

    let mut active_tab = use_signal(|| StorefrontTab::Products);
    let mut store_query = use_signal(String::new);
    let mut selected_category = use_signal(|| Option::<String>::None);
    let mut products = use_signal(Vec::<Product>::new);
    let mut collections = use_signal(Vec::<ProductCollection>::new);
    let mut shipping_opts = use_signal(Vec::<ShippingOption>::new);
    let mut reviews = use_signal(Vec::<ProductReview>::new);
    let mut loading = use_signal(|| true);
    let mut trust_sheet_open = use_signal(|| false);
    let ore_stats = use_signal(|| None);
    let mut show_zap_modal = use_signal(|| false);
    let load_guard = use_stale_guard();

    let pk_for_effect = pubkey_hex.clone();
    let client_ready = *nostr_client::CLIENT_INITIALIZED.read();
    use_effect(use_reactive((&client_ready, &pk_for_effect), move |(ready, pk): (bool, String)| {
        if !ready {
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        spawn(async move {
            spawn(async {
                crate::services::btc_price::ensure_prices_fresh().await;
            });
            let _ = profiles::fetch_profile(pk.clone()).await;
            let (prods_res, cols_res, ship_res) = futures::join!(
                shop_store::fetch_products_by_merchant(&pk, 150),
                shop_store::fetch_merchant_collections(&pk),
                shop_store::fetch_merchant_shipping_options(&pk)
            );
            if load_guard.current() != stamp {
                return;
            }
            if let Ok(prods) = prods_res {
                let revs = shop_store::fetch_merchant_reviews(&prods).await;
                if load_guard.current() == stamp {
                    reviews.set(revs);
                    products.set(prods);
                }
            }
            if let Ok(cols) = cols_res {
                collections.set(cols);
            }
            if let Ok(ships) = ship_res {
                shipping_opts.set(ships);
            }
            loading.set(false);
        });
    }));

    let profile = profiles::get_profile_tracked(&pubkey_hex);
    let display_name = profile
        .as_ref()
        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&pubkey_hex));
    let about = profile.as_ref().and_then(|p| p.about.clone());
    let picture = profile.as_ref().and_then(|p| p.picture.clone());
    let banner = profile.as_ref().and_then(|p| p.banner.clone());
    let nip05 = profile.as_ref().and_then(|p| p.nip05.clone());
    let lud16 = profile.as_ref().and_then(|p| p.lud16.clone());
    let lud06 = profile.as_ref().and_then(|p| p.lud06.clone());

    let visible_products: Vec<Product> = {
        let q = store_query.read().trim().to_ascii_lowercase();
        let cat = selected_category.read().clone();
        products
            .read()
            .iter()
            .filter(|p| p.is_visible())
            .filter(|p| {
                cat.as_ref()
                    .is_none_or(|c| p.categories.iter().any(|pc| pc.eq_ignore_ascii_case(c)))
            })
            .filter(|p| {
                q.is_empty()
                    || p.title.to_ascii_lowercase().contains(&q)
                    || p.summary
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q)
            })
            .cloned()
            .collect()
    };
    let family_groups = shop_store::group_products_into_families(visible_products.clone());

    let store_categories: Vec<String> = {
        let mut cats: Vec<String> = products
            .read()
            .iter()
            .flat_map(|p| p.categories.iter().map(|c| c.trim().to_ascii_lowercase()))
            .filter(|c| !c.is_empty())
            .collect();
        cats.sort();
        cats.dedup();
        cats.truncate(12);
        cats
    };

    // Sort reviews WoT-first (direct follows & network first, then newest).
    let sorted_reviews: Vec<ProductReview> = {
        let mut list = reviews.read().clone();
        let me = my_pubkey.as_deref();
        list.sort_by(|a, b| {
            let ta = wot_author_tier(&a.reviewer_pubkey, None, me);
            let tb = wot_author_tier(&b.reviewer_pubkey, None, me);
            ta.cmp(&tb).then_with(|| b.created_at.cmp(&a.created_at))
        });
        list
    };

    let (avg_stars, val_avg, qual_avg, del_avg, comm_avg) = {
        let list = reviews.read();
        if list.is_empty() {
            (None, None, None, None, None)
        } else {
            let avg_total =
                list.iter().map(|r| r.as_stars()).sum::<f64>() / list.len() as f64;
            let avg_opt = |f: fn(&ProductReview) -> Option<f64>| {
                let vals: Vec<f64> = list.iter().filter_map(f).collect();
                (!vals.is_empty()).then(|| vals.iter().sum::<f64>() / vals.len() as f64)
            };
            (
                Some(avg_total),
                avg_opt(|r| r.value_rating),
                avg_opt(|r| r.quality_rating),
                avg_opt(|r| r.delivery_rating),
                avg_opt(|r| r.communication_rating),
            )
        }
    };

    let merchant_events: Vec<shop_store::EventMarketBundle> = shop_store::EVENT_MARKETS
        .read()
        .iter()
        .filter(|b| {
            b.roster.organizer_pubkey.eq_ignore_ascii_case(&pubkey_hex)
                || b.roster
                    .merchant_pubkeys
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case(&pubkey_hex))
        })
        .cloned()
        .collect();

    let share_url = format!("https://nostr.blue/marketplace/store/{canonical_npub}");
    let pk_for_dm = pubkey_hex.clone();

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader {
                active_tab: ShopHubTab::Merchants,
                initial_search: store_query.read().clone(),
                on_search_change: Some(EventHandler::new(move |val| store_query.set(val))),
            }

            div { class: "max-w-6xl mx-auto px-4 py-5 space-y-6",
                // Storefront Hero Card
                section { class: "rounded-3xl border border-border/80 bg-card overflow-hidden shadow-xs",
                    div { class: "relative h-36 sm:h-48 bg-gradient-to-br from-primary/15 via-accent/30 to-muted/50 overflow-hidden",
                        if let Some(ref b) = banner {
                            ResilientImage {
                                url: b.clone(),
                                alt: "{display_name} storefront banner".to_string(),
                                class: "w-full h-full object-cover".to_string(),
                            }
                        }
                    }

                    div { class: "px-5 pb-5 -mt-10 sm:-mt-12 relative space-y-4",
                        div { class: "flex flex-wrap items-end justify-between gap-4",
                            div { class: "flex items-end gap-3.5 min-w-0",
                                if let Some(ref pic) = picture {
                                    img {
                                        src: "{pic}",
                                        alt: "{display_name}",
                                        class: "w-20 h-20 sm:w-24 sm:h-24 rounded-2xl object-cover border-4 border-card bg-muted shadow-md shrink-0",
                                    }
                                } else {
                                    div { class: "w-20 h-20 sm:w-24 sm:h-24 rounded-2xl border-4 border-card bg-primary/15 text-primary font-bold text-2xl flex items-center justify-center shadow-md shrink-0",
                                        "{display_name.chars().next().unwrap_or('S').to_uppercase()}"
                                    }
                                }
                                div { class: "pb-1 min-w-0 space-y-1",
                                    div { class: "flex flex-wrap items-center gap-2",
                                        h1 { class: "text-xl sm:text-2xl font-bold text-foreground truncate",
                                            "{display_name}"
                                        }
                                        ProfileTrustBadge {
                                            pubkey_hex: pubkey_hex.clone(),
                                            is_own_profile: is_own_store,
                                            on_open_sheet: move |_| trust_sheet_open.set(true),
                                        }
                                    }
                                    div { class: "flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground",
                                        if let Some(ref n05) = nip05 {
                                            span { class: "inline-flex items-center gap-1 text-foreground/85 font-medium",
                                                CheckCircleIcon { class: "w-3.5 h-3.5 text-primary" }
                                                "{n05}"
                                            }
                                        }
                                        span { "{products.read().len()} listings" }
                                        if let Some(stars) = avg_stars {
                                            span { class: "inline-flex items-center gap-1 font-semibold text-foreground",
                                                StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500" }
                                                {format!("{stars:.1} ({} reviews)", reviews.read().len())}
                                            }
                                        }
                                    }
                                }
                            }

                            // Action Bar
                            div { class: "flex flex-wrap items-center gap-2",
                                if is_own_store {
                                    Link {
                                        to: Route::ShopMerchant {},
                                        class: "px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                        "Open Seller Studio"
                                    }
                                } else {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| {
                                            crate::stores::dms::open_conversation_with(pk_for_dm.clone());
                                            navigator.push(Route::DMs {});
                                        },
                                        MailIcon { class: "w-3.5 h-3.5" }
                                        "Message Seller"
                                    }
                                    if lud16.is_some() || lud06.is_some() {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl text-xs font-semibold border border-border bg-background hover:bg-accent transition cursor-pointer",
                                            onclick: move |_| show_zap_modal.set(true),
                                            ZapOutlineIcon { class: "w-3.5 h-3.5 text-amber-500" }
                                            "Zap"
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl text-xs font-medium border border-border bg-background hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| {
                                        let url = share_url.clone();
                                        let t = toast;
                                        spawn(async move {
                                            if crate::platform::clipboard::copy_to_clipboard(&url).await.is_ok() {
                                                t.success(
                                                    "Storefront link copied".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                );
                                            }
                                        });
                                    },
                                    ShareIcon { class: "w-3.5 h-3.5" }
                                    "Share"
                                }
                                Link {
                                    to: Route::Profile { pubkey: canonical_npub.clone() },
                                    class: "px-3 py-2 rounded-xl text-xs font-medium border border-border bg-background hover:bg-accent transition",
                                    "Nostr Profile"
                                }
                            }
                        }

                        if let Some(ref bio) = about {
                            p { class: "text-sm text-muted-foreground max-w-2xl leading-relaxed",
                                "{bio}"
                            }
                        }

                        // Storefront Tabs
                        div { class: "pt-2 border-t border-border/60 flex items-center gap-1.5 overflow-x-auto scrollbar-none",
                            for (tab, label, count) in [
                                (StorefrontTab::Products, "Products", family_groups.len()),
                                (StorefrontTab::Collections, "Collections", collections.read().len()),
                                (StorefrontTab::Events, "Events", merchant_events.len()),
                                (StorefrontTab::Shipping, "Shipping", shipping_opts.read().len()),
                                (StorefrontTab::Reviews, "Reviews", reviews.read().len()),
                            ] {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if *active_tab.read() == tab {
                                        "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition cursor-pointer"
                                    } else {
                                        "px-3.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 transition cursor-pointer"
                                    },
                                    onclick: move |_| active_tab.set(tab),
                                    "{label} ({count})"
                                }
                            }
                        }
                    }
                }

                // Active Tab Body
                match *active_tab.read() {
                    StorefrontTab::Products => rsx! {
                        div { class: "space-y-4",
                            if !store_categories.is_empty() {
                                div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-none pb-1",
                                    button {
                                        r#type: "button",
                                        class: if selected_category.read().is_none() {
                                            "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer"
                                        } else {
                                            "px-3 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground shrink-0 cursor-pointer"
                                        },
                                        onclick: move |_| selected_category.set(None),
                                        "All"
                                    }
                                    for cat in store_categories.iter() {
                                        {
                                            let c = cat.clone();
                                            let is_sel = selected_category
                                                .read()
                                                .as_deref()
                                                .is_some_and(|s| s.eq_ignore_ascii_case(&c));
                                            rsx! {
                                                button {
                                                    key: "sc-{c}",
                                                    r#type: "button",
                                                    class: if is_sel {
                                                        "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer"
                                                    } else {
                                                        "px-3 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground shrink-0 cursor-pointer"
                                                    },
                                                    onclick: move |_| selected_category.set(Some(c.clone())),
                                                    "#{cat}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if *loading.read() && family_groups.is_empty() {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                                    for i in 0..4 {
                                        ProductCardSkeleton { key: "sf-skel-{i}" }
                                    }
                                }
                            } else if family_groups.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                    ShoppingBagIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                    p { class: "text-sm font-medium text-foreground", "No active products listed" }
                                }
                            } else {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-4",
                                    for family in family_groups.iter() {
                                        ProductCard {
                                            key: "{family.family_key}",
                                            product: family.lowest_price_variant().clone(),
                                            show_merchant: false,
                                            variant_count: family.variant_count(),
                                            from_price_prefix: family.has_price_range(),
                                        }
                                    }
                                }
                            }
                        }
                    },
                    StorefrontTab::Collections => rsx! {
                        if collections.read().is_empty() {
                            div { class: "rounded-2xl border border-border bg-card p-10 text-center text-sm text-muted-foreground",
                                "This merchant hasn't published any collections yet."
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                for col in collections.read().iter() {
                                    Link {
                                        key: "{col.coordinate}",
                                        to: Route::ShopCollection { naddr: col.naddr.clone() },
                                        class: "rounded-2xl border border-border bg-card hover:border-primary/50 p-4 space-y-2 transition",
                                        h3 { class: "text-sm font-bold text-foreground", "{col.title}" }
                                        if let Some(ref desc) = col.summary.as_ref().or(col.description.as_ref()) {
                                            p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                                        }
                                        span { class: "inline-block text-xs font-medium text-primary",
                                            "{col.products.len()} items →"
                                        }
                                    }
                                }
                            }
                        }
                    },
                    StorefrontTab::Events => rsx! {
                        if merchant_events.is_empty() {
                            div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                CalendarDaysIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                p { class: "text-sm text-muted-foreground", "No Event Markets scheduled for this merchant yet." }
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                                for bundle in merchant_events.iter() {
                                    Link {
                                        key: "{bundle.roster.coordinate}",
                                        to: Route::ShopEventDetail { naddr: bundle.roster.naddr.clone() },
                                        class: "rounded-2xl border border-border bg-card hover:border-primary/50 p-4 space-y-2 transition",
                                        div { class: "flex items-center justify-between gap-2",
                                            h3 { class: "text-sm font-bold text-foreground", "{bundle.roster.title}" }
                                            span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-primary/10 text-primary",
                                                "Event Market"
                                            }
                                        }
                                        if let Some(ref loc) = bundle.roster.location {
                                            p { class: "text-xs text-muted-foreground inline-flex items-center gap-1",
                                                MapPinIcon { class: "w-3.5 h-3.5" }
                                                "{loc}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    StorefrontTab::Shipping => rsx! {
                        if shipping_opts.read().is_empty() {
                            div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                GlobeIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                p { class: "text-sm text-muted-foreground", "No shipping zones published yet (digital goods or custom arrangement)." }
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                                for opt in shipping_opts.read().iter() {
                                    div {
                                        key: "{opt.coordinate}",
                                        class: "rounded-2xl border border-border bg-card p-4 space-y-2",
                                        div { class: "flex items-center justify-between gap-2",
                                            h3 { class: "text-sm font-bold text-foreground", "{opt.title}" }
                                            span { class: "text-sm font-bold text-primary", "{opt.display_price()}" }
                                        }
                                        div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                            span { class: "px-2 py-0.5 rounded bg-muted capitalize", "{opt.service}" }
                                            if let Some(ref carrier) = opt.carrier {
                                                span { "{carrier}" }
                                            }
                                            if let Some(dur) = opt.display_duration() {
                                                span { "Est. {dur}" }
                                            }
                                        }
                                        if !opt.countries.is_empty() {
                                            p { class: "text-xs text-muted-foreground",
                                                "Ships to: {opt.countries.join(\", \")}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                    StorefrontTab::Reviews => rsx! {
                        div { class: "space-y-4",
                            if let Some(stars) = avg_stars {
                                div { class: "rounded-2xl border border-border bg-card p-5 grid grid-cols-1 sm:grid-cols-2 gap-5 items-center",
                                    div { class: "space-y-1",
                                        div { class: "flex items-center gap-2",
                                            StarFilledIcon { class: "w-6 h-6 text-amber-500" }
                                            span { class: "text-3xl font-bold text-foreground", {format!("{stars:.1}")} }
                                            span { class: "text-sm text-muted-foreground", "/ 5.0" }
                                        }
                                        p { class: "text-xs text-muted-foreground",
                                            "Based on {sorted_reviews.len()} shopper reviews (sorted by your Web of Trust first)."
                                        }
                                    }
                                    div { class: "space-y-2",
                                        for (lbl, score_opt) in [
                                            ("Value", val_avg),
                                            ("Quality", qual_avg),
                                            ("Delivery", del_avg),
                                            ("Communication", comm_avg),
                                        ] {
                                            if let Some(s) = score_opt {
                                                div { key: "{lbl}", class: "flex items-center gap-2.5 text-xs",
                                                    span { class: "w-28 text-muted-foreground shrink-0", "{lbl}" }
                                                    div { class: "flex-1 h-2 rounded-full bg-muted overflow-hidden",
                                                        div {
                                                            class: "h-full rounded-full bg-amber-500",
                                                            style: "width: {(s * 100.0).clamp(0.0, 100.0):.0}%;",
                                                        }
                                                    }
                                                    span { class: "w-8 text-right font-mono font-semibold text-foreground",
                                                        {format!("{:.1}", s * 5.0)}
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if sorted_reviews.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-10 text-center text-sm text-muted-foreground",
                                    "No shopper reviews yet for this merchant."
                                }
                            } else {
                                div { class: "space-y-3",
                                    for review in sorted_reviews.iter() {
                                        ReviewCard { key: "{review.event_id}", review: review.clone() }
                                    }
                                }
                            }
                        }
                    },
                }
            }

            ProfileTrustSheet {
                open: trust_sheet_open,
                pubkey_hex: pubkey_hex.clone(),
                display_name: display_name.clone(),
                ore_stats,
            }

            if *show_zap_modal.read() {
                ZapModal {
                    recipient_pubkey: pubkey_hex.clone(),
                    recipient_name: display_name.clone(),
                    lud16,
                    lud06,
                    on_close: move |_| show_zap_modal.set(false),
                }
            }
        }
    }
}
