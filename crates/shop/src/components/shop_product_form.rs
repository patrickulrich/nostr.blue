//! Product & Variation Matrix Composer (`ShopProductForm` — NIP-99 Kind 30402).
//!
//! Open Markets v2 product composer supporting:
//! - Single products AND multi-variation Product Families (Size × Color matrix)
//! - `ComposerMediaTray` + `BlossomLibraryPicker` with photo reorder & NIP-92 `imeta` alt text
//! - Markdown Write | Preview description editor (`SanitizedMarkdown`)
//! - Visibility (`on-sale` / `pre-order` / `hidden`), Weight & Dimensions + live
//!   oversize advisory warnings, per-item v2 shipping adjustments, and Digital Delivery fields
//! - `NostrPublishOptionsBar` (NIP-36 Content Warning, Relay & Tag Inspectors) +
//!   Commerce Relay Fanout transparency

use crate::components::composer::{
    ComposerCard, ComposerField, ComposerMediaItem, ComposerMediaTray, ComposerSegmentedControl,
    ComposerShell, ComposerTagChips, ComposerWidth, NostrOptionsCaps, NostrOptionsState,
    NostrPublishOptionsBar, SegmentedOption,
};
use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, EyeIcon, MapPinIcon, RadioIcon, XIcon,
};
use crate::components::{BlossomLibraryPicker, SanitizedMarkdown};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::shop_store::{
    self, fetch_product_by_naddr, publish_product, publish_product_family, update_product,
    ProductFormData, ProductVariationRow,
};
use crate::utils::nip99::{
    Product, ProductImage, ProductShippingAdjustments, ProductType, ProductVisibility,
};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_protocol::nip99_commerce::{
    is_valid_currency_code, normalize_currency_identity, parse_dimensions_cm,
    shipping_dimension_warnings, validate_amount_for_currency,
    validate_decimal_precision_for_currency, weight_to_grams, ProductShippingOptionRef,
    SourcePriceQuote,
};

const CURRENCY_CHOICES: &[(&str, &str)] = &[
    ("sats", "Sats"),
    ("BTC", "BTC"),
    #[cfg(feature = "bch")]
    ("BCH", "BCH (Bitcoin Cash)"),
    #[cfg(feature = "bch")]
    ("bch-sat", "BCH sats (Bitcoin Cash)"),
    #[cfg(feature = "scruple")]
    ("XSL", "XSL (Scruple)"),
    #[cfg(feature = "scruple")]
    ("grains", "Grains (Scruple)"),
    ("USD", "USD"),
    ("EUR", "EUR"),
    ("GBP", "GBP"),
    ("CAD", "CAD"),
    ("AUD", "AUD"),
    ("JPY", "JPY"),
    ("BRL", "BRL"),
];

const PRODUCT_NOSTR_CAPS: NostrOptionsCaps = NostrOptionsCaps {
    content_warning: true,
    protected_event: false,
    zap_splits: false,
    zapraiser: false,
    schedule: false,
    promote_to_feed: false,
    relay_inspector: true,
    tag_inspector: true,
};

#[derive(Clone)]
struct Kept {
    d_tag: String,
    coordinate: String,
    published_at: Option<u64>,
    status: Option<String>,
    product_type: ProductType,
    parent_product: Option<String>,
    specs: Vec<(String, String)>,
    sku: Option<String>,
    price_frequency: Option<String>,
    image_metas: Vec<ProductImage>,
    shipping_option_refs: Vec<ProductShippingOptionRef>,
    collections: Vec<String>,
    event_market_refs: Vec<String>,
    file_size: Option<u64>,
}

impl Kept {
    fn new() -> Self {
        Self {
            d_tag: String::new(),
            coordinate: String::new(),
            published_at: None,
            status: None,
            product_type: ProductType::Simple,
            parent_product: None,
            specs: Vec::new(),
            sku: None,
            price_frequency: None,
            image_metas: Vec::new(),
            shipping_option_refs: Vec::new(),
            collections: Vec::new(),
            event_market_refs: Vec::new(),
            file_size: None,
        }
    }

    fn of(product: &Product, event_market_refs: Vec<String>) -> Self {
        Self {
            d_tag: product.d_tag.clone(),
            coordinate: product.coordinate.clone(),
            published_at: product.published_at.or(Some(product.created_at)),
            status: product.status.clone(),
            product_type: product.product_type,
            parent_product: product.parent_product.clone(),
            specs: product
                .specs
                .iter()
                .map(|s| (s.key.clone(), s.value.clone()))
                .collect(),
            sku: None,
            price_frequency: product.price.frequency.clone(),
            image_metas: product.images.clone(),
            shipping_option_refs: product.shipping_option_refs.clone(),
            collections: product.collections.clone(),
            event_market_refs,
            file_size: product.file_size,
        }
    }
}

fn parse_weight_to_grams(val: &str, unit: &str) -> Option<u64> {
    let n = val.trim().parse::<f64>().ok()?;
    weight_to_grams(n, unit)
}

fn parse_dims_to_cm(dims: &str, unit: &str) -> Option<(f64, f64, f64)> {
    parse_dimensions_cm(dims, unit)
}

fn generate_variation_rows(
    axis1_name: &str,
    axis1_vals: &str,
    axis2_name: &str,
    axis2_vals: &str,
    default_price: f64,
    default_stock: Option<u32>,
) -> Vec<ProductVariationRow> {
    let a1_name = axis1_name.trim();
    let v1: Vec<String> = axis1_vals
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if a1_name.is_empty() || v1.is_empty() {
        return Vec::new();
    }
    let a2_name = axis2_name.trim();
    let v2: Vec<String> = if a2_name.is_empty() {
        Vec::new()
    } else {
        axis2_vals
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };

    let mut rows = Vec::new();
    if v2.is_empty() {
        for val in v1 {
            rows.push(ProductVariationRow {
                label: val.clone(),
                specs: vec![(a1_name.to_ascii_lowercase(), val)],
                price_amount: default_price,
                stock: default_stock,
                sku: String::new(),
                image_override: None,
            });
        }
    } else {
        for val1 in &v1 {
            for val2 in &v2 {
                rows.push(ProductVariationRow {
                    label: format!("{val1} / {val2}"),
                    specs: vec![
                        (a1_name.to_ascii_lowercase(), val1.clone()),
                        (a2_name.to_ascii_lowercase(), val2.clone()),
                    ],
                    price_amount: default_price,
                    stock: default_stock,
                    sku: String::new(),
                    image_override: None,
                });
            }
        }
    }
    rows
}

#[component]
pub fn ShopProductForm(naddr: Option<String>) -> Element {
    let editing = naddr.is_some();
    let mut title = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut desc_preview = use_signal(|| false);
    let mut price = use_signal(String::new);
    let mut currency = use_signal(|| "sats".to_string());
    let mut visibility = use_signal(|| ProductVisibility::OnSale);
    let mut media_items = use_signal(Vec::<ComposerMediaItem>::new);
    let mut show_blossom_picker = use_signal(|| false);

    let mut is_digital = use_signal(|| false);
    let mut stock = use_signal(String::new);
    let mut categories = use_signal(Vec::<String>::new);
    let mut selected_shipping_coords = use_signal(Vec::<String>::new);
    let mut condition = use_signal(|| "new".to_string());
    let mut location = use_signal(String::new);
    let mut geohash = use_signal(String::new);
    let mut locating = use_signal(|| false);

    // Physical weight, dimensions & v2 shipping adjustments
    let mut weight_value = use_signal(String::new);
    let mut weight_unit = use_signal(|| "g".to_string());
    let mut dim_value = use_signal(String::new);
    let mut dim_unit = use_signal(|| "cm".to_string());
    let mut weight_allowance_g = use_signal(String::new);
    let mut handling_amount = use_signal(String::new);

    // Digital public metadata fields (private download URLs / license keys are NEVER published
    // on public `kind:30402` listings; they are delivered privately after payment via NIP-17).
    let mut content_hash = use_signal(String::new);
    let mut file_type = use_signal(String::new);
    let mut legacy_public_digital_secrets = use_signal(|| false);

    // Nostr publish options (NIP-36 Content Warning, Relay/Tag inspector)
    let nostr_opts = use_signal(NostrOptionsState::default);

    // Variation Matrix builder (create mode)
    let mut has_variations = use_signal(|| false);
    let mut axis1_name = use_signal(|| "Size".to_string());
    let mut axis1_vals = use_signal(String::new);
    let mut axis2_name = use_signal(String::new);
    let mut axis2_vals = use_signal(String::new);
    let mut variation_rows = use_signal(Vec::<ProductVariationRow>::new);

    let mut kept = use_signal(Kept::new);
    let mut loading = use_signal(|| editing);
    let mut load_error = use_signal(|| None::<String>);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);

    // Load seller's Kind-30406 shipping options (flat zones & weight-banded policies),
    // Kind-30405 collections (for collection shipping inheritance), and products when editing.
    use_effect(move || {
        spawn(async move {
            let _ = shop_store::fetch_my_shipping_options().await;
            let _ = shop_store::fetch_my_collections().await;
            if editing && shop_store::MY_PRODUCTS.peek().is_empty() {
                let _ = shop_store::fetch_my_products().await;
            }
        });
    });

    let form_hash = use_memo(move || {
        let imgs = media_items
            .read()
            .iter()
            .map(|m| m.url.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let cats = categories.read().join(",");
        let ship_coords = selected_shipping_coords.read().join(",");
        calculate_multi_hash(&[
            &title.read(),
            &description.read(),
            &price.read(),
            &currency.read(),
            visibility.read().as_str(),
            &imgs,
            &stock.read(),
            &cats,
            &ship_coords,
            &condition.read(),
            &location.read(),
            &geohash.read(),
            &weight_value.read(),
            &weight_unit.read(),
            &dim_value.read(),
            &dim_unit.read(),
            &weight_allowance_g.read(),
            &handling_amount.read(),
            &content_hash.read(),
            &file_type.read(),
            if *is_digital.read() { "digital" } else { "physical" },
        ])
    });
    let unsaved = use_unsaved_changes(form_hash);

    let stale = use_stale_guard();
    let mut nostr_opts_load = nostr_opts;
    use_effect(use_reactive(&naddr, move |naddr| {
        let Some(naddr) = naddr else { return };
        let stamp = stale.bump();
        spawn(async move {
            loading.set(true);
            load_error.set(None);
            let fetched = fetch_product_by_naddr(&naddr).await;
            if stale.is_stale(stamp) {
                return;
            }
            match fetched {
                Ok(Some(product)) => {
                    let event_market_refs = shop_store::fetch_product_event_market_refs(
                        &product.coordinate,
                        &product.event_id,
                    )
                    .await;
                    if stale.is_stale(stamp) {
                        return;
                    }
                    title.set(product.title.clone());
                    description.set(product.description.clone().unwrap_or_default());
                    price.set(product.price.amount.to_string());
                    currency.set(product.price.currency.clone());
                    visibility.set(product.visibility);
                    is_digital.set(product.format.is_digital());
                    if let Some(s) = product.stock {
                        stock.set(s.to_string());
                    }
                    categories.set(product.categories.clone());
                    let mut coords: Vec<String> = Vec::new();
                    for r in &product.shipping_option_refs {
                        if let Some(canon) =
                            shop_store::canonicalize_product_shipping_option_coord(&r.coordinate)
                            && !coords.contains(&canon)
                        {
                            coords.push(canon);
                        }
                    }
                    for raw in &product.shipping_options {
                        if let Some(canon) =
                            shop_store::canonicalize_product_shipping_option_coord(raw)
                            && !coords.contains(&canon)
                        {
                            coords.push(canon);
                        }
                    }
                    selected_shipping_coords.set(coords);
                    media_items.set(
                        product
                            .images
                            .iter()
                            .map(|i| ComposerMediaItem {
                                url: i.url.clone(),
                                alt: i.alt.clone().unwrap_or_default(),
                                is_video: false,
                            })
                            .collect(),
                    );
                    if let Some(c) = product.condition.clone() {
                        condition.set(c);
                    }
                    location.set(product.location.clone().unwrap_or_default());
                    geohash.set(product.geohash.clone().unwrap_or_default());
                    if let Some((w, ref u)) = product.weight {
                        weight_value.set(w.to_string());
                        weight_unit.set(u.clone());
                    }
                    if let Some((ref d, ref u)) = product.dimensions {
                        dim_value.set(d.clone());
                        dim_unit.set(u.clone());
                    }
                    if let Some(ref adj) = product.shipping_adjustments {
                        if let Some(wa) = adj.weight_allowance_grams {
                            weight_allowance_g.set(wa.to_string());
                        }
                        if let Some(ref h) = adj.handling {
                            handling_amount.set(format!("{}", h.amount));
                        }
                    }
                    legacy_public_digital_secrets.set(
                        product.download_url.is_some() || product.license_key.is_some(),
                    );
                    content_hash.set(product.content_hash.clone().unwrap_or_default());
                    file_type.set(product.file_type.clone().unwrap_or_default());
                    if let Some(ref cw) = product.content_warning {
                        let mut st = nostr_opts_load.peek().clone();
                        st.is_sensitive = true;
                        st.sensitive_reason = cw.clone();
                        nostr_opts_load.set(st);
                    }
                    kept.set(Kept::of(&product, event_market_refs));
                    unsaved.mark_saved(*form_hash.read());
                }
                Ok(None) => load_error.set(Some("Product not found".to_string())),
                Err(e) => load_error.set(Some(e)),
            }
            loading.set(false);
        });
    }));

    let price_valid = {
        let p_str = price.read();
        let cur = currency.read();
        let trimmed = p_str.trim();
        !trimmed.is_empty()
            && is_valid_currency_code(&cur)
            && validate_decimal_precision_for_currency(trimmed, &cur).is_ok()
            && trimmed
                .parse::<f64>()
                .is_ok_and(|p| p.is_finite() && p > 0.0 && validate_amount_for_currency(p, &cur).is_ok())
    };
    let can_submit = !*loading.read()
        && load_error.read().is_none()
        && !*success.read()
        && !*saving.read()
        && !title.read().trim().is_empty()
        && price_valid;

    // Live dimension/weight advisory hints
    let dim_warnings = if *is_digital.read() {
        Vec::new()
    } else {
        let wg = parse_weight_to_grams(&weight_value.read(), &weight_unit.read());
        let dm = parse_dims_to_cm(&dim_value.read(), &dim_unit.read());
        shipping_dimension_warnings(wg, dm)
    };

    // Sibling variations when editing a Variable parent or Variation child
    let sibling_variations: Vec<Product> = if editing {
        let k = kept.read();
        let parent_coord = if k.product_type == ProductType::Variable {
            Some(k.coordinate.clone())
        } else {
            k.parent_product.clone()
        };
        if let Some(p_coord) = parent_coord {
            let norm_parent = shop_store::normalize_shop_coord(&p_coord);
            let norm_self = shop_store::normalize_shop_coord(&k.coordinate);
            shop_store::MY_PRODUCTS
                .read()
                .iter()
                .filter(|p| {
                    shop_store::normalize_shop_coord(&p.coordinate) == norm_parent
                        || p.parent_product
                            .as_deref()
                            .is_some_and(|pp| shop_store::normalize_shop_coord(pp) == norm_parent)
                })
                .filter(|p| shop_store::normalize_shop_coord(&p.coordinate) != norm_self)
                .cloned()
                .collect()
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let handle_submit = use_callback(move |_: ()| {
        if *saving.peek() || *loading.peek() || *success.peek() {
            return;
        }
        error.set(None);
        let is_digital_val = *is_digital.read();
        let cur = currency.read().trim().to_string();
        if !is_valid_currency_code(&cur) {
            error.set(Some(format!("Unsupported currency code '{cur}'.")));
            return;
        }
        let price_str = price.read().trim().to_string();
        if let Err(e) = validate_decimal_precision_for_currency(&price_str, &cur) {
            error.set(Some(format!("Invalid price: {e}")));
            return;
        }
        let price_amount = match price_str.parse::<f64>() {
            Ok(v) if v.is_finite() && v > 0.0 => v,
            _ => {
                error.set(Some("Price must be a positive number.".to_string()));
                return;
            }
        };
        if let Err(e) = validate_amount_for_currency(price_amount, &cur) {
            error.set(Some(format!("Invalid price: {e}")));
            return;
        }

        let stock_str = stock.read().trim().to_string();
        let stock_opt = if stock_str.is_empty() {
            None
        } else {
            match stock_str.parse::<u32>() {
                Ok(n) => Some(n),
                Err(_) => {
                    error.set(Some(
                        "Stock quantity must be a whole number (0 or higher), or blank for unlimited."
                            .to_string(),
                    ));
                    return;
                }
            }
        };

        let Kept {
            d_tag,
            published_at,
            status,
            product_type,
            parent_product,
            specs,
            sku,
            price_frequency,
            image_metas: kept_image_metas,
            shipping_option_refs: kept_shipping_refs,
            collections,
            event_market_refs,
            file_size,
            ..
        } = kept.read().clone();

        // Physical weight & dimensions: normalize strictly to integer `"g"` and `"cm"` (`P1-145`).
        let weight_opt = if is_digital_val {
            None
        } else {
            let w_raw = weight_value.read().trim().to_string();
            if w_raw.is_empty() {
                None
            } else {
                let w_unit = weight_unit.read().clone();
                match parse_weight_to_grams(&w_raw, &w_unit) {
                    Some(grams) => Some((grams as f64, "g".to_string())),
                    None => {
                        error.set(Some(
                            "Item weight must be a positive number (g, kg, oz, or lb).".to_string(),
                        ));
                        return;
                    }
                }
            }
        };
        let dims_opt = if is_digital_val {
            None
        } else {
            let d_raw = dim_value.read().trim().to_string();
            if d_raw.is_empty() {
                None
            } else {
                let d_unit = dim_unit.read().clone();
                match parse_dims_to_cm(&d_raw, &d_unit) {
                    Some((l, w, h)) => {
                        let li = l.round().max(1.0) as u64;
                        let wi = w.round().max(1.0) as u64;
                        let hi = h.round().max(1.0) as u64;
                        Some((format!("{li}x{wi}x{hi}"), "cm".to_string()))
                    }
                    None => {
                        error.set(Some(
                            "Dimensions must be three positive numbers like 20x15x5 (cm, mm, m, in, or ft)."
                                .to_string(),
                        ));
                        return;
                    }
                }
            }
        };

        // Per-product shipping adjustments: fail closed on invalid input and emit canonical currency (`P1-146`).
        let adj_opt = if is_digital_val {
            None
        } else {
            let wa_raw = weight_allowance_g.read().trim().to_string();
            let wa = if wa_raw.is_empty() {
                None
            } else {
                match wa_raw.parse::<u64>() {
                    Ok(0) => None,
                    Ok(v) => Some(v),
                    Err(_) => {
                        error.set(Some(
                            "Extra packing weight must be a whole number of grams.".to_string(),
                        ));
                        return;
                    }
                }
            };
            let h_raw = handling_amount.read().trim().to_string();
            let h = if h_raw.is_empty() {
                None
            } else {
                if let Err(e) = validate_decimal_precision_for_currency(&h_raw, &cur) {
                    error.set(Some(format!("Invalid per-item handling fee: {e}")));
                    return;
                }
                let parsed = match h_raw.parse::<f64>() {
                    Ok(v) if v.is_finite() && v >= 0.0 => v,
                    _ => {
                        error.set(Some(
                            "Per-item handling fee must be a valid non-negative number."
                                .to_string(),
                        ));
                        return;
                    }
                };
                if parsed == 0.0 {
                    None
                } else {
                    if let Err(e) = validate_amount_for_currency(parsed, &cur) {
                        error.set(Some(format!("Invalid per-item handling fee: {e}")));
                        return;
                    }
                    let canonical_cur = normalize_currency_identity(&cur);
                    Some(SourcePriceQuote {
                        amount: parsed,
                        currency: canonical_cur.clone(),
                        normalized_currency: canonical_cur,
                    })
                }
            };
            if wa.is_some() || h.is_some() {
                Some(ProductShippingAdjustments {
                    weight_allowance_grams: wa,
                    handling: h,
                })
            } else {
                None
            }
        };

        // Reconcile validated `30406:`/`30405:` shipping coordinates & preserve `extra_cost` (`P1-117`, `P1-145`, `P1-150`).
        let mut shipping_options: Vec<String> = Vec::new();
        let mut shipping_option_refs: Vec<ProductShippingOptionRef> = Vec::new();
        if !is_digital_val {
            for raw in selected_shipping_coords.read().iter() {
                let Some(canon) = shop_store::canonicalize_product_shipping_option_coord(raw) else {
                    error.set(Some(format!(
                        "Invalid shipping coordinate '{raw}'; only Kind-30406 or Kind-30405 coordinates are allowed."
                    )));
                    return;
                };
                if shipping_options.contains(&canon) {
                    continue;
                }
                let preserved = kept_shipping_refs
                    .iter()
                    .find(|r| {
                        shop_store::canonicalize_product_shipping_option_coord(&r.coordinate)
                            .as_deref()
                            == Some(canon.as_str())
                    });
                let extra_cost = if let Some(prev) = preserved {
                    if prev.extra_cost_malformed {
                        error.set(Some(format!(
                            "Shipping option '{canon}' has malformed extra_cost; remove and re-add it."
                        )));
                        return;
                    }
                    if let Some(ec) = prev.extra_cost
                        && let Err(e) = validate_amount_for_currency(ec, &cur)
                    {
                        error.set(Some(format!(
                            "Preserved shipping extra_cost for '{canon}' is invalid for {cur}: {e}"
                        )));
                        return;
                    }
                    prev.extra_cost
                } else {
                    None
                };
                shipping_options.push(canon.clone());
                let d_tag = canon.splitn(3, ':').nth(2).map(str::to_string);
                shipping_option_refs.push(ProductShippingOptionRef {
                    coordinate: canon,
                    d_tag,
                    extra_cost,
                    extra_cost_malformed: false,
                });
            }
        }

        let loc_opt = {
            let l = location.read().trim().to_string();
            (!l.is_empty()).then_some(l)
        };
        let geo_opt = {
            let g = geohash.read().trim().to_ascii_lowercase();
            (!g.is_empty()).then_some(g)
        };
        let opt_str = |s: &Signal<String>| {
            let v = s.read().trim().to_string();
            (!v.is_empty()).then_some(v)
        };
        let cw_opt = {
            let opts = nostr_opts.read();
            if opts.is_sensitive {
                Some(opts.sensitive_reason.trim().to_string())
            } else {
                None
            }
        };

        // Reconcile media items with preserved NIP-92 `imeta` fields (`dimensions`, `blurhash`, `mime`).
        let current_media = media_items.read().clone();
        let images: Vec<String> = current_media.iter().map(|m| m.url.clone()).collect();
        let image_metas: Vec<ProductImage> = current_media
            .iter()
            .enumerate()
            .map(|(idx, m)| {
                let mut meta = kept_image_metas
                    .iter()
                    .find(|km| km.url == m.url)
                    .cloned()
                    .unwrap_or_else(|| ProductImage {
                        url: m.url.clone(),
                        dimensions: None,
                        sort_order: Some(idx as i32),
                        alt: None,
                        blurhash: None,
                        mime: None,
                    });
                meta.sort_order = Some(idx as i32);
                let alt_trimmed = m.alt.trim();
                if !alt_trimmed.is_empty() {
                    meta.alt = Some(alt_trimmed.to_string());
                } else {
                    meta.alt = None;
                }
                meta
            })
            .collect();

        let rows_for_family = if !editing && *has_variations.read() {
            variation_rows.read().clone()
        } else {
            Vec::new()
        };
        for (idx, row) in rows_for_family.iter().enumerate() {
            if !row.price_amount.is_finite() || row.price_amount <= 0.0 {
                error.set(Some(format!(
                    "Variation #{} ('{}') must have a positive price.",
                    idx + 1,
                    row.label
                )));
                return;
            }
            if let Err(e) = validate_amount_for_currency(row.price_amount, &cur) {
                error.set(Some(format!(
                    "Variation #{} ('{}') price invalid: {e}",
                    idx + 1,
                    row.label
                )));
                return;
            }
        }

        let form_data = ProductFormData {
            title: title.read().clone(),
            description: description.read().clone(),
            price_amount,
            price_currency: cur,
            price_frequency,
            images,
            image_metas,
            categories: categories.read().clone(),
            is_digital: is_digital_val,
            stock: stock_opt,
            specs,
            sku,
            shipping_options,
            shipping_option_refs,
            collections,
            event_market_refs,
            condition: if is_digital_val {
                None
            } else {
                Some(condition.read().clone())
            },
            published_at,
            status,
            location: loc_opt,
            geohash: geo_opt,
            summary_override: None,
            product_type,
            parent_product,
            visibility: *visibility.read(),
            weight: weight_opt,
            dimensions: dims_opt,
            shipping_adjustments: adj_opt,
            download_url: None,
            license_key: None,
            content_hash: if is_digital_val { opt_str(&content_hash) } else { None },
            file_size: if is_digital_val { file_size } else { None },
            file_type: if is_digital_val { opt_str(&file_type) } else { None },
            content_warning: cw_opt,
        };

        saving.set(true);
        spawn(async move {
            let saved = if editing {
                update_product(&d_tag, form_data).await.map(|_| ())
            } else if !rows_for_family.is_empty() {
                publish_product_family(form_data, rows_for_family)
                    .await
                    .map(|_| ())
            } else {
                publish_product(form_data).await.map(|_| ())
            };
            match saved {
                Ok(()) => {
                    unsaved.mark_saved(*form_hash.read());
                    success.set(true);
                }
                Err(e) => error.set(Some(e)),
            }
            saving.set(false);
        });
    });

    let my_shipping = shop_store::MY_SHIPPING_OPTIONS.read().clone();
    let my_collections = shop_store::MY_COLLECTIONS.read().clone();
    let has_policy_table = my_shipping.iter().any(|s| s.policy_table.is_some());
    let collections_with_shipping: Vec<_> = my_collections
        .iter()
        .filter(|c| !c.shipping_options.is_empty())
        .collect();
    let known_coords: std::collections::HashSet<String> = my_shipping
        .iter()
        .filter_map(|s| shop_store::canonicalize_product_shipping_option_coord(&s.coordinate))
        .chain(
            collections_with_shipping
                .iter()
                .filter_map(|c| shop_store::canonicalize_product_shipping_option_coord(&c.coordinate)),
        )
        .collect();
    let external_selected_coords: Vec<String> = selected_shipping_coords
        .read()
        .iter()
        .filter(|c| !known_coords.contains(c.as_str()))
        .cloned()
        .collect();
    let fanout_enabled = *shop_store::COMMERCE_RELAY_FANOUT.read();

    let preview_tags: Vec<Vec<String>> = {
        let mut tags = vec![
            vec!["title".to_string(), title.read().clone()],
            vec![
                "price".to_string(),
                price.read().clone(),
                currency.read().clone(),
            ],
            vec!["visibility".to_string(), visibility.read().as_str().to_string()],
        ];
        for c in categories.read().iter() {
            tags.push(vec!["t".to_string(), c.clone()]);
        }
        tags
    };

    rsx! {
        document::Title {
            if editing {
                "Edit Product · Marketplace · nostr.blue"
            } else {
                "New Product · Marketplace · nostr.blue"
            }
        }
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-emerald-500"),
            title: if editing {
                "Edit Product".to_string()
            } else {
                "New Product".to_string()
            },
            subtitle: Some("NIP-99 Kind 30402 · Open Markets v2 listing & variations".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::shop_merchant().into()),
            submit_label: if editing {
                tr("common.save")
            } else if *has_variations.read() && !variation_rows.read().is_empty() {
                format!("{} ({})", tr("common.publish"), variation_rows.read().len())
            } else {
                tr("common.publish")
            },
            submitting_label: if editing {
                "Saving…".to_string()
            } else {
                "Publishing…".to_string()
            },
            can_submit,
            is_submitting: *saving.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *loading.read() {
                ComposerCard {
                    div { class: "space-y-4",
                        for i in 0..4 {
                            div { key: "{i}", class: "h-14 bg-muted rounded-xl animate-pulse" }
                        }
                    }
                }
            } else if let Some(err) = load_error.read().as_ref() {
                ComposerCard {
                    div { class: "text-center py-8 space-y-3",
                        div { class: "w-12 h-12 rounded-full bg-destructive/12 text-destructive flex items-center justify-center mx-auto",
                            AlertTriangleIcon { class: "w-6 h-6".to_string() }
                        }
                        h2 { class: "text-lg font-semibold", "Failed to load product" }
                        p { class: "text-sm text-muted-foreground", "{err}" }
                    }
                }
            } else if *success.read() {
                ComposerCard {
                    div { class: "text-center py-8 space-y-4",
                        div { class: "w-14 h-14 rounded-full bg-emerald-500/12 text-emerald-500 flex items-center justify-center mx-auto",
                            CheckIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "space-y-1",
                            h2 { class: "text-lg font-bold",
                                if editing { "Product Updated!" } else { "Listing Published!" }
                            }
                            p { class: "text-sm text-muted-foreground",
                                "Your storefront listing has been queued to your relays."
                            }
                        }
                        div { class: "flex flex-col sm:flex-row items-center justify-center gap-2.5 pt-2",
                            Link {
                                to: crate::route_paths::shop_merchant(),
                                class: "w-full sm:w-auto px-5 py-2.5 rounded-full text-sm font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition text-center",
                                "Open Seller Studio"
                            }
                            if !editing {
                                button {
                                    r#type: "button",
                                    class: "w-full sm:w-auto px-5 py-2.5 rounded-full border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                                    onclick: move |_| {
                                        title.set(String::new());
                                        description.set(String::new());
                                        price.set(String::new());
                                        media_items.set(Vec::new());
                                        stock.set(String::new());
                                        categories.set(Vec::new());
                                        selected_shipping_coords.set(Vec::new());
                                        variation_rows.set(Vec::new());
                                        has_variations.set(false);
                                        weight_value.set(String::new());
                                        dim_value.set(String::new());
                                        weight_allowance_g.set(String::new());
                                        handling_amount.set(String::new());
                                        legacy_public_digital_secrets.set(false);
                                        content_hash.set(String::new());
                                        file_type.set(String::new());
                                        kept.set(Kept::new());
                                        success.set(false);
                                        unsaved.reset();
                                    },
                                    "List Another Product"
                                }
                            }
                        }
                    }
                }
            } else {
                // Core Details Card
                ComposerCard {
                    title: Some("Product Details".to_string()),

                    ComposerField { label: "Product Title".to_string(), required: true,
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "e.g., Handcrafted Leather Wallet",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }

                    // Markdown Description with Write | Preview toggle
                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between gap-2",
                            label { class: "text-xs font-semibold text-foreground",
                                "Description (Markdown supported)"
                            }
                            div { class: "inline-flex items-center gap-1 p-0.5 rounded-lg bg-muted border border-border/60 text-[11px]",
                                button {
                                    r#type: "button",
                                    class: if !*desc_preview.read() {
                                        "px-2.5 py-0.5 rounded-md font-semibold bg-background text-foreground cursor-pointer"
                                    } else {
                                        "px-2.5 py-0.5 rounded-md text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| desc_preview.set(false),
                                    "Write"
                                }
                                button {
                                    r#type: "button",
                                    class: if *desc_preview.read() {
                                        "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-md font-semibold bg-background text-foreground cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-md text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| desc_preview.set(true),
                                    EyeIcon { class: "w-3 h-3" }
                                    "Preview"
                                }
                            }
                        }
                        if *desc_preview.read() {
                            div { class: "min-h-32 p-3.5 rounded-xl border border-border bg-muted/20",
                                if description.read().trim().is_empty() {
                                    p { class: "text-xs text-muted-foreground italic", "Nothing to preview yet." }
                                } else {
                                    SanitizedMarkdown { content: description.read().clone() }
                                }
                            }
                        } else {
                            textarea {
                                class: "w-full h-32 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 resize-y",
                                placeholder: "Describe materials, sizing, care instructions, delivery details...",
                                value: "{description}",
                                oninput: move |e| description.set(e.value()),
                            }
                        }
                    }

                    div { class: "grid grid-cols-1 sm:grid-cols-3 gap-3",
                        ComposerField { label: "Base Price".to_string(), required: true,
                            input {
                                r#type: "number",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "0",
                                min: "0",
                                step: "any",
                                value: "{price}",
                                oninput: move |e| price.set(e.value()),
                            }
                        }
                        ComposerField { label: "Native Currency".to_string(),
                            select {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                value: "{currency}",
                                onchange: move |e| currency.set(e.value()),
                                for (code, label) in CURRENCY_CHOICES {
                                    option {
                                        key: "{code}",
                                        value: "{code}",
                                        selected: currency.read().eq_ignore_ascii_case(code),
                                        "{label}"
                                    }
                                }
                            }
                        }
                        ComposerField { label: "Listing Visibility".to_string(),
                            select {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                value: "{visibility.read().as_str()}",
                                onchange: move |e| {
                                    visibility.set(match e.value().as_str() {
                                        "pre-order" => ProductVisibility::PreOrder,
                                        "hidden" => ProductVisibility::Hidden,
                                        _ => ProductVisibility::OnSale,
                                    });
                                },
                                option { value: "on-sale", "On Sale (Public)" }
                                option { value: "pre-order", "Pre-Order" }
                                option { value: "hidden", "Unlisted (Hidden)" }
                            }
                        }
                    }
                }

                // Photos Card with ComposerMediaTray (reorder + NIP-92 alt) + Blossom Library Picker
                ComposerCard {
                    title: Some("Product Photos".to_string()),
                    description: Some("Upload to Blossom (BUD-01) or pick from your media library. First photo is your cover image.".to_string()),

                    ComposerMediaTray {
                        items: media_items,
                        accept: "image/*",
                        allow_multiple: true,
                        button_label: if media_items.read().is_empty() {
                            "Upload cover photo".to_string()
                        } else {
                            "Add another photo".to_string()
                        },
                    }

                    div { class: "pt-1 space-y-2",
                        button {
                            r#type: "button",
                            class: "text-xs font-semibold text-primary hover:underline cursor-pointer",
                            onclick: move |_| show_blossom_picker.with_mut(|v| *v = !*v),
                            if *show_blossom_picker.read() {
                                "Hide Blossom Media Library"
                            } else {
                                "Choose from Blossom Media Library"
                            }
                        }
                        if *show_blossom_picker.read() {
                            BlossomLibraryPicker {
                                accept: "image/*",
                                on_select: move |url: String| {
                                    let already = media_items.peek().iter().any(|m| m.url == url);
                                    if !already {
                                        media_items.write().push(ComposerMediaItem::image(url));
                                    }
                                },
                            }
                        }
                    }
                }

                // Sibling Variations Navigation (Edit Mode)
                if editing && !sibling_variations.is_empty() {
                    ComposerCard {
                        title: Some(format!("Related Product Family ({})", sibling_variations.len())),
                        description: Some("Switch quickly to edit sibling variants or the parent listing.".to_string()),
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2 text-xs",
                            for sib in sibling_variations.iter() {
                                Link {
                                    key: "sib-{sib.coordinate}",
                                    to: crate::route_paths::shop_product_edit(&(sib.naddr.clone())),
                                    class: "p-2.5 rounded-xl border border-border bg-background hover:border-primary/50 flex items-center justify-between gap-2 transition",
                                    span { class: "font-medium text-foreground truncate", "{sib.title}" }
                                    span { class: "text-[11px] text-primary font-semibold shrink-0",
                                        if sib.product_type == ProductType::Variable { "Parent →" } else { "Edit →" }
                                    }
                                }
                            }
                        }
                    }
                }

                // Product Variations Matrix Builder (new product mode)
                if !editing {
                    ComposerCard {
                        title: Some("Product Options & Variations".to_string()),
                        description: Some("Offer multiple sizes, colors, or editions grouped cleanly under one product family.".to_string()),
                        label { class: "flex items-center gap-2.5 text-sm font-medium text-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "rounded border-border",
                                checked: *has_variations.read(),
                                onchange: move |evt| has_variations.set(evt.checked()),
                            }
                            span { "This product has multiple options (Size, Color, Edition...)" }
                        }

                        if *has_variations.read() {
                            div { class: "space-y-3 pt-2",
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                    input {
                                        r#type: "text",
                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                        placeholder: "Option 1 name (e.g. Size)",
                                        value: "{axis1_name}",
                                        oninput: move |e| axis1_name.set(e.value()),
                                    }
                                    input {
                                        r#type: "text",
                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                        placeholder: "Values comma-separated (e.g. S, M, L, XL)",
                                        value: "{axis1_vals}",
                                        oninput: move |e| axis1_vals.set(e.value()),
                                    }
                                    input {
                                        r#type: "text",
                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                        placeholder: "Option 2 name (optional, e.g. Color)",
                                        value: "{axis2_name}",
                                        oninput: move |e| axis2_name.set(e.value()),
                                    }
                                    input {
                                        r#type: "text",
                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                        placeholder: "Option 2 values (e.g. Black, Sand)",
                                        value: "{axis2_vals}",
                                        oninput: move |e| axis2_vals.set(e.value()),
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 rounded-xl text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 transition cursor-pointer",
                                    onclick: move |_| {
                                        let base_p = price.read().parse::<f64>().unwrap_or(0.0);
                                        let base_s = stock.read().parse::<u32>().ok();
                                        let rows = generate_variation_rows(
                                            &axis1_name.read(),
                                            &axis1_vals.read(),
                                            &axis2_name.read(),
                                            &axis2_vals.read(),
                                            base_p,
                                            base_s,
                                        );
                                        variation_rows.set(rows);
                                    },
                                    "Generate Variation Matrix"
                                }

                                if !variation_rows.read().is_empty() {
                                    div { class: "space-y-2 pt-2 border-t border-border/60",
                                        for (idx, row) in variation_rows.read().iter().enumerate() {
                                            div {
                                                key: "vrow-{idx}",
                                                class: "grid grid-cols-12 gap-2 items-center p-2.5 rounded-xl bg-muted/30 border border-border/60 text-xs",
                                                span { class: "col-span-4 font-semibold text-foreground truncate",
                                                    "{row.label}"
                                                }
                                                input {
                                                    r#type: "number",
                                                    step: "any",
                                                    class: "col-span-3 px-2 py-1 rounded-lg border border-border bg-background",
                                                    placeholder: "Price",
                                                    value: "{row.price_amount}",
                                                    oninput: move |e| {
                                                        if let Ok(v) = e.value().parse::<f64>()
                                                            && let Some(r) = variation_rows.write().get_mut(idx)
                                                        {
                                                            r.price_amount = v;
                                                        }
                                                    },
                                                }
                                                input {
                                                    r#type: "number",
                                                    class: "col-span-2 px-2 py-1 rounded-lg border border-border bg-background",
                                                    placeholder: "Stock",
                                                    value: "{row.stock.map(|s| s.to_string()).unwrap_or_default()}",
                                                    oninput: move |e| {
                                                        if let Some(r) = variation_rows.write().get_mut(idx) {
                                                            r.stock = e.value().parse::<u32>().ok();
                                                        }
                                                    },
                                                }
                                                input {
                                                    r#type: "text",
                                                    class: "col-span-2 px-2 py-1 rounded-lg border border-border bg-background font-mono",
                                                    placeholder: "SKU",
                                                    value: "{row.sku}",
                                                    oninput: move |e| {
                                                        if let Some(r) = variation_rows.write().get_mut(idx) {
                                                            r.sku = e.value();
                                                        }
                                                    },
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "col-span-1 p-1 text-muted-foreground hover:text-destructive cursor-pointer",
                                                    onclick: move |_| {
                                                        variation_rows.write().remove(idx);
                                                    },
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Fulfillment, Weight/Shipping OR Digital Delivery, Location & Categories
                ComposerCard {
                    title: Some("Fulfillment, Shipping & Location".to_string()),

                    ComposerField { label: "Product Format".to_string(),
                        ComposerSegmentedControl {
                            options: vec![
                                SegmentedOption::new("physical", "Physical"),
                                SegmentedOption::new("digital", "Digital"),
                            ],
                            value: if *is_digital.read() { "digital".to_string() } else { "physical".to_string() },
                            on_change: move |v| is_digital.set(v == "digital"),
                        }
                    }

                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                        if !*is_digital.read() {
                            ComposerField { label: "Condition".to_string(),
                                select {
                                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm",
                                    value: "{condition}",
                                    onchange: move |e| condition.set(e.value()),
                                    option { value: "new", "New" }
                                    option { value: "like_new", "Like New" }
                                    option { value: "used", "Used" }
                                    option { value: "fair", "Fair" }
                                    option { value: "refurbished", "Refurbished" }
                                }
                            }
                        }
                        ComposerField { label: "Stock Quantity (optional)".to_string(),
                            input {
                                r#type: "number",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm",
                                placeholder: "Leave empty for unlimited",
                                min: "0",
                                value: "{stock}",
                                oninput: move |e| stock.set(e.value()),
                            }
                        }
                    }

                    if *is_digital.read() {
                        div { class: "space-y-3 pt-2 border-t border-border/60",
                            p { class: "text-xs font-semibold text-foreground", "Digital Product Metadata (optional)" }
                            div { class: "rounded-xl border border-primary/25 bg-primary/8 px-3 py-2.5 text-xs text-muted-foreground space-y-1",
                                p { class: "font-semibold text-foreground",
                                    "Private fulfillment happens after payment"
                                }
                                p {
                                    "Download links and license keys are never published on public product listings. Deliver them privately to each buyer via encrypted NIP-17 order fulfillment in Seller Orders once payment is verified."
                                }
                            }
                            if *legacy_public_digital_secrets.read() {
                                div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 px-3 py-2.5 text-xs text-amber-800 dark:text-amber-200 space-y-1",
                                    p { class: "font-semibold",
                                        "Legacy Public Download Link / License Key Detected"
                                    }
                                    p {
                                        "This older listing previously published a download URL or license key in plaintext on public Nostr relays. Saving this update will strip those public tags — please rotate or revoke the previously exposed URL and license key immediately."
                                    }
                                }
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                ComposerField { label: "File MIME / Format".to_string(),
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-xs",
                                        placeholder: "application/pdf, audio/flac, zip...",
                                        value: "{file_type}",
                                        oninput: move |e| file_type.set(e.value()),
                                    }
                                }
                                ComposerField { label: "SHA-256 Checksum".to_string(),
                                    input {
                                        r#type: "text",
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-xs font-mono",
                                        placeholder: "Optional public file hash for buyer verification",
                                        value: "{content_hash}",
                                        oninput: move |e| content_hash.set(e.value()),
                                    }
                                }
                            }
                        }
                    } else {
                        // Weight, Dimensions & Open Markets v2 Shipping Adjustments
                        div { class: "space-y-3 pt-2 border-t border-border/60",
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "text-xs font-semibold text-foreground",
                                    "Package Weight & Dimensions (for automatic shipping quotes)"
                                }
                                Link {
                                    to: crate::route_paths::shop_shipping_policy(),
                                    class: "text-xs font-semibold text-primary hover:underline",
                                    if has_policy_table { "Edit Policy Table" } else { "+ Shipping Policy Table" }
                                }
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                ComposerField { label: "Item Weight".to_string(),
                                    div { class: "flex gap-1.5",
                                        input {
                                            r#type: "number",
                                            step: "any",
                                            min: "0",
                                            class: "flex-1 px-3 py-2 bg-background border border-border rounded-xl text-xs font-mono",
                                            placeholder: "e.g., 450",
                                            value: "{weight_value}",
                                            oninput: move |e| weight_value.set(e.value()),
                                        }
                                        select {
                                            class: "px-2.5 py-2 bg-background border border-border rounded-xl text-xs",
                                            value: "{weight_unit}",
                                            onchange: move |e| weight_unit.set(e.value()),
                                            option { value: "g", "g" }
                                            option { value: "kg", "kg" }
                                            option { value: "oz", "oz" }
                                            option { value: "lb", "lb" }
                                        }
                                    }
                                }
                                ComposerField { label: "Dimensions (L×W×H)".to_string(),
                                    div { class: "flex gap-1.5",
                                        input {
                                            r#type: "text",
                                            class: "flex-1 px-3 py-2 bg-background border border-border rounded-xl text-xs font-mono",
                                            placeholder: "e.g., 20x15x5",
                                            value: "{dim_value}",
                                            oninput: move |e| dim_value.set(e.value()),
                                        }
                                        select {
                                            class: "px-2.5 py-2 bg-background border border-border rounded-xl text-xs",
                                            value: "{dim_unit}",
                                            onchange: move |e| dim_unit.set(e.value()),
                                            option { value: "cm", "cm" }
                                            option { value: "mm", "mm" }
                                            option { value: "m", "m" }
                                            option { value: "in", "in" }
                                            option { value: "ft", "ft" }
                                        }
                                    }
                                }
                                ComposerField { label: "Extra Packing Weight (g, optional)".to_string(),
                                    input {
                                        r#type: "number",
                                        min: "0",
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-xs font-mono",
                                        placeholder: "e.g., 100",
                                        value: "{weight_allowance_g}",
                                        oninput: move |e| weight_allowance_g.set(e.value()),
                                    }
                                }
                                ComposerField { label: format!("Per-Item Handling Fee ({}, optional)", currency.read()),
                                    input {
                                        r#type: "number",
                                        step: "any",
                                        min: "0",
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-xs font-mono",
                                        placeholder: "0",
                                        value: "{handling_amount}",
                                        oninput: move |e| handling_amount.set(e.value()),
                                    }
                                }
                            }
                            if !dim_warnings.is_empty() {
                                div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 space-y-1 text-xs text-amber-700 dark:text-amber-300",
                                    for w in dim_warnings.iter() {
                                        p { "{w}" }
                                    }
                                }
                            }
                        }

                        // Structured Kind-30406 shipping options (weight-banded policies + flat zones)
                        // and Kind-30405 collection shipping inheritance (`P1-117`, `P1-143`, `P1-145`).
                        div { class: "space-y-2.5 pt-2 border-t border-border/60",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                span { class: "text-xs font-semibold text-foreground",
                                    "Shipping Options & Policies (Kind 30406)"
                                }
                                div { class: "flex items-center gap-3",
                                    Link {
                                        to: crate::route_paths::shop_shipping_policy(),
                                        class: "text-xs font-semibold text-primary hover:underline",
                                        if has_policy_table { "Manage Weight Policies" } else { "+ Weight Policy" }
                                    }
                                    Link {
                                        to: crate::route_paths::shop_shipping_new(),
                                        class: "text-xs font-semibold text-primary hover:underline",
                                        "+ New Flat Zone"
                                    }
                                }
                            }
                            if !my_shipping.is_empty() {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                    for opt in my_shipping.iter() {
                                        {
                                            let coord = shop_store::canonicalize_product_shipping_option_coord(
                                                &opt.coordinate,
                                            )
                                            .unwrap_or_else(|| opt.coordinate.clone());
                                            let checked = selected_shipping_coords.read().contains(&coord);
                                            let is_policy = opt.is_policy_table();
                                            let policy_subtitle = opt.policy_table.as_ref().map(|t| {
                                                let zone_label = match (t.domestic.is_some(), t.international.is_some()) {
                                                    (true, true) => "Domestic + Intl",
                                                    (true, false) => "Domestic",
                                                    (false, true) => "International",
                                                    (false, false) => "No zones",
                                                };
                                                format!("Weight Policy · {} · {} ({})", t.origin_country, t.currency, zone_label)
                                            });
                                            let extra_badge = kept
                                                .read()
                                                .shipping_option_refs
                                                .iter()
                                                .find(|r| {
                                                    shop_store::canonicalize_product_shipping_option_coord(&r.coordinate)
                                                        .as_deref()
                                                        == Some(coord.as_str())
                                                })
                                                .and_then(|r| r.extra_cost)
                                                .map(|ec| format!("+{} {}", ec, currency.read()));
                                            rsx! {
                                                label {
                                                    key: "sh-{coord}",
                                                    class: if checked {
                                                        "flex items-center justify-between gap-2 p-2.5 rounded-xl border-2 border-primary bg-primary/5 text-xs cursor-pointer"
                                                    } else {
                                                        "flex items-center justify-between gap-2 p-2.5 rounded-xl border border-border bg-background text-xs cursor-pointer"
                                                    },
                                                    div { class: "flex items-center gap-2 min-w-0",
                                                        input {
                                                            r#type: "checkbox",
                                                            checked,
                                                            onchange: move |evt| {
                                                                let mut list = selected_shipping_coords.write();
                                                                if evt.checked() {
                                                                    if !list.contains(&coord) {
                                                                        list.push(coord.clone());
                                                                    }
                                                                } else {
                                                                    list.retain(|c| c != &coord);
                                                                }
                                                            },
                                                        }
                                                        div { class: "min-w-0",
                                                            p { class: "font-medium truncate text-foreground", "{opt.title}" }
                                                            if let Some(ref sub) = policy_subtitle {
                                                                p { class: "text-[10px] text-primary font-medium truncate", "{sub}" }
                                                            }
                                                            if let Some(ref eb) = extra_badge {
                                                                p { class: "text-[10px] text-muted-foreground truncate", "Extra surcharge: {eb}" }
                                                            }
                                                        }
                                                    }
                                                    span { class: "font-semibold text-primary shrink-0",
                                                        if is_policy {
                                                            "Table Rate"
                                                        } else {
                                                            "{opt.display_price()}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                p { class: "text-[11px] text-muted-foreground",
                                    "Create a Kind-30406 flat zone or weight-banded shipping policy to attach structured shipping coordinates to this product."
                                }
                            }

                            if !collections_with_shipping.is_empty() {
                                div { class: "space-y-1.5 pt-1",
                                    span { class: "text-[11px] font-semibold text-muted-foreground",
                                        "Inherit Shipping from Collection (Kind 30405)"
                                    }
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                        for col in collections_with_shipping.iter() {
                                            {
                                                let coord = shop_store::canonicalize_product_shipping_option_coord(
                                                    &col.coordinate,
                                                )
                                                .unwrap_or_else(|| col.coordinate.clone());
                                                let checked = selected_shipping_coords.read().contains(&coord);
                                                let count = col.shipping_options.len();
                                                rsx! {
                                                    label {
                                                        key: "colsh-{coord}",
                                                        class: if checked {
                                                            "flex items-center justify-between gap-2 p-2.5 rounded-xl border-2 border-primary bg-primary/5 text-xs cursor-pointer"
                                                        } else {
                                                            "flex items-center justify-between gap-2 p-2.5 rounded-xl border border-border bg-background text-xs cursor-pointer"
                                                        },
                                                        div { class: "flex items-center gap-2 min-w-0",
                                                            input {
                                                                r#type: "checkbox",
                                                                checked,
                                                                onchange: move |evt| {
                                                                    let mut list = selected_shipping_coords.write();
                                                                    if evt.checked() {
                                                                        if !list.contains(&coord) {
                                                                            list.push(coord.clone());
                                                                        }
                                                                    } else {
                                                                        list.retain(|c| c != &coord);
                                                                    }
                                                                },
                                                            }
                                                            span { class: "font-medium truncate", "{col.title}" }
                                                        }
                                                        span { class: "text-[11px] text-muted-foreground shrink-0",
                                                            "{count} option(s)"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if !external_selected_coords.is_empty() {
                                div { class: "space-y-1 pt-1",
                                    span { class: "text-[11px] font-semibold text-muted-foreground",
                                        "Attached External Shipping Coordinates"
                                    }
                                    div { class: "flex flex-wrap gap-1.5",
                                        for ext in external_selected_coords.iter() {
                                            {
                                                let ext_c = ext.clone();
                                                rsx! {
                                                    span {
                                                        key: "extsh-{ext_c}",
                                                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-muted border border-border text-[11px] font-mono",
                                                        span { class: "truncate max-w-52", "{ext_c}" }
                                                        button {
                                                            r#type: "button",
                                                            class: "text-muted-foreground hover:text-destructive cursor-pointer",
                                                            onclick: move |_| {
                                                                selected_shipping_coords.write().retain(|c| c != &ext_c);
                                                            },
                                                            XIcon { class: "w-3 h-3".to_string() }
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

                    // Location & Geohash for "Around Me" & Maps
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1",
                        ComposerField { label: "City / Location (optional)".to_string(),
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm",
                                placeholder: "e.g., Austin, TX",
                                value: "{location}",
                                oninput: move |e| location.set(e.value()),
                            }
                        }
                        ComposerField { label: "Geohash for Maps / Near Me (optional)".to_string(),
                            div { class: "flex gap-1.5",
                                input {
                                    r#type: "text",
                                    class: "flex-1 px-3 py-2.5 bg-background border border-border rounded-xl text-sm font-mono",
                                    placeholder: "e.g., 9v6k",
                                    value: "{geohash}",
                                    oninput: move |e| geohash.set(e.value()),
                                }
                                button {
                                    r#type: "button",
                                    title: "Fill approximate geohash from GPS",
                                    disabled: *locating.read(),
                                    class: "px-3 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium inline-flex items-center gap-1 cursor-pointer shrink-0",
                                    onclick: move |_| {
                                        locating.set(true);
                                        spawn(async move {
                                            if let Ok((lat, lon)) = crate::platform::geolocation::get_current_position().await {
                                                if let Ok(gh) = geohash::encode(geohash::Coord { x: lon, y: lat }, 5) {
                                                    geohash.set(gh);
                                                }
                                                if location.peek().trim().is_empty()
                                                    && let Ok(Some(city)) = nostrblue_services_api::geocoding::reverse_geocode_city(lat, lon).await
                                                {
                                                    let lbl = city.city.filter(|c| !c.trim().is_empty()).unwrap_or(city.display_name);
                                                    location.set(lbl);
                                                }
                                            }
                                            locating.set(false);
                                        });
                                    },
                                    MapPinIcon { class: "w-3.5 h-3.5" }
                                    if *locating.read() { "..." } else { "GPS" }
                                }
                            }
                        }
                    }

                    ComposerField { label: "Categories".to_string(),
                        ComposerTagChips {
                            tags: categories,
                            placeholder: "hardware, apparel, coffee, digital, art…".to_string(),
                        }
                    }
                }

                // Nostr Publish Options Bar + Commerce Relay Fanout Toggle
                ComposerCard {
                    title: Some("Publishing & Relays".to_string()),
                    NostrPublishOptionsBar {
                        state: nostr_opts,
                        caps: PRODUCT_NOSTR_CAPS,
                        event_kind: 30402,
                        preview_tags,
                    }
                    div { class: "pt-2 border-t border-border/60 flex items-center justify-between gap-2 text-xs",
                        div { class: "flex items-center gap-2 text-muted-foreground",
                            RadioIcon { class: "w-3.5 h-3.5 text-primary shrink-0" }
                            span {
                                if fanout_enabled {
                                    "Fanning out to marketplace discovery relays + your write relays"
                                } else {
                                    "Publishing to your write relays only"
                                }
                            }
                        }
                        label { class: "inline-flex items-center gap-1.5 font-semibold text-foreground cursor-pointer shrink-0",
                            input {
                                r#type: "checkbox",
                                class: "rounded border-border",
                                checked: fanout_enabled,
                                onchange: move |evt| {
                                    *shop_store::COMMERCE_RELAY_FANOUT.write() = evt.checked();
                                },
                            }
                            span { "Discovery Fanout" }
                        }
                    }
                }
            }
        }
    }
}
