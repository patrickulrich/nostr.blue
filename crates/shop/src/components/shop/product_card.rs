//! Editorial Product Card & Product Family Card (`ProductCard`, `ProductGridCardRow`, `ProductCardSkeleton`).
//!
//! Styled to `docs/ui-design-system.md` with:
//! - Clean 4:5 media frame wrapped in NIP-36 `SensitiveGuard` + `ResilientImage` (`imeta` alt)
//! - Canonical Open Markets `ListingStatus` pills (`Sold`, `Out of Stock`, `Pre-Order`, `Unlisted`)
//! - Reactive NIP-09 tombstone suppression via `event_cache::is_coordinate_deleted_tracked`
//! - Reactive O(1) review star aggregate via `shop_store::get_product_reviews_tracked`
//! - Desktop hover / keyboard-accessible inline variation switcher (smart viewport placement
//!   via `MountedData::get_client_rect()` + swatch dimming via `is_axis_option_available`)
//! - Viewport `onvisible` hook for parent review/profile micro-batching
//! - Listing-native primary price + live secondary sats/fiat conversion
//! - Merchant avatar (`/marketplace/store/:npub`) + `WotAuthorCue` + `NoteFollowReportBanner`

use crate::components::icons::{MapPinIcon, ShoppingBagIcon, StarFilledIcon};
use crate::components::shop::PriceDisplay;
use crate::components::{
    CardErrorBoundary, NoteFollowReportBanner, PinSaveButton, ResilientImage, SensitiveGuard,
    WotAuthorCue,
};
use crate::stores::event_cache::{self, CoordinateKey};
use crate::stores::{profiles, shop_store};
use crate::utils::format::format_npub_short;
use crate::utils::nip99::{ListingStatus, Product};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostr::prelude::ToBech32;
use nostrblue_protocol::nip99_commerce::{
    compute_variation_axes, extract_variation_attributes, is_axis_option_available,
    resolve_purchasable_selection, FamilySelectionResult, FamilyVariantCandidate,
};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::BTreeMap;
use std::time::Duration;

fn merchant_store_npub(pubkey_hex: &str) -> String {
    nostr::key::PublicKey::from_hex(pubkey_hex)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| pubkey_hex.to_string())
}

fn to_variant_candidate(product: &Product) -> FamilyVariantCandidate {
    let specs: Vec<(String, String)> = product
        .specs
        .iter()
        .map(|s| (s.key.clone(), s.value.clone()))
        .collect();
    FamilyVariantCandidate {
        coordinate: product.coordinate.clone(),
        pubkey: product.pubkey.clone(),
        attributes: extract_variation_attributes(&specs),
        stock: product.stock,
        purchasable: product.is_purchasable(),
        price_amount: product.price.amount,
        price_currency: product.price.currency.clone(),
        has_own_images: !product.images.is_empty(),
    }
}

/// Editorial Product Card wrapped in `CardErrorBoundary` for resilient grid rendering.
#[component]
pub fn ProductGridCardRow(
    product: Product,
    #[props(default = false)] show_merchant: bool,
    #[props(default = 1)] variant_count: usize,
    #[props(default = false)] from_price_prefix: bool,
    #[props(default = true)] show_quick_add: bool,
    #[props(default)] family_variants: Vec<Product>,
    #[props(default)] on_visible_hydrate: Option<EventHandler<(String, String)>>,
) -> Element {
    rsx! {
        CardErrorBoundary {
            ProductCard {
                product,
                show_merchant,
                variant_count,
                from_price_prefix,
                show_quick_add,
                family_variants,
                on_visible_hydrate,
            }
        }
    }
}

/// Editorial Product Card (supports standalone listings and collapsed multi-variation
/// Product Families with inline desktop hover variant selection).
#[component]
pub fn ProductCard(
    product: Product,
    #[props(default = false)] show_merchant: bool,
    #[props(default = 1)] variant_count: usize,
    #[props(default = false)] from_price_prefix: bool,
    #[props(default = true)] show_quick_add: bool,
    #[props(default)] family_variants: Vec<Product>,
    #[props(default)] on_visible_hydrate: Option<EventHandler<(String, String)>>,
) -> Element {
    let toast = consume_toast();
    let mut variant_tray_open = use_signal(|| false);
    let mut selected_axes = use_signal(BTreeMap::<String, String>::new);
    let mut place_tray_top = use_signal(|| false);
    let mut visible_fired = use_signal(|| false);

    // Reactive NIP-09 tombstone suppression
    if let Ok(pk) = nostr::key::PublicKey::from_hex(&product.pubkey) {
        let key = CoordinateKey::new(30_402, pk, &product.d_tag);
        if event_cache::is_coordinate_deleted_tracked(&key, product.created_at) {
            return rsx! {};
        }
    }

    // Pre-compute family variation model when sibling variants exist.
    let variant_candidates: Vec<FamilyVariantCandidate> = family_variants
        .iter()
        .map(to_variant_candidate)
        .collect();
    let attr_maps: Vec<BTreeMap<String, String>> = variant_candidates
        .iter()
        .map(|c| c.attributes.clone())
        .collect();
    let axes = if family_variants.len() > 1 {
        compute_variation_axes(&attr_maps)
    } else {
        Vec::new()
    };

    // Resolve active previewed variant from inline hover selection (if any).
    let selection_state = if !axes.is_empty() && !selected_axes.read().is_empty() {
        Some(resolve_purchasable_selection(
            &product.pubkey,
            &variant_candidates,
            &axes,
            &selected_axes.read(),
        ))
    } else {
        None
    };

    let active_variant: Option<&Product> = match &selection_state {
        Some(FamilySelectionResult::Selected { coordinate, .. }) => {
            let norm_target = shop_store::normalize_shop_coord(coordinate);
            family_variants
                .iter()
                .find(|v| shop_store::normalize_shop_coord(&v.coordinate) == norm_target)
        }
        _ => None,
    };

    let display_product = active_variant.unwrap_or(&product);
    let first_img = display_product
        .images
        .first()
        .or_else(|| product.images.first());
    let image_url = first_img.map(|img| img.url.clone());
    let image_alt = first_img
        .and_then(|img| img.alt.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| display_product.title.clone());

    let listing_status = display_product.listing_status();
    let is_sold_out = matches!(
        listing_status,
        ListingStatus::Sold | ListingStatus::OutOfStock
    ) || !display_product.is_in_stock();
    let low_stock = display_product
        .stock
        .filter(|&s| s > 0 && s <= 3 && !is_sold_out);

    let naddr = display_product.naddr.clone();
    let merchant_pk = product.pubkey.clone();
    let merchant_npub = merchant_store_npub(&merchant_pk);
    let profile = profiles::get_profile_tracked(&merchant_pk);
    let merchant_name = profile
        .as_ref()
        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&merchant_pk));
    let merchant_picture = profile.as_ref().and_then(|p| p.picture.clone());

    // Reactive O(1) review summary from GlobalEntityStore
    let review_bucket = shop_store::get_product_reviews_tracked(&product.coordinate);
    let avg_rating = review_bucket
        .as_ref()
        .and_then(|b| b.average_score)
        .or_else(|| shop_store::get_product_average_rating(&product.coordinate));
    let review_count = review_bucket
        .as_ref()
        .map(|b| b.reviews.len())
        .unwrap_or_else(|| shop_store::get_product_reviews(&product.coordinate).len());

    let effective_variant_count = variant_count.max(family_variants.len());
    let has_variants = effective_variant_count > 1;
    let is_digital = display_product.format.is_digital();
    let digital_allowed = !is_digital || cfg!(feature = "direct_digital_payments");
    let allow_direct_add =
        show_quick_add && !is_sold_out && !has_variants && display_product.is_purchasable() && digital_allowed;
    let show_hover_variant_switcher = has_variants && !axes.is_empty();

    let product_for_cart = display_product.clone();
    let product_title_for_toast = display_product.title.clone();
    let coord_for_vis = product.coordinate.clone();
    let pk_for_vis = product.pubkey.clone();

    rsx! {
        article {
            class: "group relative flex flex-col rounded-2xl border border-border/80 bg-card overflow-hidden hover:border-primary/45 hover:shadow-md transition-all duration-200",
            onvisible: move |evt: VisibleEvent| {
                if !*visible_fired.peek() && evt.is_intersecting().unwrap_or(false) {
                    visible_fired.set(true);
                    if let Some(cb) = on_visible_hydrate {
                        cb.call((coord_for_vis.clone(), pk_for_vis.clone()));
                    }
                }
            },
            onmounted: move |evt| {
                if show_hover_variant_switcher {
                    spawn(async move {
                        if let Ok(rect) = evt.data().get_client_rect().await {
                            // If card sits very high on small screens, anchor overlay cleanly
                            place_tray_top.set(rect.origin.y < 140.0);
                        }
                    });
                }
            },
            onmouseenter: move |_| {
                if show_hover_variant_switcher {
                    variant_tray_open.set(true);
                }
            },
            onmouseleave: move |_| {
                if *variant_tray_open.peek() {
                    variant_tray_open.set(false);
                }
            },
            onfocusin: move |_| {
                if show_hover_variant_switcher {
                    variant_tray_open.set(true);
                }
            },
            onkeydown: move |evt| {
                if evt.key() == Key::Escape && *variant_tray_open.peek() {
                    variant_tray_open.set(false);
                }
            },

            // Media Frame (4:5 portrait-editorial ratio wrapped in NIP-36 SensitiveGuard)
            div { class: "relative aspect-[4/5] w-full bg-muted/40 overflow-hidden",
                SensitiveGuard { reason: product.content_warning.clone(),
                    Link {
                        to: crate::route_paths::shop_product_detail(&(naddr.clone())),
                        class: "relative block w-full h-full",
                        if let Some(ref url) = image_url {
                            ResilientImage {
                                url: url.clone(),
                                alt: image_alt,
                                class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                            }
                        } else {
                            div { class: "w-full h-full flex flex-col items-center justify-center gap-2 text-muted-foreground/60",
                                ShoppingBagIcon { class: "w-10 h-10" }
                                span { class: "text-xs font-medium", "No photo" }
                            }
                        }
                    }
                }

                // Top-left canonical status & format pills
                div { class: "absolute top-2.5 left-2.5 flex flex-wrap gap-1.5 pointer-events-none z-10",
                    match listing_status {
                        ListingStatus::Sold => rsx! {
                            span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-background/90 text-foreground backdrop-blur-sm border border-border/60",
                                "Sold"
                            }
                        },
                        ListingStatus::OutOfStock => rsx! {
                            span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-background/90 text-foreground backdrop-blur-sm border border-border/60",
                                {tr("marketplace.out_of_stock")}
                            }
                        },
                        ListingStatus::PreOrder => rsx! {
                            span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-primary/90 text-primary-foreground backdrop-blur-sm",
                                "Pre-Order"
                            }
                        },
                        ListingStatus::Unlisted
                        | ListingStatus::Ended
                        | ListingStatus::Inactive
                        | ListingStatus::Deleted => rsx! {
                            span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-muted/95 text-muted-foreground backdrop-blur-sm border border-border/60",
                                {listing_status.badge_label().unwrap_or("Unlisted")}
                            }
                        },
                        ListingStatus::Active => rsx! {
                            if let Some(left) = low_stock {
                                span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-amber-500/90 text-white backdrop-blur-sm",
                                    "{left} left"
                                }
                            }
                        },
                    }
                    if is_digital {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-background/85 text-foreground backdrop-blur-sm border border-border/60",
                            "Digital"
                        }
                    }
                    if has_variants {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-primary/90 text-primary-foreground backdrop-blur-sm",
                            "{effective_variant_count} options"
                        }
                    }
                }

                // Quick-add floating action (standalone products; always visible on coarse touch pointers)
                if allow_direct_add {
                    button {
                        r#type: "button",
                        title: "{tr(\"marketplace.add_to_cart\")}",
                        aria_label: "Add {display_product.title} to cart",
                        class: "absolute bottom-2.5 right-2.5 z-10 w-9 h-9 rounded-full bg-background/90 hover:bg-primary hover:text-primary-foreground text-foreground border border-border/70 shadow-sm backdrop-blur-sm flex items-center justify-center transition opacity-95 sm:opacity-0 sm:group-hover:opacity-100 pointer-coarse:opacity-100 focus:opacity-100 cursor-pointer",
                        onclick: move |evt| {
                            evt.stop_propagation();
                            evt.prevent_default();
                            shop_store::add_to_cart(product_for_cart.clone(), 1);
                            toast.success(
                                "Added to cart".to_string(),
                                ToastOptions::new()
                                    .description(product_title_for_toast.clone())
                                    .duration(Duration::from_secs(2)),
                            );
                        },
                        ShoppingBagIcon { class: "w-4 h-4" }
                    }
                }

                // Desktop Hover Inline Variation Switcher (compact frosted overlay inside media frame)
                if show_hover_variant_switcher && *variant_tray_open.read() {
                    div {
                        class: if *place_tray_top.read() {
                            "hidden sm:block absolute inset-x-2 top-2 z-20 rounded-xl border border-border/80 bg-background/95 backdrop-blur-md p-2.5 shadow-lg space-y-2"
                        } else {
                            "hidden sm:block absolute inset-x-2 bottom-2 z-20 rounded-xl border border-border/80 bg-background/95 backdrop-blur-md p-2.5 shadow-lg space-y-2"
                        },
                        onclick: move |evt| evt.stop_propagation(),
                        for axis in axes.iter().take(2) {
                            {
                                let axis_name = axis.name.clone();
                                let cur_sel = selected_axes.read().clone();
                                let cur_val = cur_sel.get(&axis_name).cloned();
                                rsx! {
                                    div { key: "tray-axis-{axis_name}", class: "space-y-1",
                                        span { class: "block text-[10px] font-semibold uppercase tracking-wider text-muted-foreground",
                                            "{axis_name}"
                                        }
                                        div { class: "flex flex-wrap gap-1",
                                            for val in axis.values.iter().take(6) {
                                                {
                                                    let is_sel = cur_val.as_deref() == Some(val.as_str());
                                                    let avail = is_axis_option_available(
                                                        &variant_candidates,
                                                        &cur_sel,
                                                        &axis_name,
                                                        val,
                                                    );
                                                    let ax_c = axis_name.clone();
                                                    let val_c = val.clone();
                                                    let btn_cls = if is_sel {
                                                        "px-2 py-0.5 rounded-md text-[11px] font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                                    } else if !avail {
                                                        "px-2 py-0.5 rounded-md text-[11px] font-medium bg-muted/50 text-muted-foreground/50 line-through transition cursor-pointer"
                                                    } else {
                                                        "px-2 py-0.5 rounded-md text-[11px] font-medium bg-muted/80 text-foreground hover:bg-accent transition cursor-pointer"
                                                    };
                                                    rsx! {
                                                        button {
                                                            key: "tray-{axis_name}-{val}",
                                                            r#type: "button",
                                                            class: "{btn_cls}",
                                                            onclick: move |evt| {
                                                                evt.stop_propagation();
                                                                let mut next = selected_axes.read().clone();
                                                                if next.get(&ax_c).map(String::as_str) == Some(val_c.as_str()) {
                                                                    next.remove(&ax_c);
                                                                } else {
                                                                    next.insert(ax_c.clone(), val_c.clone());
                                                                }
                                                                selected_axes.set(next);
                                                            },
                                                            "{val}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(chosen) = active_variant.cloned() {
                            {
                                let chosen_title = chosen.title.clone();
                                let can_add_chosen = chosen.is_purchasable()
                                    && (!chosen.format.is_digital() || cfg!(feature = "direct_digital_payments"));
                                rsx! {
                                    if can_add_chosen {
                                        button {
                                            r#type: "button",
                                            class: "w-full py-1.5 rounded-lg text-[11px] font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                            onclick: move |evt| {
                                                evt.stop_propagation();
                                                shop_store::add_to_cart(chosen.clone(), 1);
                                                variant_tray_open.set(false);
                                                toast.success(
                                                    "Added option to cart".to_string(),
                                                    ToastOptions::new()
                                                        .description(chosen_title.clone())
                                                        .duration(Duration::from_secs(2)),
                                                );
                                            },
                                            "{tr(\"marketplace.add_to_cart\")} · {chosen.price.display_compact()}"
                                        }
                                    }
                                }
                            }
                        } else if matches!(selection_state, Some(FamilySelectionResult::Unavailable(_))) {
                            p { class: "text-[11px] text-muted-foreground", "Option currently unavailable" }
                        }
                    }
                }
            }

            // Top-right Wishlist pin save button (outside <Link> for clean HTML)
            div { class: "absolute top-2.5 right-2.5 z-10",
                PinSaveButton {
                    content_type: crate::stores::pin_boards_store::PinContentType::Product,
                    reference: crate::stores::pin_boards_store::PinReference::Coordinate {
                        address: product.coordinate.clone(),
                        relay_hint: None,
                    },
                    title: Some(product.title.clone()),
                    image: image_url.clone(),
                    domain_preset: Some(crate::stores::pin_boards_store::BoardDomainId::Wishlist),
                    label: Some("Save to Wishlist".to_string()),
                    icon_only: true,
                    class: Some("w-8 h-8 rounded-full bg-background/85 hover:bg-background text-foreground border border-border/60 shadow-xs backdrop-blur-sm flex items-center justify-center transition cursor-pointer".to_string()),
                }
            }

            // Content Body
            div { class: "flex flex-col flex-1 p-3.5 gap-2",
                NoteFollowReportBanner { event_id: product.event_id.clone() }
                Link {
                    to: crate::route_paths::shop_product_detail(&(naddr.clone())),
                    class: "block space-y-1 flex-1",
                    h3 { class: "text-sm font-semibold text-foreground leading-snug line-clamp-2 group-hover:text-primary transition-colors",
                        "{display_product.title}"
                    }
                    PriceDisplay {
                        price: display_product.price.clone(),
                        compact: true,
                        show_secondary: true,
                        from_prefix: from_price_prefix && active_variant.is_none(),
                    }
                }

                // Location / Rating micro-row
                if product.location.is_some() || avg_rating.is_some() {
                    div { class: "flex items-center justify-between gap-2 text-[11px] text-muted-foreground",
                        if let Some(ref loc) = product.location {
                            span { class: "inline-flex items-center gap-1 truncate",
                                MapPinIcon { class: "w-3 h-3 shrink-0" }
                                span { class: "truncate", "{loc}" }
                            }
                        } else {
                            span {}
                        }
                        if let Some(rating) = avg_rating {
                            span { class: "inline-flex items-center gap-0.5 font-medium text-foreground shrink-0 tabular-nums",
                                StarFilledIcon { class: "w-3 h-3 text-amber-500" }
                                {format!("{:.1}", rating * 5.0)}
                                if review_count > 0 {
                                    span { class: "text-muted-foreground font-normal", "({review_count})" }
                                }
                            }
                        }
                    }
                }

                // Merchant Storefront Footer with WoT Micro-Cue
                if show_merchant {
                    div { class: "pt-2 border-t border-border/60 flex items-center justify-between gap-2",
                        Link {
                            to: crate::route_paths::shop_storefront(&(merchant_npub)),
                            class: "flex items-center gap-1.5 min-w-0 hover:text-primary transition",
                            if let Some(ref pic) = merchant_picture {
                                img {
                                    src: "{pic}",
                                    alt: "{merchant_name}",
                                    class: "w-5 h-5 rounded-full object-cover shrink-0 bg-muted",
                                    loading: "lazy",
                                }
                            } else {
                                span { class: "w-5 h-5 rounded-full bg-primary/15 text-primary text-[10px] font-bold flex items-center justify-center shrink-0",
                                    "{merchant_name.chars().next().unwrap_or('M').to_uppercase()}"
                                }
                            }
                            span { class: "text-xs text-muted-foreground hover:text-foreground truncate font-medium",
                                "{merchant_name}"
                            }
                            WotAuthorCue { author_pubkey: merchant_pk.clone() }
                        }
                        if let Some(cat) = product.categories.first() {
                            span { class: "text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground truncate max-w-[80px] shrink-0",
                                "#{cat}"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Editorial skeleton card matching `ProductCard` geometry.
#[component]
pub fn ProductCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl border border-border/70 bg-card overflow-hidden animate-pulse",
            div { class: "aspect-[4/5] w-full bg-muted/60" }
            div { class: "p-3.5 space-y-2.5",
                div { class: "h-4 bg-muted/70 rounded w-5/6" }
                div { class: "h-4 bg-muted/60 rounded w-1/2" }
                div { class: "pt-2 border-t border-border/50 flex items-center gap-2",
                    div { class: "w-5 h-5 rounded-full bg-muted/70" }
                    div { class: "h-3 bg-muted/60 rounded w-24" }
                }
            }
        }
    }
}
