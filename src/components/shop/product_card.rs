//! Editorial Product Card & Product Family Card (`ProductCard`, `ProductCardSkeleton`).
//!
//! Styled to `docs/ui-design-system.md` with:
//! - Clean 4:5 media frame, subtle status/option/fulfillment pills only when meaningful
//! - Listing-native primary price + live secondary sats/fiat conversion
//! - Merchant avatar (links to `/marketplace/store/:npub`) + `WotAuthorCue` + review star
//! - Instant quick-add button (respecting Play Store digital-goods policy)

use crate::components::icons::{
    MapPinIcon, ShoppingBagIcon, StarFilledIcon,
};
use crate::components::shop::PriceDisplay;
use crate::components::{PinSaveButton, ResilientImage, WotAuthorCue};
use crate::routes::Route;
use crate::stores::{profiles, shop_store};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::Product;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr::prelude::ToBech32;
use std::time::Duration;

fn merchant_store_npub(pubkey_hex: &str) -> String {
    nostr::key::PublicKey::from_hex(pubkey_hex)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| pubkey_hex.to_string())
}

/// Editorial Product Card (supports both standalone listings and collapsed
/// multi-variation Product Families via `variant_count` and `from_price_prefix`).
#[component]
pub fn ProductCard(
    product: Product,
    #[props(default = false)] show_merchant: bool,
    #[props(default = 1)] variant_count: usize,
    #[props(default = false)] from_price_prefix: bool,
    #[props(default = true)] show_quick_add: bool,
) -> Element {
    let toast = consume_toast();
    let image_url = product.images.first().map(|img| img.url.clone());
    let is_sold_out = !product.is_in_stock() || product.is_sold();
    let low_stock = product
        .stock
        .filter(|&s| s > 0 && s <= 3 && !product.is_sold());
    let naddr = product.naddr.clone();
    let merchant_pk = product.pubkey.clone();
    let merchant_npub = merchant_store_npub(&merchant_pk);
    let profile = profiles::get_profile_tracked(&merchant_pk);
    let merchant_name = profile
        .as_ref()
        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&merchant_pk));
    let merchant_picture = profile.as_ref().and_then(|p| p.picture.clone());
    let avg_rating = shop_store::get_product_average_rating(&product.coordinate);
    let review_count = shop_store::get_product_reviews(&product.coordinate).len();
    let has_variants = variant_count > 1;
    let is_digital = product.format.is_digital();
    let allow_direct_add =
        show_quick_add && !is_sold_out && !has_variants && (!is_digital || cfg!(feature = "direct_digital_payments"));

    let product_for_cart = product.clone();
    let product_title_for_toast = product.title.clone();

    rsx! {
        article { class: "group relative flex flex-col rounded-2xl border border-border/80 bg-card overflow-hidden hover:border-primary/45 hover:shadow-md transition-all duration-200",
            // Media Frame (4:5 portrait-editorial ratio)
            Link {
                to: Route::ShopProductDetail { naddr: naddr.clone() },
                class: "relative block aspect-[4/5] w-full bg-muted/40 overflow-hidden",
                if let Some(ref url) = image_url {
                    ResilientImage {
                        url: url.clone(),
                        alt: product.title.clone(),
                        class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                    }
                } else {
                    div { class: "w-full h-full flex flex-col items-center justify-center gap-2 text-muted-foreground/60",
                        ShoppingBagIcon { class: "w-10 h-10" }
                        span { class: "text-xs font-medium", "No photo" }
                    }
                }

                // Top-left meaningful badges
                div { class: "absolute top-2.5 left-2.5 flex flex-wrap gap-1.5 pointer-events-none",
                    if is_sold_out {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-background/90 text-foreground backdrop-blur-sm border border-border/60",
                            "Sold Out"
                        }
                    } else if let Some(left) = low_stock {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-amber-500/90 text-white backdrop-blur-sm",
                            "{left} left"
                        }
                    }
                    if is_digital {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-background/85 text-foreground backdrop-blur-sm border border-border/60",
                            "Digital"
                        }
                    }
                    if has_variants {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-primary/90 text-primary-foreground backdrop-blur-sm",
                            "{variant_count} options"
                        }
                    }
                }

                // Quick-add floating action (bottom-right of image, desktop hover or touch)
                if allow_direct_add {
                    button {
                        r#type: "button",
                        title: "Add to cart",
                        aria_label: "Add {product.title} to cart",
                        class: "absolute bottom-2.5 right-2.5 w-9 h-9 rounded-full bg-background/90 hover:bg-primary hover:text-primary-foreground text-foreground border border-border/70 shadow-sm backdrop-blur-sm flex items-center justify-center transition opacity-95 sm:opacity-0 sm:group-hover:opacity-100 focus:opacity-100 cursor-pointer",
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
            }

            // Top-right Wishlist pin save button (outside <Link> for clean HTML & no accidental navigation)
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
                Link {
                    to: Route::ShopProductDetail { naddr: naddr.clone() },
                    class: "block space-y-1 flex-1",
                    h3 { class: "text-sm font-semibold text-foreground leading-snug line-clamp-2 group-hover:text-primary transition-colors",
                        "{product.title}"
                    }
                    PriceDisplay {
                        price: product.price.clone(),
                        compact: true,
                        show_secondary: true,
                        from_prefix: from_price_prefix,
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
                            span { class: "inline-flex items-center gap-0.5 font-medium text-foreground shrink-0",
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
                            to: Route::ShopStorefront { npub: merchant_npub },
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
