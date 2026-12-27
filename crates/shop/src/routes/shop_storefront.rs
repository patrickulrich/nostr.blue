//! Dedicated Merchant Storefront (`/marketplace/store/:npub`).
//!
//! Powered by `use_nostr_resource_public_for` + `document::Title` + Compact Back `ShopHeader`:
//! - Banner, avatar, bio, verified `Nip05Badge`, `ProfileTrustBadge` + `ProfileTrustSheet`
//! - Accepted payment capability pills (Lightning, Cashu, BCH, Scruple — feature-gated)
//! - Follow/Following button, Message Merchant (NIP-17 DM), Zap Merchant (`ZapModal`), Share
//! - Storefront Tabs: `Products` (with inline hover variant cards), `Collections`, `Events`,
//!   `Shipping` (flat + weight-banded `ShippingPolicyTable` viewer), and WoT-sorted `Reviews`.

use nostrblue_protocol::CompactSortExt;
use super::header::{ShopHeader, ShopHubTab};
use crate::components::icons::{
    CalendarDaysIcon, GlobeIcon, MailIcon, MapPinIcon, ShareIcon, ShoppingBagIcon, StarFilledIcon,
    ZapOutlineIcon,
};
use crate::components::shop::{ProductCardSkeleton, ProductGridCardRow, ReviewCard};
use crate::components::viewers::profile::trust_sheet::{ProfileTrustBadge, ProfileTrustSheet};
use crate::components::wot::wot_author_tier;
use crate::components::{Nip05Badge, ResilientImage, ZapModal};
use crate::hooks::{use_nostr_resource_public_for, NostrResourceState};
use crate::stores::{auth_store, nostr_client, profiles, relay, shop_store};
use crate::utils::format::format_npub_short;
use crate::utils::nip99::{Product, ProductCollection, ProductReview, ShippingOption};
use dioxus::prelude::*;
use nostr::prelude::{Filter, FromBech32, Kind, PublicKey, ToBech32};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StorefrontTab {
    Products,
    Collections,
    Events,
    Shipping,
    Reviews,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct StorefrontData {
    products: Vec<Product>,
    collections: Vec<ProductCollection>,
    shipping_opts: Vec<ShippingOption>,
    reviews: Vec<ProductReview>,
    has_cashu_mint: bool,
    has_bch_config: bool,
    has_scruple_config: bool,
}

fn decode_pubkey_hex(npub_or_hex: &str) -> Option<String> {
    if let Ok(pk) = PublicKey::from_bech32(npub_or_hex) {
        return Some(pk.to_hex());
    }
    PublicKey::from_hex(npub_or_hex).ok().map(|pk| pk.to_hex())
}

async fn fetch_merchant_payment_caps(pubkey_hex: &str) -> (bool, bool, bool) {
    let Some(client) = nostr_client::get_client() else {
        return (false, false, false);
    };
    let Ok(pk) = PublicKey::from_hex(pubkey_hex) else {
        return (false, false, false);
    };
    let filter = Filter::new()
        .author(pk)
        .kinds([Kind::Custom(10_019), Kind::Custom(10_022), Kind::Custom(10_133)])
        .limit(6);
    let mut has_cashu = false;
    let mut has_bch = false;
    let mut has_scruple = false;
    if let Ok(events) =
        relay::nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(4)).await
    {
        for ev in events {
            match ev.kind.as_u16() {
                10_019 => has_cashu = true,
                10_022 => has_bch = true,
                10_133 => has_scruple = true,
                _ => {}
            }
        }
    }
    (has_cashu, has_bch, has_scruple)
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
    let mut trust_sheet_open = use_signal(|| false);
    let ore_stats = use_signal(|| None);
    let mut show_zap_modal = use_signal(|| false);
    let mut follow_busy = use_signal(|| false);
    let mut follow_override = use_signal(|| Option::<bool>::None);

    // Reset local tab/filters on merchant change
    use_effect(use_reactive(&pubkey_hex, move |_| {
        selected_category.set(None);
        store_query.set(String::new());
        follow_override.set(None);
    }));

    let resource = use_nostr_resource_public_for(&pubkey_hex, |pk: String| async move {
        spawn(async {
            crate::services::btc_price::ensure_prices_fresh().await;
        });
        let (prods_res, cols_res, ship_res, caps, _) = futures::join!(
            shop_store::fetch_products_by_merchant(&pk, 150),
            shop_store::fetch_merchant_collections(&pk),
            shop_store::fetch_merchant_shipping_options(&pk),
            fetch_merchant_payment_caps(&pk),
            profiles::fetch_profile(pk.clone()),
        );
        let products = prods_res.unwrap_or_default();
        let reviews = if !products.is_empty() {
            shop_store::fetch_merchant_reviews(&products).await
        } else {
            Vec::new()
        };
        Ok(StorefrontData {
            products,
            collections: cols_res.unwrap_or_default(),
            shipping_opts: ship_res.unwrap_or_default(),
            reviews,
            has_cashu_mint: caps.0,
            has_bch_config: caps.1,
            has_scruple_config: caps.2,
        })
    });

    let res_state = resource.state();
    let is_loading = matches!(
        *res_state.read(),
        NostrResourceState::Initializing | NostrResourceState::Loading
    );
    let data = match &*res_state.read() {
        NostrResourceState::Loaded(d) => d.clone(),
        _ => StorefrontData::default(),
    };

    let profile = profiles::get_profile_tracked(&pubkey_hex);
    let display_name = profile
        .as_ref()
        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&pubkey_hex));
    let about = profile.as_ref().and_then(|p| p.about.clone());
    let picture = profile.as_ref().and_then(|p| p.picture.clone());
    let banner = profile.as_ref().and_then(|p| p.banner.clone());
    let nip05 = profile.as_ref().and_then(|p| p.nip05.clone());
    let lud16 = profile.as_ref().and_then(|p| p.lud16.clone());
    let lud06 = profile.as_ref().and_then(|p| p.lud06.clone());

    let is_following = follow_override
        .read()
        .unwrap_or_else(|| nostr_client::is_following_cached(&pubkey_hex));

    let visible_products: Vec<Product> = {
        let q = store_query.read().trim().to_ascii_lowercase();
        let cat = selected_category.read().clone();
        data.products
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
    let family_groups = shop_store::group_products_into_families(visible_products);

    let store_categories: Vec<String> = {
        let mut cats: Vec<String> = data
            .products
            .iter()
            .flat_map(|p| p.categories.iter().map(|c| c.trim().to_ascii_lowercase()))
            .filter(|c| !c.is_empty())
            .collect();
        cats.sort();
        cats.dedup();
        cats.truncate(12);
        cats
    };

    let sorted_reviews: Vec<ProductReview> = {
        let mut list = data.reviews.clone();
        let me = my_pubkey.as_deref();
        list.sort_compact_by(|a, b| {
            let ta = wot_author_tier(&a.reviewer_pubkey, None, me);
            let tb = wot_author_tier(&b.reviewer_pubkey, None, me);
            ta.cmp(&tb).then_with(|| b.created_at.cmp(&a.created_at))
        });
        list
    };

    let (avg_stars, val_avg, qual_avg, del_avg, comm_avg) = {
        let list = &data.reviews;
        if list.is_empty() {
            (None, None, None, None, None)
        } else {
            let avg_total = list.iter().map(|r| r.as_stars()).sum::<f64>() / list.len() as f64;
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
    let pk_for_follow = pubkey_hex.clone();
    let has_lightning = lud16.is_some() || lud06.is_some();

    rsx! {
        document::Title { "{display_name} · Storefront · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader {
                active_tab: ShopHubTab::Merchants,
                back_to: Some(crate::route_paths::shop_merchants().into()),
                compact_title: Some(display_name.clone()),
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
                                            Nip05Badge {
                                                pubkey: pubkey_hex.clone(),
                                                nip05: n05.clone(),
                                                show_address: true,
                                            }
                                        }
                                        span { class: "tabular-nums", "{data.products.len()} listings" }
                                        if let Some(stars) = avg_stars {
                                            span { class: "inline-flex items-center gap-1 font-semibold text-foreground tabular-nums",
                                                StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500" }
                                                {format!("{stars:.1} ({} reviews)", data.reviews.len())}
                                            }
                                        }
                                    }
                                    // Accepted Payment Capability Badges
                                    div { class: "flex flex-wrap items-center gap-1.5 pt-0.5",
                                        if has_lightning {
                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-amber-500/12 text-amber-700 dark:text-amber-300",
                                                "Lightning"
                                            }
                                        }
                                        if cfg!(feature = "cashu") && data.has_cashu_mint {
                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-purple-500/12 text-purple-700 dark:text-purple-300",
                                                "Cashu"
                                            }
                                        }
                                        if cfg!(feature = "bch") && data.has_bch_config {
                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                "Bitcoin Cash"
                                            }
                                        }
                                        if cfg!(feature = "scruple") && data.has_scruple_config {
                                            span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-teal-500/12 text-teal-700 dark:text-teal-300",
                                                "Scruple"
                                            }
                                        }
                                    }
                                }
                            }

                            // Action Bar
                            div { class: "flex flex-wrap items-center gap-2",
                                if is_own_store {
                                    Link {
                                        to: crate::route_paths::shop_merchant(),
                                        class: "px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                        "Open Seller Studio"
                                    }
                                } else {
                                    if *nostr_client::HAS_SIGNER.read() {
                                        button {
                                            r#type: "button",
                                            disabled: *follow_busy.read(),
                                            class: if is_following {
                                                "px-3.5 py-2 rounded-xl text-xs font-semibold border border-border bg-muted/60 hover:bg-accent text-foreground transition cursor-pointer"
                                            } else {
                                                "px-3.5 py-2 rounded-xl text-xs font-semibold border border-primary/40 bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if *follow_busy.peek() {
                                                    return;
                                                }
                                                let target_follow = !is_following;
                                                let pk = pk_for_follow.clone();
                                                follow_busy.set(true);
                                                follow_override.set(Some(target_follow));
                                                spawn(async move {
                                                    let res = if target_follow {
                                                        nostr_client::follow_user(pk).await
                                                    } else {
                                                        nostr_client::unfollow_user(pk).await
                                                    };
                                                    if res.is_err() {
                                                        follow_override.set(Some(!target_follow));
                                                    }
                                                    follow_busy.set(false);
                                                });
                                            },
                                            if is_following { "Following" } else { "Follow" }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| {
                                            crate::stores::dms::open_conversation_with(pk_for_dm.clone());
                                            navigator.push(crate::route_paths::dms());
                                        },
                                        MailIcon { class: "w-3.5 h-3.5" }
                                        "Message Seller"
                                    }
                                    if has_lightning {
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
                                    to: crate::route_paths::profile(&(canonical_npub.clone())),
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
                        div { class: "pt-2 border-t border-border/60 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                            for (tab, label, count) in [
                                (StorefrontTab::Products, "Products", family_groups.len()),
                                (StorefrontTab::Collections, "Collections", data.collections.len()),
                                (StorefrontTab::Events, "Events", merchant_events.len()),
                                (StorefrontTab::Shipping, "Shipping", data.shipping_opts.len()),
                                (StorefrontTab::Reviews, "Reviews", data.reviews.len()),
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
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                if !store_categories.is_empty() {
                                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-1 flex-1 min-w-0",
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
                                input {
                                    r#type: "search",
                                    class: "px-3 py-1.5 rounded-full border border-border bg-card text-xs w-full sm:w-56",
                                    placeholder: "Filter storefront...",
                                    value: "{store_query}",
                                    oninput: move |evt| store_query.set(evt.value()),
                                }
                            }

                            if is_loading && family_groups.is_empty() {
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
                                        ProductGridCardRow {
                                            key: "{family.family_key}",
                                            product: family.lowest_price_variant().clone(),
                                            show_merchant: false,
                                            variant_count: family.variant_count(),
                                            from_price_prefix: family.has_price_range(),
                                            family_variants: family.variants.clone(),
                                        }
                                    }
                                }
                            }
                        }
                    },
                    StorefrontTab::Collections => rsx! {
                        if data.collections.is_empty() {
                            div { class: "rounded-2xl border border-border bg-card p-10 text-center text-sm text-muted-foreground",
                                "This merchant hasn't published any collections yet."
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                for col in data.collections.iter() {
                                    Link {
                                        key: "{col.coordinate}",
                                        to: crate::route_paths::shop_collection(&(col.naddr.clone())),
                                        class: "rounded-2xl border border-border bg-card hover:border-primary/50 p-4 space-y-2 transition",
                                        h3 { class: "text-sm font-bold text-foreground", "{col.title}" }
                                        if let Some(ref desc) = col.summary.as_ref().or(col.description.as_ref()) {
                                            p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                                        }
                                        span { class: "inline-block text-xs font-medium text-primary",
                                            "{col.products.len()} items"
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
                                        to: crate::route_paths::shop_event_detail(&(bundle.roster.naddr.clone())),
                                        class: "rounded-2xl border border-border bg-card hover:border-primary/50 p-4 space-y-2 transition",
                                        div { class: "flex items-center justify-between gap-2",
                                            h3 { class: "text-sm font-bold text-foreground", "{bundle.display_title()}" }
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
                        if data.shipping_opts.is_empty() {
                            div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                GlobeIcon { class: "w-9 h-9 text-muted-foreground/50 mx-auto" }
                                p { class: "text-sm text-muted-foreground", "No shipping zones published yet (digital goods or custom arrangement)." }
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                                for opt in data.shipping_opts.iter() {
                                    div {
                                        key: "{opt.coordinate}",
                                        class: "rounded-2xl border border-border bg-card p-4 space-y-2.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            h3 { class: "text-sm font-bold text-foreground", "{opt.title}" }
                                            span { class: "text-sm font-bold text-primary tabular-nums",
                                                if opt.is_policy_table() {
                                                    "Weight-Banded"
                                                } else {
                                                    "{opt.display_price()}"
                                                }
                                            }
                                        }
                                        if let Some(ref table) = opt.policy_table {
                                            {
                                                let divisor = 10f64.powi(
                                                    nostrblue_protocol::nip99_commerce::currency_fraction_digits(
                                                        &table.currency,
                                                    ) as i32,
                                                );
                                                let zones: Vec<(&'static str, &nostrblue_protocol::nip99_commerce::ShippingZoneTable)> = [
                                                    table.domestic.as_ref().map(|z| ("Domestic", z)),
                                                    table.international.as_ref().map(|z| ("International", z)),
                                                ]
                                                .into_iter()
                                                .flatten()
                                                .collect();
                                                rsx! {
                                                    div { class: "space-y-2 text-xs text-muted-foreground",
                                                        p {
                                                            "Origin: {table.origin_country} · Currency: {table.currency}"
                                                        }
                                                        div { class: "space-y-1.5",
                                                            for (zone_lbl, zone) in zones {
                                                                for (r_idx, rule) in zone.rules.iter().enumerate() {
                                                                    div {
                                                                        key: "rule-{zone_lbl}-{r_idx}-{rule.country}",
                                                                        class: "rounded-xl bg-muted/40 border border-border/60 p-2.5 space-y-1",
                                                                        div { class: "flex items-center justify-between text-foreground font-medium",
                                                                            span { "{zone_lbl} · {rule.country}" }
                                                                            if let Some(free) = zone.free_shipping_threshold_minor {
                                                                                span { class: "text-[11px] text-emerald-700 dark:text-emerald-300",
                                                                                    {format!("Free over {:.2} {}", free as f64 / divisor, table.currency)}
                                                                                }
                                                                            }
                                                                        }
                                                                        div { class: "flex flex-wrap gap-1.5 text-[11px] font-mono tabular-nums",
                                                                            for band in rule.bands.iter().take(4) {
                                                                                span { class: "px-1.5 py-0.5 rounded bg-background border border-border/50",
                                                                                    {format!("≤{}g: {:.2} {}", band.max_weight_grams, band.price_minor as f64 / divisor, table.currency)}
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
                                        } else {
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
                        }
                    },
                    StorefrontTab::Reviews => rsx! {
                        div { class: "space-y-4",
                            if let Some(stars) = avg_stars {
                                div { class: "rounded-2xl border border-border bg-card p-5 grid grid-cols-1 sm:grid-cols-2 gap-5 items-center",
                                    div { class: "space-y-1",
                                        div { class: "flex items-center gap-2",
                                            StarFilledIcon { class: "w-6 h-6 text-amber-500" }
                                            span { class: "text-3xl font-bold text-foreground tabular-nums", {format!("{stars:.1}")} }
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
                                                    span { class: "w-8 text-right font-mono font-semibold text-foreground tabular-nums",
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
