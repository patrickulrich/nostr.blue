//! Product & Variation Matrix Composer (`ShopProductForm` — NIP-99 Kind 30402).
//!
//! Supports creating or editing single products AND multi-variation Product
//! Families (e.g., Size × Color matrix) with Blossom photo upload & reorder,
//! structured Kind-30406 shipping zone selection, and optional Geohash/location
//! tagging for "Around Me" & Maps discovery.

use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerTagChips,
    ComposerWidth, SegmentedOption,
};
use crate::components::icons::{AlertTriangleIcon, CheckIcon, MapPinIcon, XIcon};
use crate::components::MediaUploader;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::shop_store::{
    self, fetch_product_by_naddr, publish_product, publish_product_family, update_product,
    ProductFormData, ProductVariationRow,
};
use crate::utils::nip99::{Product, ProductType};
use dioxus::prelude::*;

const CURRENCY_CHOICES: &[(&str, &str)] = &[
    ("sats", "Sats"),
    ("BTC", "BTC"),
    ("BCH", "BCH (Bitcoin Cash)"),
    ("bch-sat", "BCH sats (Bitcoin Cash)"),
    ("XSL", "XSL (Scruple)"),
    ("grains", "Grains (Scruple)"),
    ("USD", "USD"),
    ("EUR", "EUR"),
    ("GBP", "GBP"),
    ("CAD", "CAD"),
    ("AUD", "AUD"),
    ("JPY", "JPY"),
    ("BRL", "BRL"),
];

#[derive(Clone)]
struct Kept {
    d_tag: String,
    published_at: Option<u64>,
    status: Option<String>,
    product_type: ProductType,
    parent_product: Option<String>,
    specs: Vec<(String, String)>,
}

impl Kept {
    fn new() -> Self {
        Self {
            d_tag: String::new(),
            published_at: None,
            status: None,
            product_type: ProductType::Simple,
            parent_product: None,
            specs: Vec::new(),
        }
    }

    fn of(product: &Product) -> Self {
        Self {
            d_tag: product.d_tag.clone(),
            published_at: product.published_at.or(Some(product.created_at)),
            status: product.status.clone(),
            product_type: product.product_type,
            parent_product: product.parent_product.clone(),
            specs: product
                .specs
                .iter()
                .map(|s| (s.key.clone(), s.value.clone()))
                .collect(),
        }
    }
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
    let mut price = use_signal(String::new);
    let mut currency = use_signal(|| "sats".to_string());
    let mut images = use_signal(Vec::<String>::new);
    let mut is_digital = use_signal(|| false);
    let mut stock = use_signal(String::new);
    let mut categories = use_signal(Vec::<String>::new);
    let mut selected_shipping_coords = use_signal(Vec::<String>::new);
    let mut shipping_regions = use_signal(String::new);
    let mut condition = use_signal(|| "new".to_string());
    let mut location = use_signal(String::new);
    let mut geohash = use_signal(String::new);
    let mut locating = use_signal(|| false);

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

    // Load seller's Kind-30406 shipping options for checkbox selection.
    use_effect(move || {
        spawn(async move {
            let _ = shop_store::fetch_my_shipping_options().await;
        });
    });

    let content_hash = use_memo(move || {
        let imgs = images.read().join("\n");
        let cats = categories.read().join(",");
        calculate_multi_hash(&[
            &title.read(),
            &description.read(),
            &price.read(),
            &currency.read(),
            &imgs,
            &stock.read(),
            &cats,
            &shipping_regions.read(),
            &condition.read(),
            &location.read(),
            &geohash.read(),
            if *is_digital.read() { "digital" } else { "physical" },
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let stale = use_stale_guard();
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
                    title.set(product.title.clone());
                    description.set(product.description.clone().unwrap_or_default());
                    price.set(product.price.amount.to_string());
                    currency.set(product.price.currency.clone());
                    is_digital.set(product.format.is_digital());
                    if let Some(s) = product.stock {
                        stock.set(s.to_string());
                    }
                    categories.set(product.categories.clone());
                    let (coords, flat): (Vec<String>, Vec<String>) = product
                        .shipping_options
                        .iter()
                        .cloned()
                        .partition(|s| s.starts_with("30406:"));
                    selected_shipping_coords.set(coords);
                    shipping_regions.set(flat.join(", "));
                    images.set(product.images.iter().map(|i| i.url.clone()).collect());
                    if let Some(c) = product.condition.clone() {
                        condition.set(c);
                    }
                    location.set(product.location.clone().unwrap_or_default());
                    geohash.set(product.geohash.clone().unwrap_or_default());
                    kept.set(Kept::of(&product));
                    unsaved.mark_saved(*content_hash.read());
                }
                Ok(None) => load_error.set(Some("Product not found".to_string())),
                Err(e) => load_error.set(Some(e)),
            }
            loading.set(false);
        });
    }));

    let price_valid = price.read().parse::<f64>().map(|p| p > 0.0).unwrap_or(false);
    let can_submit = !*loading.read()
        && load_error.read().is_none()
        && !*success.read()
        && !*saving.read()
        && !title.read().trim().is_empty()
        && price_valid;

    let handle_submit = use_callback(move |_: ()| {
        if *saving.peek() || *loading.peek() || *success.peek() {
            return;
        }
        saving.set(true);
        error.set(None);
        let is_digital_val = *is_digital.read();
        let Kept {
            d_tag,
            published_at,
            status,
            product_type,
            parent_product,
            specs,
        } = kept.read().clone();

        let mut shipping_options = selected_shipping_coords.read().clone();
        for flat in shipping_regions
            .read()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            if !shipping_options.contains(&flat) {
                shipping_options.push(flat);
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

        let form_data = ProductFormData {
            title: title.read().clone(),
            description: description.read().clone(),
            price_amount: price.read().parse().unwrap_or(0.0),
            price_currency: currency.read().clone(),
            images: images.read().clone(),
            categories: categories.read().clone(),
            is_digital: is_digital_val,
            stock: stock.read().parse().ok(),
            specs,
            shipping_options,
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
        };

        let rows_for_family = if !editing && *has_variations.read() {
            variation_rows.read().clone()
        } else {
            Vec::new()
        };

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
                    unsaved.mark_saved(*content_hash.read());
                    success.set(true);
                }
                Err(e) => error.set(Some(e)),
            }
            saving.set(false);
        });
    });

    let my_shipping = shop_store::MY_SHIPPING_OPTIONS.read().clone();

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Product),
            title: if editing {
                "Edit Product".to_string()
            } else {
                "New Product".to_string()
            },
            subtitle: Some("NIP-99 Kind 30402 · Storefront listing & variations".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(Route::ShopMerchant {}),
            submit_label: if editing {
                "Save Changes".to_string()
            } else if *has_variations.read() && !variation_rows.read().is_empty() {
                format!("Publish Family ({} variants)", variation_rows.read().len())
            } else {
                "Publish Product".to_string()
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
                                to: Route::ShopMerchant {},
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
                                        images.set(Vec::new());
                                        stock.set(String::new());
                                        categories.set(Vec::new());
                                        variation_rows.set(Vec::new());
                                        has_variations.set(false);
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

                    ComposerField { label: "Description (Markdown supported)".to_string(),
                        textarea {
                            class: "w-full h-32 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 resize-y",
                            placeholder: "Describe materials, sizing, delivery details...",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }

                    div { class: "grid grid-cols-2 gap-4",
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
                    }
                }

                // Photos Card with Blossom upload & cover promotion
                ComposerCard {
                    title: Some("Product Photos".to_string()),
                    description: Some("Upload photos to Blossom (BUD-01). The first photo is your cover image.".to_string()),

                    MediaUploader {
                        accept: "image/*",
                        on_upload: move |url: String| images.write().push(url),
                        button_label: if images.read().is_empty() {
                            "Upload cover photo".to_string()
                        } else {
                            "Add another photo".to_string()
                        },
                    }

                    if !images.read().is_empty() {
                        div { class: "grid grid-cols-3 gap-2.5 pt-1",
                            for (idx, img) in images.read().iter().enumerate() {
                                div {
                                    key: "img-{idx}",
                                    class: "relative aspect-square bg-muted rounded-xl overflow-hidden border border-border group",
                                    img { src: "{img}", class: "w-full h-full object-cover" }
                                    if idx == 0 {
                                        span { class: "absolute bottom-1.5 left-1.5 px-2 py-0.5 rounded-full text-[10px] font-bold bg-background/90 text-foreground",
                                            "Cover"
                                        }
                                    } else {
                                        button {
                                            r#type: "button",
                                            class: "absolute bottom-1.5 left-1.5 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-background/90 hover:bg-primary hover:text-primary-foreground text-foreground opacity-0 group-hover:opacity-100 transition cursor-pointer",
                                            onclick: move |_| {
                                                let mut list = images.write();
                                                if idx < list.len() {
                                                    let item = list.remove(idx);
                                                    list.insert(0, item);
                                                }
                                            },
                                            "Make Cover"
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: "Remove image",
                                        class: "absolute top-1.5 right-1.5 w-6 h-6 bg-black/70 text-white rounded-full flex items-center justify-center hover:bg-destructive opacity-0 group-hover:opacity-100 transition cursor-pointer",
                                        onclick: move |_| {
                                            images.write().remove(idx);
                                        },
                                        XIcon { class: "w-3.5 h-3.5".to_string() }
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

                // Fulfillment, Shipping Zones, Geohash & Categories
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

                    // Structured Kind-30406 shipping zones selector
                    if !*is_digital.read() {
                        div { class: "space-y-2",
                            div { class: "flex items-center justify-between",
                                span { class: "text-xs font-semibold text-foreground", "Shipping Zones (Kind 30406)" }
                                Link {
                                    to: Route::ShopShippingNew {},
                                    class: "text-xs font-semibold text-primary hover:underline",
                                    "+ New Shipping Zone"
                                }
                            }
                            if !my_shipping.is_empty() {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                    for opt in my_shipping.iter() {
                                        {
                                            let coord = opt.coordinate.clone();
                                            let checked = selected_shipping_coords.read().contains(&coord);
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
                                                        span { class: "font-medium truncate", "{opt.title}" }
                                                    }
                                                    span { class: "font-semibold text-primary shrink-0", "{opt.display_price()}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            ComposerField { label: "Additional Shipping Regions (optional, comma-separated)".to_string(),
                                input {
                                    r#type: "text",
                                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm",
                                    placeholder: "Worldwide, US, EU",
                                    value: "{shipping_regions}",
                                    oninput: move |e| shipping_regions.set(e.value()),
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
            }
        }
    }
}
