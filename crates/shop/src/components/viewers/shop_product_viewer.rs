//! Shop Product Detail — Immersive 2-Column Storefront Product Page (NIP-99 Kind 30402).
//!
//! Features:
//! - 3-stage 0ms SWR event resolution via `use_viewer_event` + `document::Title`
//! - Compact Back `ShopHeader` (`52px` frosted bar)
//! - Interactive Media Carousel with `SensitiveGuard`, `imeta` alt text, and `MediaLightbox` zoom
//! - Sanitized Markdown description (`SanitizedMarkdown`), specs, and weight-banded shipping preview
//! - `ProductVariationSelector` across merchant sibling variations
//! - Contextual AI assistant via `QuickAiDrawer` (`AiContextKind::Product`, `#[cfg(feature = "ai_chat")]`)
//! - Pre-filled DM draft on `"Message Seller"` (preserving any existing draft)
//! - Persistent owner controls (`Edit Listing` + toggle `Mark Sold` / `Relist`)
//! - Google Play compliance: digital goods swap checkout CTA to `"Message Seller"` when
//!   `#[cfg(not(feature = "direct_digital_payments"))]`
//! - WoT-sorted Kind-31555 reviews + Public Product Q&A (NIP-22 kind 1111)

use nostrblue_protocol::CompactSortExt;
#[cfg(feature = "ai_chat")]
use crate::components::icons::SparklesIcon;
use crate::components::icons::{
    DownloadIcon, EditIcon, MailIcon, MapPinIcon, MessageCircleIcon, SendIcon, ShoppingBagIcon,
    StarFilledIcon, ZapOutlineIcon,
};
use crate::components::shop::{
    ConditionBadge, ImageCarousel, MerchantCard, PriceDisplay, ProductGridCardRow,
    ProductVariationSelector, QuantitySelector, ReviewCard, ReviewForm,
};
use crate::components::viewers::profile::trust_sheet::{ProfileTrustBadge, ProfileTrustSheet};
use crate::components::wot::wot_author_tier;
use crate::components::{
    NoteFollowReportBanner, PinSaveButton, SanitizedMarkdown, WotAuthorCue, ZapModal,
};
use crate::hooks::{use_stale_guard, use_viewer_event, ViewerEventRef};
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::routes::MapQuery;
#[cfg(feature = "ai_chat")]
use nostrblue_core::lifecycle::{
    open_quick_ai_payload as open_quick_ai, AiContextKind, AiQuickPrompt,
    QuickAiPayload as AiContextPayload,
};
use crate::stores::{auth_store, nostr_client, profiles, shop_store};
use crate::utils::format::format_npub_short;
use crate::utils::nip99::{
    parse_product, ListingStatus, Product, ProductReview, ProductType, ShippingOption,
};
use dioxus::prelude::*;
use dioxus::router::Navigator;
use nostr::prelude::{Event as NostrEvent, EventBuilder, Filter, Kind, SingleLetterTag, Tag};
use nostrblue_protocol::nip99_commerce::currency_fraction_digits;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

fn open_seller_dm_with_context(merchant_pk: &str, prod: &Product, navigator: &Navigator) {
    if crate::stores::dms::get_dm_draft_peek(merchant_pk)
        .trim()
        .is_empty()
    {
        let draft = format!(
            "Hi! I'm interested in \"{}\" ({})\nnostr:{}",
            prod.title,
            prod.price.display_compact(),
            prod.naddr
        );
        crate::stores::dms::set_dm_draft(merchant_pk, draft);
    }
    crate::stores::dms::open_conversation_with(merchant_pk.to_string());
    navigator.push(crate::route_paths::dms());
}

#[cfg(feature = "ai_chat")]
fn build_product_ai_payload(
    prod: &Product,
    merchant_name: &str,
    shipping_opts: &[ShippingOption],
    avg_stars: Option<f64>,
    review_count: usize,
) -> AiContextPayload {
    let mut ctx = format!(
        "Product Listing (NIP-99 Kind 30402)\nTitle: {}\nPrice: {}\nMerchant: {}\nFormat: {:?}\nStatus: {}\n",
        prod.title,
        prod.price.display(),
        merchant_name,
        prod.format,
        prod.listing_status().badge_label().unwrap_or("Active"),
    );
    if let Some(ref cond) = prod.condition {
        ctx.push_str(&format!("Condition: {cond}\n"));
    }
    if let Some(s) = prod.stock {
        ctx.push_str(&format!("Stock: {s}\n"));
    }
    if let Some(ref loc) = prod.location {
        ctx.push_str(&format!("Location: {loc}\n"));
    }
    if let Some(stars) = avg_stars {
        ctx.push_str(&format!("Reviews: {stars:.1}/5 across {review_count} reviews\n"));
    }
    if !prod.specs.is_empty() {
        ctx.push_str("Specifications:\n");
        for sp in prod.specs.iter().take(20) {
            ctx.push_str(&format!("- {}: {}\n", sp.key, sp.value));
        }
    }
    if !shipping_opts.is_empty() {
        ctx.push_str("Shipping Options:\n");
        for opt in shipping_opts.iter().take(8) {
            ctx.push_str(&format!("- {}: {}\n", opt.title, opt.display_price()));
        }
    }
    if let Some(ref desc) = prod.description {
        let clipped: String = desc.chars().take(1_600).collect();
        ctx.push_str(&format!("\nDescription:\n{clipped}\n"));
    }

    let excerpt = prod
        .summary
        .clone()
        .or_else(|| prod.description.as_ref().map(|d| d.chars().take(180).collect()))
        .unwrap_or_else(|| format!("{} · {}", prod.price.display(), merchant_name));

    AiContextPayload {
        kind: AiContextKind::Product,
        title: prod.title.clone(),
        subtitle: Some(format!("{} · {}", prod.price.display_compact(), merchant_name)),
        excerpt,
        system_context: ctx,
        source_path: Some(crate::route_paths::shop_product_detail(&prod.naddr)),
        suggested_prompts: vec![
            AiQuickPrompt::new(
                "Summarize specs & caveats",
                "Summarize the key specs, condition, shipping details, and any open questions or caveats I should know before buying this listing.",
            ),
            AiQuickPrompt::new(
                "Draft seller question",
                "Draft a polite, concise Nostr DM to the seller asking about availability, shipping time, and any missing details from this listing.",
            ),
            AiQuickPrompt::new(
                "Check shipping & compatibility",
                "Review the format, specifications, and shipping options on this listing and highlight anything to verify before checkout.",
            ),
        ],
        auto_prompt: None,
    }
}

#[component]
pub fn ShopProductViewer(naddr: String) -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();

    // 3-stage 0ms cache + local DB + network SWR resolution
    let viewer_res = use_viewer_event(Some(ViewerEventRef::Naddr(naddr.clone())), None);
    let mut product_override = use_signal(|| None::<Product>);

    let mut merchant_catalog = use_signal(Vec::<Product>::new);
    let mut reviews = use_signal(Vec::<ProductReview>::new);
    let mut shipping_opts = use_signal(Vec::<ShippingOption>::new);
    let mut shipping_loading = use_signal(|| false);
    let mut quantity = use_signal(|| 1u32);
    let mut added_to_cart = use_signal(|| false);
    let mut updating_status = use_signal(|| false);
    let mut show_review_form = use_signal(|| false);
    let mut trust_sheet_open = use_signal(|| false);
    let ore_stats = use_signal(|| None);
    let mut show_zap_modal = use_signal(|| false);

    // Public Product Q&A (NIP-22 kind 1111 comments)
    let mut qa_comments = use_signal(Vec::<NostrEvent>::new);
    let mut qa_input = use_signal(String::new);
    let mut qa_sending = use_signal(|| false);

    let secondary_guard = use_stale_guard();

    // Reset local state when navigating to a different product naddr
    use_effect(use_reactive(&naddr, move |_| {
        product_override.set(None);
        quantity.set(1);
        added_to_cart.set(false);
        show_review_form.set(false);
    }));

    // Derive current Product from override -> viewer event -> cache
    let resolved_product: Option<Product> = product_override
        .read()
        .clone()
        .or_else(|| {
            viewer_res
                .event
                .read()
                .as_ref()
                .and_then(|ev| parse_product(ev).ok())
        })
        .or_else(|| shop_store::get_cached_product(&naddr));

    // Hydrate secondary data (reviews, merchant catalog, shipping options, Q&A, profile)
    // whenever the resolved product coordinate/revision changes.
    let active_coord_key = resolved_product
        .as_ref()
        .map(|p| (p.coordinate.clone(), p.pubkey.clone(), p.shipping_options.clone(), p.format.is_digital()));
    use_effect(use_reactive(&active_coord_key, move |opt| {
        let Some((coord, merchant_pk, shipping_refs, is_digital)) = opt else {
            return;
        };
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let stamp = secondary_guard.bump();
        let need_shipping = !is_digital && !shipping_refs.is_empty();
        shipping_loading.set(need_shipping);

        spawn(async move {
            spawn(async {
                crate::services::btc_price::ensure_prices_fresh().await;
            });
            let reviews_fut = shop_store::fetch_product_reviews(&coord);
            let catalog_fut = shop_store::fetch_merchant_catalog_live(&merchant_pk, 60);
            let shipping_fut = async move {
                if need_shipping {
                    Some(shop_store::fetch_shipping_options(&shipping_refs).await)
                } else {
                    None
                }
            };
            let qa_fut = fetch_product_qa_comments(coord.clone());
            let profile_fut = profiles::fetch_profile(merchant_pk.clone());

            let (reviews_res, catalog_res, shipping_res, qa_res, _) = futures::join!(
                reviews_fut,
                catalog_fut,
                shipping_fut,
                qa_fut,
                profile_fut
            );
            if secondary_guard.is_stale(stamp) {
                return;
            }
            if let Ok(r) = reviews_res {
                reviews.set(r);
            }
            if let Ok(cat) = catalog_res {
                merchant_catalog.set(cat);
            }
            if let Some(Ok(opts)) = shipping_res {
                shipping_opts.set(opts);
            }
            shipping_loading.set(false);
            if let Ok(comments) = qa_res {
                qa_comments.set(comments);
            }
        });
    }));

    let my_pubkey = auth_store::get_pubkey();
    let is_loading = *viewer_res.loading.read() && resolved_product.is_none();
    let viewer_error = viewer_res.error.read().clone();

    let compact_title = resolved_product
        .as_ref()
        .map(|p| p.title.clone())
        .unwrap_or_else(|| "Product Listing".to_string());
    let doc_title = resolved_product
        .as_ref()
        .map(|p| format!("{} · Marketplace · nostr.blue", p.title))
        .unwrap_or_else(|| "Product · Marketplace · nostr.blue".to_string());

    rsx! {
        document::Title { "{doc_title}" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader {
                active_tab: ShopHubTab::Other,
                back_to: Some(crate::route_paths::shop_home().into()),
                compact_title: Some(compact_title),
            }

            div { class: "max-w-6xl mx-auto px-4 py-5 space-y-8",
                if is_loading {
                    div { class: "grid lg:grid-cols-12 gap-8 animate-pulse",
                        div { class: "lg:col-span-7 aspect-square rounded-2xl bg-muted/60" }
                        div { class: "lg:col-span-5 space-y-4",
                            div { class: "h-8 bg-muted rounded w-3/4" }
                            div { class: "h-7 bg-muted rounded w-1/2" }
                            div { class: "h-28 bg-muted rounded-2xl" }
                            div { class: "h-12 bg-muted rounded-xl" }
                        }
                    }
                } else if resolved_product.is_none() {
                    div { class: "rounded-2xl border border-border bg-card p-12 text-center space-y-3",
                        ShoppingBagIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                        h2 { class: "text-base font-bold text-foreground", "Could not load product" }
                        p { class: "text-xs text-muted-foreground",
                            {viewer_error.unwrap_or_else(|| "This listing could not be found on connected relays.".to_string())}
                        }
                        Link {
                            to: crate::route_paths::shop_home(),
                            class: "inline-flex px-4 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground",
                            "Return to Marketplace"
                        }
                    }
                } else if let Some(prod) = resolved_product {
                    {
                        let variants = shop_store::find_family_variants(&prod, &merchant_catalog.read());
                        let concrete_variations =
                            shop_store::concrete_family_variations(&prod, &merchant_catalog.read());
                        let is_variable_parent = prod.product_type == ProductType::Variable;
                        let selector_variants: Vec<Product> = if !concrete_variations.is_empty() {
                            concrete_variations.clone()
                        } else {
                            variants.clone()
                        };
                        let has_in_stock_variation = concrete_variations.iter().any(|v| {
                            shop_store::is_product_directly_purchasable(v)
                                && v.is_in_stock()
                                && !v.is_sold()
                        });
                        let more_from_merchant: Vec<Product> = merchant_catalog
                            .read()
                            .iter()
                            .filter(|p| p.coordinate != prod.coordinate && p.is_visible())
                            .take(4)
                            .cloned()
                            .collect();
                        let is_owner = my_pubkey
                            .as_deref()
                            .is_some_and(|me| me.eq_ignore_ascii_case(&prod.pubkey));
                        let listing_status = prod.listing_status();
                        let is_purchasable = shop_store::is_product_directly_purchasable(&prod);
                        let is_digital = prod.format.is_digital();
                        let allow_in_app_checkout = !is_digital || cfg!(feature = "direct_digital_payments");

                        let profile = profiles::get_profile_tracked(&prod.pubkey);
                        let merchant_name = profile
                            .as_ref()
                            .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| format_npub_short(&prod.pubkey));
                        let lud16 = profile.as_ref().and_then(|p| p.lud16.clone());
                        let lud06 = profile.as_ref().and_then(|p| p.lud06.clone());

                        let sorted_reviews: Vec<ProductReview> = {
                            let mut list = reviews.read().clone();
                            let me = my_pubkey.as_deref();
                            list.sort_compact_by(|a, b| {
                                let ta = wot_author_tier(&a.reviewer_pubkey, Some(&prod.pubkey), me);
                                let tb = wot_author_tier(&b.reviewer_pubkey, Some(&prod.pubkey), me);
                                ta.cmp(&tb).then_with(|| b.created_at.cmp(&a.created_at))
                            });
                            list
                        };
                        let review_count = sorted_reviews.len();
                        let avg_stars = (review_count > 0).then(|| {
                            sorted_reviews.iter().map(|r| r.as_stars()).sum::<f64>()
                                / review_count as f64
                        });
                        let avg_opt = |f: fn(&ProductReview) -> Option<f64>| {
                            let vals: Vec<f64> = sorted_reviews.iter().filter_map(f).collect();
                            (!vals.is_empty())
                                .then(|| vals.iter().sum::<f64>() / vals.len() as f64)
                        };
                        let val_avg = avg_opt(|r| r.value_rating);
                        let qual_avg = avg_opt(|r| r.quality_rating);
                        let del_avg = avg_opt(|r| r.delivery_rating);
                        let comm_avg = avg_opt(|r| r.communication_rating);

                        let prod_for_cart = prod.clone();
                        let prod_for_buy = prod.clone();
                        let prod_for_status = prod.clone();
                        let prod_for_dm = prod.clone();
                        let prod_for_dm_digital = prod.clone();
                        #[cfg(feature = "ai_chat")]
                        let prod_for_ai = prod.clone();
                        #[cfg(feature = "ai_chat")]
                        let merchant_name_for_ai = merchant_name.clone();
                        let dm_pk = prod.pubkey.clone();
                        let dm_pk_digital = prod.pubkey.clone();
                        let coord_for_qa = prod.coordinate.clone();
                        let author_for_qa = prod.pubkey.clone();
                        let coord_for_review = prod.coordinate.clone();
                        let qty_now = *quantity.read();
                        let in_cart_qty = shop_store::CART_ITEMS
                            .read()
                            .iter()
                            .find(|i| i.product.naddr == prod.naddr)
                            .map(|i| i.quantity)
                            .unwrap_or(0);

                        rsx! {
                            // ── 2-Column Asymmetric Storefront Detail Layout ──
                            div { class: "grid lg:grid-cols-12 gap-8 items-start",
                                // Left Column: Gallery, Story (SanitizedMarkdown), Specs
                                div { class: "lg:col-span-7 space-y-6",
                                    ImageCarousel {
                                        images: prod.images.iter().map(|i| i.url.clone()).collect(),
                                        image_alts: prod.images.iter().map(|i| i.alt.clone()).collect(),
                                        alt: Some(prod.title.clone()),
                                        content_warning: prod.content_warning.clone(),
                                    }

                                    if let Some(ref desc) = prod.description {
                                        section { class: "rounded-2xl border border-border/80 bg-card p-5 space-y-3",
                                            h2 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                                                "About this listing"
                                            }
                                            SanitizedMarkdown { content: desc.clone() }
                                        }
                                    }

                                    if !prod.specs.is_empty() || prod.weight.is_some() || prod.dimensions.is_some() {
                                        section { class: "rounded-2xl border border-border/80 bg-card p-5 space-y-3",
                                            h2 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                                                "Specifications"
                                            }
                                            dl { class: "grid grid-cols-1 sm:grid-cols-2 gap-x-6 gap-y-2.5 text-sm",
                                                if let Some((w, ref unit)) = prod.weight {
                                                    div { class: "flex items-center justify-between gap-2 py-1.5 border-b border-border/50",
                                                        dt { class: "text-muted-foreground", "Weight" }
                                                        dd { class: "font-medium text-foreground text-right tabular-nums", "{w} {unit}" }
                                                    }
                                                }
                                                if let Some((ref dims, ref unit)) = prod.dimensions {
                                                    div { class: "flex items-center justify-between gap-2 py-1.5 border-b border-border/50",
                                                        dt { class: "text-muted-foreground", "Dimensions" }
                                                        dd { class: "font-medium text-foreground text-right tabular-nums", "{dims} {unit}" }
                                                    }
                                                }
                                                for spec in prod.specs.iter() {
                                                    div {
                                                        key: "{spec.key}-{spec.value}",
                                                        class: "flex items-center justify-between gap-2 py-1.5 border-b border-border/50",
                                                        dt { class: "text-muted-foreground capitalize", "{spec.key}" }
                                                        dd { class: "font-medium text-foreground text-right", "{spec.value}" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Right Column: Sticky Buy Box & Trust Summary (enabled by overflow-x-clip in Layout)
                                div { class: "lg:col-span-5 lg:sticky lg:top-20 space-y-4",
                                    NoteFollowReportBanner { event_id: prod.event_id.clone() }

                                    div { class: "rounded-2xl border border-border/80 bg-card p-5 space-y-5 shadow-xs",
                                        // Top status pills + ContentMenu
                                        div { class: "space-y-2.5",
                                            div { class: "flex items-start justify-between gap-2",
                                                div { class: "flex flex-wrap items-center gap-1.5",
                                                    span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-muted text-foreground",
                                                        if is_digital { "Digital" } else { "Physical" }
                                                    }
                                                    if let Some(ref cond) = prod.condition {
                                                        ConditionBadge { condition: cond.clone() }
                                                    }
                                                    match listing_status {
                                                        ListingStatus::Sold => rsx! {
                                                            span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-destructive/12 text-destructive", "Sold" }
                                                        },
                                                        ListingStatus::OutOfStock => rsx! {
                                                            span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-destructive/12 text-destructive", "Out of Stock" }
                                                        },
                                                        ListingStatus::PreOrder => rsx! {
                                                            span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-primary/15 text-primary", "Pre-Order" }
                                                        },
                                                        ListingStatus::Unlisted
                                                        | ListingStatus::Ended
                                                        | ListingStatus::Inactive
                                                        | ListingStatus::Deleted => rsx! {
                                                            span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-muted text-muted-foreground",
                                                                {listing_status.badge_label().unwrap_or("Unavailable")}
                                                            }
                                                        },
                                                        ListingStatus::Active => rsx! {
                                                            if is_variable_parent {
                                                                if !concrete_variations.is_empty() && has_in_stock_variation {
                                                                    span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-primary/15 text-primary",
                                                                        "Select Option"
                                                                    }
                                                                } else if !concrete_variations.is_empty() {
                                                                    span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-destructive/12 text-destructive",
                                                                        "Out of Stock"
                                                                    }
                                                                } else {
                                                                    span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-muted text-muted-foreground",
                                                                        "Options Unavailable"
                                                                    }
                                                                }
                                                            } else if let Some(s) = prod.stock {
                                                                span { class: "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 tabular-nums",
                                                                    "{s} in stock"
                                                                }
                                                            }
                                                        },
                                                    }
                                                    crate::components::attestations::AttestationSummaryPill {
                                                        assertion_ref: nostrblue_protocol::attestations::AssertionRef::Address(prod.coordinate.clone()),
                                                        assertion_kind: 30402,
                                                        fetch_on_mount: true,
                                                    }
                                                }
                                                crate::components::content_menu::ContentMenu {
                                                    content_type: crate::components::content_menu::ContentMenuType::Product,
                                                    author_pubkey: prod.pubkey.clone(),
                                                    naddr: prod.naddr.clone(),
                                                    event_id: Some(prod.event_id.clone()),
                                                    title: Some(prod.title.clone()),
                                                    assertion_ref: Some(
                                                        nostrblue_protocol::attestations::AssertionRef::Address(
                                                            prod.coordinate.clone(),
                                                        ),
                                                    ),
                                                }
                                            }

                                            h1 { class: "text-xl sm:text-2xl font-bold text-foreground leading-tight",
                                                "{prod.title}"
                                            }

                                            if prod.price_evidence_malformed {
                                                div { class: "rounded-xl border border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive",
                                                    "This listing carries conflicting price tags and cannot be checked out until the seller updates it."
                                                }
                                            }

                                            PriceDisplay {
                                                price: prod.price.clone(),
                                                large: true,
                                                show_secondary: true,
                                            }
                                        }

                                        // Product Variation Selector (excludes non-purchasable Variable parent)
                                        if selector_variants.len() > 1 {
                                            div { class: "pt-4 border-t border-border/60",
                                                ProductVariationSelector {
                                                    current: prod.clone(),
                                                    variants: selector_variants.clone(),
                                                    on_select_variant: move |next_p: Product| {
                                                        navigator.replace(crate::route_paths::shop_product_detail(&(next_p.naddr)));
                                                    },
                                                }
                                            }
                                        } else if is_variable_parent && concrete_variations.len() == 1 {
                                            {
                                                let only_var = concrete_variations[0].clone();
                                                let var_title = only_var.title.clone();
                                                let var_naddr = only_var.naddr.clone();
                                                let unavailable = !shop_store::is_product_directly_purchasable(&only_var);
                                                rsx! {
                                                    div { class: "pt-4 border-t border-border/60 space-y-2",
                                                        span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                                            "Options (1)"
                                                        }
                                                        div { class: "flex flex-wrap gap-2",
                                                            button {
                                                                r#type: "button",
                                                                class: if unavailable {
                                                                    "px-3 py-1.5 rounded-xl text-xs font-medium border border-border/60 bg-muted/35 text-muted-foreground/70 line-through transition cursor-pointer"
                                                                } else {
                                                                    "px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-card hover:border-primary/50 text-foreground transition cursor-pointer"
                                                                },
                                                                onclick: move |_| {
                                                                    navigator.replace(crate::route_paths::shop_product_detail(&var_naddr));
                                                                },
                                                                "{var_title}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Primary CTA Stack (blocks Variable parent direct purchase; includes Play Store digital-goods gating)
                                        if prod.is_family_selectable() {
                                            div { class: "pt-4 border-t border-border/60 space-y-2.5",
                                                if concrete_variations.is_empty() {
                                                    div { class: "rounded-xl border border-border bg-muted/40 px-3.5 py-3 text-xs text-muted-foreground text-center",
                                                        "No purchasable variations are currently available for this listing."
                                                    }
                                                } else if has_in_stock_variation {
                                                    div { class: "rounded-xl border border-primary/25 bg-primary/5 px-3.5 py-3 text-xs text-foreground text-center font-medium",
                                                        "Select an option above to choose a variation before adding to cart."
                                                    }
                                                    if concrete_variations.len() == 1 {
                                                        {
                                                            let first_naddr = concrete_variations[0].naddr.clone();
                                                            let first_title = concrete_variations[0].title.clone();
                                                            rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    class: "w-full py-3 px-4 rounded-xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                                    onclick: move |_| {
                                                                        navigator.replace(crate::route_paths::shop_product_detail(&first_naddr));
                                                                    },
                                                                    "Select {first_title}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    div { class: "rounded-xl border border-destructive/25 bg-destructive/5 px-3.5 py-3 text-xs text-destructive text-center font-medium",
                                                        "All variations of this listing are currently out of stock."
                                                    }
                                                }
                                            }
                                        } else if is_purchasable {
                                            div { class: "pt-4 border-t border-border/60 space-y-3",
                                                if allow_in_app_checkout {
                                                    div { class: "flex items-center justify-between gap-3",
                                                        span { class: "text-xs font-semibold text-muted-foreground uppercase tracking-wider",
                                                            "Quantity"
                                                        }
                                                        QuantitySelector {
                                                            quantity: qty_now,
                                                            max: prod.stock.unwrap_or(99),
                                                            on_change: move |q| quantity.set(q),
                                                        }
                                                    }
                                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                                        button {
                                                            r#type: "button",
                                                            class: "py-3 px-4 rounded-xl text-sm font-semibold border border-border bg-background hover:bg-accent text-foreground transition flex items-center justify-center gap-2 cursor-pointer",
                                                            onclick: move |_| {
                                                                shop_store::add_to_cart(prod_for_cart.clone(), qty_now);
                                                                added_to_cart.set(true);
                                                                toast.success(
                                                                    "Added to cart".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                );
                                                            },
                                                            ShoppingBagIcon { class: "w-4 h-4" }
                                                            if *added_to_cart.read() || in_cart_qty > 0 {
                                                                "Add More ({in_cart_qty})"
                                                            } else {
                                                                "Add to Cart"
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "py-3 px-4 rounded-xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition flex items-center justify-center gap-2 cursor-pointer",
                                                            onclick: move |_| {
                                                                shop_store::add_to_cart(prod_for_buy.clone(), qty_now);
                                                                navigator.push(crate::route_paths::shop_checkout());
                                                            },
                                                            "Buy Now"
                                                        }
                                                    }
                                                } else {
                                                    div { class: "space-y-2.5",
                                                        button {
                                                            r#type: "button",
                                                            class: "w-full py-3 px-4 rounded-xl text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition flex items-center justify-center gap-2 cursor-pointer",
                                                            onclick: move |_| {
                                                                open_seller_dm_with_context(&dm_pk_digital, &prod_for_dm_digital, &navigator);
                                                            },
                                                            MailIcon { class: "w-4 h-4" }
                                                            "Message Seller"
                                                        }
                                                        p { class: "text-[11px] text-muted-foreground text-center",
                                                            "Contact the seller directly via encrypted Nostr DM to arrange digital delivery."
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Secondary Actions: Wishlist, Ask AI, Message Seller, Zap, Owner Controls
                                        div { class: "pt-3 border-t border-border/60 flex flex-wrap items-center gap-2",
                                            PinSaveButton {
                                                content_type: crate::stores::pin_boards_store::PinContentType::Product,
                                                reference: crate::stores::pin_boards_store::PinReference::Coordinate {
                                                    address: prod.coordinate.clone(),
                                                    relay_hint: None,
                                                },
                                                title: Some(prod.title.clone()),
                                                image: prod.images.first().map(|img| img.url.clone()),
                                                domain_preset: Some(crate::stores::pin_boards_store::BoardDomainId::Wishlist),
                                                label: Some("Wishlist".to_string()),
                                            }
                                            {
                                                #[cfg(feature = "ai_chat")]
                                                {
                                                    let p_ai = prod_for_ai.clone();
                                                    let m_ai = merchant_name_for_ai.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            class: "inline-flex items-center justify-center gap-1.5 py-2 px-3 rounded-xl text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let payload = build_product_ai_payload(
                                                                    &p_ai,
                                                                    &m_ai,
                                                                    &shipping_opts.read(),
                                                                    avg_stars,
                                                                    review_count,
                                                                );
                                                                open_quick_ai(payload);
                                                            },
                                                            SparklesIcon { class: "w-3.5 h-3.5 text-primary" }
                                                            "Ask AI"
                                                        }
                                                    }
                                                }
                                                #[cfg(not(feature = "ai_chat"))]
                                                {
                                                    rsx! {}
                                                }
                                            }
                                            if !is_owner {
                                                button {
                                                    r#type: "button",
                                                    class: "flex-1 inline-flex items-center justify-center gap-1.5 py-2 px-3 rounded-xl text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                                                    onclick: move |_| {
                                                        open_seller_dm_with_context(&dm_pk, &prod_for_dm, &navigator);
                                                    },
                                                    MailIcon { class: "w-3.5 h-3.5" }
                                                    "Message Seller"
                                                }
                                                if lud16.as_deref().is_some_and(shop_store::is_valid_lightning_target)
                                                    || lud06.as_deref().is_some_and(shop_store::is_valid_lightning_target)
                                                {
                                                    button {
                                                        r#type: "button",
                                                        class: "inline-flex items-center justify-center gap-1.5 py-2 px-3 rounded-xl text-xs font-medium border border-border hover:bg-accent transition cursor-pointer",
                                                        onclick: move |_| show_zap_modal.set(true),
                                                        ZapOutlineIcon { class: "w-3.5 h-3.5 text-amber-500" }
                                                        "Zap"
                                                    }
                                                }
                                            }
                                            if is_owner {
                                                Link {
                                                    to: crate::route_paths::shop_product_edit(&(prod.naddr.clone())),
                                                    class: "flex-1 inline-flex items-center justify-center gap-1.5 py-2 px-3 rounded-xl text-xs font-semibold border border-border hover:bg-accent transition",
                                                    EditIcon { class: "w-3.5 h-3.5" }
                                                    "Edit Listing"
                                                }
                                                {
                                                    let currently_sold = prod.is_sold();
                                                    let na = prod.naddr.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            disabled: *updating_status.read(),
                                                            class: if currently_sold {
                                                                "py-2 px-3 rounded-xl text-xs font-semibold border border-emerald-500/60 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/10 transition cursor-pointer"
                                                            } else {
                                                                "py-2 px-3 rounded-xl text-xs font-semibold border border-amber-500/60 text-amber-600 dark:text-amber-400 hover:bg-amber-500/10 transition cursor-pointer"
                                                            },
                                                            onclick: move |_| {
                                                                updating_status.set(true);
                                                                let p = prod_for_status.clone();
                                                                let na = na.clone();
                                                                let target_sold = !currently_sold;
                                                                spawn(async move {
                                                                    if shop_store::set_product_sold_status(p, target_sold).await.is_ok()
                                                                        && let Ok(Some(u)) = shop_store::fetch_product_by_naddr(&na).await
                                                                    {
                                                                        product_override.set(Some(u));
                                                                    }
                                                                    updating_status.set(false);
                                                                });
                                                            },
                                                            if *updating_status.read() {
                                                                "Updating..."
                                                            } else if currently_sold {
                                                                "Relist Active"
                                                            } else {
                                                                "Mark Sold"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        // Digital Delivery Card
                                        if prod.has_digital_delivery() {
                                            div { class: "rounded-xl border border-primary/25 bg-primary/8 p-3.5 flex items-start gap-2.5 text-xs",
                                                DownloadIcon { class: "w-4 h-4 text-primary shrink-0 mt-0.5" }
                                                div {
                                                    span { class: "font-semibold text-foreground block", "Digital Delivery" }
                                                    if let Some(info) = prod.get_download_info() {
                                                        span { class: "text-muted-foreground block", "{info}" }
                                                    }
                                                }
                                            }
                                        }

                                        // Shipping Options / Weight-Banded Policy Preview
                                        if !is_digital && (!shipping_opts.read().is_empty() || !prod.shipping_options.is_empty()) {
                                            div { class: "pt-3 border-t border-border/60 space-y-2",
                                                span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground block",
                                                    "Shipping Options"
                                                }
                                                if *shipping_loading.read() {
                                                    p { class: "text-xs text-muted-foreground", "Loading shipping zones..." }
                                                } else if !shipping_opts.read().is_empty() {
                                                    div { class: "space-y-1.5",
                                                        for opt in shipping_opts.read().iter() {
                                                            div {
                                                                key: "{opt.coordinate}",
                                                                class: "rounded-xl bg-muted/40 border border-border/60 px-3 py-2 space-y-1 text-xs",
                                                                div { class: "flex items-center justify-between gap-2",
                                                                    span { class: "font-semibold text-foreground truncate", "{opt.title}" }
                                                                    span { class: "font-semibold text-primary shrink-0 tabular-nums",
                                                                        if opt.is_policy_table() {
                                                                            "Weight-calculated"
                                                                        } else {
                                                                            "{opt.display_price()}"
                                                                        }
                                                                    }
                                                                }
                                                                if let Some(ref table) = opt.policy_table {
                                                                    {
                                                                        let rule_count = table.domestic.as_ref().map_or(0, |z| z.rules.len())
                                                                            + table.international.as_ref().map_or(0, |z| z.rules.len());
                                                                        let free_dom = table.domestic.as_ref().and_then(|z| z.free_shipping_threshold_minor);
                                                                        let divisor = 10f64.powi(currency_fraction_digits(&table.currency) as i32);
                                                                        rsx! {
                                                                            p { class: "text-[11px] text-muted-foreground",
                                                                                "Ships from {table.origin_country} · {rule_count} destination rule(s)"
                                                                                if let Some(free) = free_dom {
                                                                                    {format!(" · Free domestic over {:.2} {}", free as f64 / divisor, table.currency)}
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                } else if let Some(dur) = opt.display_duration() {
                                                                    p { class: "text-[11px] text-muted-foreground", "Est. {dur}" }
                                                                }
                                                            }
                                                        }
                                                    }
                                                } else {
                                                    div { class: "flex flex-wrap gap-1.5",
                                                        for region in prod.shipping_options.iter() {
                                                            span { class: "px-2.5 py-0.5 rounded-full bg-muted text-xs", "{region}" }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        if prod.location.is_some() || prod.geohash.is_some() {
                                            {
                                                let map_query = if let Some(g) = prod
                                                    .geohash
                                                    .as_deref()
                                                    .filter(|g| nostrblue_protocol::places::Bounds::decode(g).is_some())
                                                {
                                                    Some(MapQuery::geohash(g).with_label(&prod.title).with_naddr(&prod.naddr))
                                                } else {
                                                    prod.location.as_deref().map(|loc| {
                                                        MapQuery::search(loc).with_label(&prod.title).with_naddr(&prod.naddr)
                                                    })
                                                };
                                                rsx! {
                                                    div { class: "pt-3 border-t border-border/60 flex items-center justify-between gap-2 text-xs",
                                                        div { class: "inline-flex items-center gap-1.5 text-muted-foreground min-w-0",
                                                            MapPinIcon { class: "w-3.5 h-3.5 shrink-0 text-primary" }
                                                            span { class: "truncate text-foreground font-medium",
                                                                {prod.location.clone().or_else(|| prod.geohash.clone()).unwrap_or_default()}
                                                            }
                                                        }
                                                        if let Some(query) = map_query {
                                                            Link {
                                                                to: crate::route_paths::maps_with_query(&(query)),
                                                                class: "text-primary font-semibold hover:underline shrink-0",
                                                                "View on Map"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Merchant Storefront + Web of Trust Card
                                    div { class: "space-y-2",
                                        div { class: "flex items-center justify-between gap-2",
                                            span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                                "Merchant"
                                            }
                                            ProfileTrustBadge {
                                                pubkey_hex: prod.pubkey.clone(),
                                                is_own_profile: is_owner,
                                                on_open_sheet: move |_| trust_sheet_open.set(true),
                                            }
                                        }
                                        MerchantCard {
                                            pubkey: prod.pubkey.clone(),
                                            product_count: Some(merchant_catalog.read().len()),
                                            review_count: Some(review_count),
                                            avg_rating: avg_stars.map(|s| s as f32),
                                        }
                                    }
                                }
                            }

                            // ── Shopper Reviews (Kind 31555, WoT-sorted + Aspect Bars) ──
                            section { class: "pt-6 border-t border-border space-y-5",
                                div { class: "flex flex-wrap items-center justify-between gap-3",
                                    div {
                                        h2 { class: "text-lg font-bold text-foreground", "Shopper Reviews" }
                                        p { class: "text-xs text-muted-foreground",
                                            "Reviews from your Web of Trust appear first."
                                        }
                                    }
                                    if *nostr_client::HAS_SIGNER.read() && !is_owner {
                                        button {
                                            r#type: "button",
                                            class: "px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                            onclick: move |_| show_review_form.with_mut(|v| *v = !*v),
                                            if *show_review_form.read() { "Close Review Form" } else { "Write a Review" }
                                        }
                                    }
                                }

                                if *show_review_form.read() {
                                    ReviewForm {
                                        product_coordinate: coord_for_review.clone(),
                                        on_submitted: move |_| {
                                            show_review_form.set(false);
                                            let coord = coord_for_review.clone();
                                            spawn(async move {
                                                if let Ok(r) = shop_store::fetch_product_reviews(&coord).await {
                                                    reviews.set(r);
                                                }
                                            });
                                        },
                                    }
                                }

                                if let Some(stars) = avg_stars {
                                    div { class: "rounded-2xl border border-border bg-card p-5 grid grid-cols-1 sm:grid-cols-2 gap-5 items-center",
                                        div { class: "space-y-1",
                                            div { class: "flex items-center gap-2",
                                                StarFilledIcon { class: "w-6 h-6 text-amber-500" }
                                                span { class: "text-3xl font-bold text-foreground tabular-nums", {format!("{stars:.1}")} }
                                                span { class: "text-sm text-muted-foreground", "/ 5.0 · {review_count} reviews" }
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
                                                    div { key: "rev-bar-{lbl}", class: "flex items-center gap-2.5 text-xs",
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
                                    div { class: "rounded-2xl border border-border/70 bg-muted/20 p-8 text-center text-xs text-muted-foreground",
                                        "No shopper reviews yet. Be the first to review this item."
                                    }
                                } else {
                                    div { class: "space-y-3",
                                        for review in sorted_reviews.iter() {
                                            ReviewCard { key: "{review.event_id}", review: review.clone() }
                                        }
                                    }
                                }
                            }

                            // ── Public Product Q&A (NIP-22 Kind 1111) ──
                            section { class: "pt-6 border-t border-border space-y-4",
                                div { class: "flex items-center gap-2",
                                    MessageCircleIcon { class: "w-4.5 h-4.5 text-primary" }
                                    h2 { class: "text-lg font-bold text-foreground",
                                        "Questions & Answers ({qa_comments.read().len()})"
                                    }
                                }
                                if *nostr_client::HAS_SIGNER.read() {
                                    div { class: "flex gap-2",
                                        input {
                                            r#type: "text",
                                            class: "flex-1 px-3.5 py-2.5 rounded-xl border border-border bg-card text-sm",
                                            placeholder: "Ask a public question about sizing, shipping, or compatibility...",
                                            value: "{qa_input}",
                                            oninput: move |evt| qa_input.set(evt.value()),
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: *qa_sending.read() || qa_input.read().trim().is_empty(),
                                            class: "inline-flex items-center gap-1.5 px-4 py-2.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                            onclick: move |_| {
                                                let body = qa_input.read().trim().to_string();
                                                if body.is_empty() {
                                                    return;
                                                }
                                                let coord = coord_for_qa.clone();
                                                let merch_pk = author_for_qa.clone();
                                                qa_sending.set(true);
                                                spawn(async move {
                                                    if let Ok(()) = publish_product_qa_comment(&coord, &merch_pk, body).await {
                                                        qa_input.set(String::new());
                                                        if let Ok(updated) = fetch_product_qa_comments(coord).await {
                                                            qa_comments.set(updated);
                                                        }
                                                    }
                                                    qa_sending.set(false);
                                                });
                                            },
                                            SendIcon { class: "w-3.5 h-3.5" }
                                            "Ask"
                                        }
                                    }
                                }
                                if qa_comments.read().is_empty() {
                                    p { class: "text-xs text-muted-foreground", "No public questions yet." }
                                } else {
                                    div { class: "space-y-2.5",
                                        for comment in qa_comments.read().iter() {
                                            {
                                                let pk = comment.pubkey.to_hex();
                                                let is_seller_reply = pk.eq_ignore_ascii_case(&prod.pubkey);
                                                let name = profiles::get_profile_tracked(&pk)
                                                    .and_then(|p| p.display_name.or(p.name))
                                                    .filter(|s| !s.trim().is_empty())
                                                    .unwrap_or_else(|| format_npub_short(&pk));
                                                rsx! {
                                                    div {
                                                        key: "qa-{comment.id}",
                                                        class: "rounded-xl border border-border/70 bg-card p-3.5 space-y-1.5",
                                                        div { class: "flex items-center gap-2 text-xs",
                                                            span { class: "font-semibold text-foreground", "{name}" }
                                                            WotAuthorCue { author_pubkey: pk.clone() }
                                                            if is_seller_reply {
                                                                span { class: "px-1.5 py-0.5 rounded bg-primary/12 text-primary text-[10px] font-semibold",
                                                                    "Seller"
                                                                }
                                                            }
                                                        }
                                                        p { class: "text-sm text-foreground/90 whitespace-pre-wrap",
                                                            "{comment.content}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // ── More from this Merchant ──
                            if !more_from_merchant.is_empty() {
                                section { class: "pt-6 border-t border-border space-y-3",
                                    h2 { class: "text-base font-bold text-foreground",
                                        "More from {merchant_name}"
                                    }
                                    div { class: "grid grid-cols-2 sm:grid-cols-4 gap-4",
                                        for item in more_from_merchant.iter() {
                                            ProductGridCardRow {
                                                key: "more-{item.coordinate}",
                                                product: item.clone(),
                                                show_merchant: false,
                                            }
                                        }
                                    }
                                }
                            }

                            ProfileTrustSheet {
                                open: trust_sheet_open,
                                pubkey_hex: prod.pubkey.clone(),
                                display_name: merchant_name.clone(),
                                ore_stats,
                            }

                            if *show_zap_modal.read() {
                                ZapModal {
                                    recipient_pubkey: prod.pubkey.clone(),
                                    recipient_name: merchant_name.clone(),
                                    lud16,
                                    lud06,
                                    on_close: move |_| show_zap_modal.set(false),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn fetch_product_qa_comments(product_coordinate: String) -> Result<Vec<NostrEvent>, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let mut filter = Filter::new().kind(Kind::Comment).limit(50);
    if let Ok(tag) = SingleLetterTag::from_char('A') {
        filter = filter.custom_tag(tag, product_coordinate);
    }
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to fetch Q&A comments: {e}"))?;
    let mut list: Vec<NostrEvent> = events.into_iter().collect();
    list.sort_compact_by_key(|e| e.created_at);
    Ok(list)
}

async fn publish_product_qa_comment(
    product_coordinate: &str,
    merchant_pubkey: &str,
    content: String,
) -> Result<(), String> {
    let mut tags = vec![
        Tag::custom("A", vec![product_coordinate.to_string()]),
        Tag::custom("K", vec!["30402".to_string()]),
        Tag::custom("a", vec![product_coordinate.to_string()]),
        Tag::custom("k", vec!["30402".to_string()]),
    ];
    if let Ok(pk) = nostr::key::PublicKey::from_hex(merchant_pubkey) {
        tags.push(Tag::custom("P", vec![pk.to_hex()]));
        tags.push(Tag::public_key(pk));
    }
    crate::stores::publish_queue::enqueue_builder(
        EventBuilder::new(Kind::Comment, content).tags(tags),
        crate::stores::publish_queue::types::QueueEventType::Shop,
    )
    .await
    .map_err(|e| format!("Failed to publish question: {e}"))?;
    Ok(())
}
