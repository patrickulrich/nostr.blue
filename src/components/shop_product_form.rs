//! The product form: list a new product (NIP-99 kind 30402), or edit one.

use crate::components::MediaUploader;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::shop_store::{fetch_product_by_naddr, publish_product, update_product, ProductFormData};
use crate::utils::nip99::{Product, ProductType};
use dioxus::prelude::*;

/// What a product keeps across an edit, because the form does not touch it:
/// where it stands in its own event.
#[derive(Clone)]
struct Kept {
    d_tag: String,
    published_at: Option<u64>,
    status: Option<String>,
    location: Option<String>,
    geohash: Option<String>,
    product_type: ProductType,
    parent_product: Option<String>,
}

impl Kept {
    /// A new product has none of it yet.
    fn new() -> Self {
        Self {
            d_tag: String::new(),
            published_at: None,
            status: None,
            location: None,
            geohash: None,
            product_type: ProductType::Simple,
            parent_product: None,
        }
    }

    fn of(product: &Product) -> Self {
        Self {
            d_tag: product.d_tag.clone(),
            published_at: product.published_at.or(Some(product.created_at)),
            status: product.status.clone(),
            location: product.location.clone(),
            geohash: product.geohash.clone(),
            product_type: product.product_type,
            parent_product: product.parent_product.clone(),
        }
    }
}

/// The product form. With `naddr`, it edits that product — loaded first, and
/// loaded again if the address changes; without one, it lists a new product.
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
    let mut categories = use_signal(String::new);
    let mut shipping_regions = use_signal(String::new);
    let mut condition = use_signal(|| "new".to_string());
    let mut kept = use_signal(Kept::new);
    let mut loading = use_signal(|| editing);
    let mut load_error = use_signal(|| None::<String>);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);
    // Leaving with an edited form in hand asks first (on the web).
    let content_hash = use_memo(move || {
        let images = images.read().join("\n");
        calculate_multi_hash(&[
            &title.read(),
            &description.read(),
            &price.read(),
            &currency.read(),
            &images,
            &stock.read(),
            &categories.read(),
            &shipping_regions.read(),
            &condition.read(),
            if *is_digital.read() { "digital" } else { "physical" },
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let stale = use_stale_guard();
    use_effect(use_reactive(&naddr, move |naddr| {
        let Some(naddr) = naddr else { return };
        // A load that lands after the address changed is the previous
        // product's, and is dropped.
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
                    categories.set(product.categories.join(", "));
                    shipping_regions.set(product.shipping_options.join(", "));
                    images.set(product.images.iter().map(|i| i.url.clone()).collect());
                    if let Some(c) = product.condition.clone() {
                        condition.set(c);
                    }
                    kept.set(Kept::of(&product));
                    // What was loaded is what is stored: an unsaved change
                    // is an edit from here on.
                    unsaved.mark_saved(*content_hash.read());
                }
                Ok(None) => load_error.set(Some("Product not found".to_string())),
                Err(e) => load_error.set(Some(e)),
            }
            loading.set(false);
        });
    }));

    let price_valid = price.read().parse::<f64>().map(|p| p > 0.0).unwrap_or(false);

    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-10 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "flex items-center gap-4 p-4",
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition",
                        onclick: move |_| {
                            let nav = navigator();
                            nav.go_back();
                        },
                        crate::components::icons::ArrowLeftIcon { class: "w-5 h-5" }
                    }
                    h1 { class: "text-xl font-bold",
                        if editing { "Edit Product" } else { "New Product" }
                    }
                }
            }
            div { class: "max-w-2xl mx-auto p-4",
                if *loading.read() {
                    div { class: "space-y-6",
                        for i in 0..5 {
                            div {
                                key: "{i}",
                                class: "h-16 bg-muted rounded-lg animate-pulse",
                            }
                        }
                    }
                } else if let Some(err) = load_error.read().as_ref() {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "😢" }
                        h2 { class: "text-xl font-semibold mb-2", "Failed to load product" }
                        p { class: "text-muted-foreground mb-4", "{err}" }
                        button {
                            class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white rounded-lg transition",
                            onclick: move |_| navigator().go_back(),
                            "Go Back"
                        }
                    }
                } else if *success.read() {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "✅" }
                        h2 { class: "text-xl font-semibold mb-2",
                            if editing { "Product Updated!" } else { "Product Listed!" }
                        }
                        p { class: "text-muted-foreground mb-6",
                            if editing {
                                "Your changes have been saved."
                            } else {
                                "Your product is now live on the marketplace."
                            }
                        }
                        div { class: "space-y-3",
                            Link {
                                to: Route::ShopMerchant {},
                                class: "block w-full py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition text-center",
                                if editing { "Back to My Shop" } else { "View My Products" }
                            }
                            if !editing {
                                button {
                                    class: "block w-full py-3 border border-border hover:bg-accent rounded-lg font-medium transition",
                                    onclick: move |_| {
                                        title.set(String::new());
                                        description.set(String::new());
                                        price.set(String::new());
                                        currency.set("sats".to_string());
                                        images.set(Vec::new());
                                        is_digital.set(false);
                                        stock.set(String::new());
                                        categories.set(String::new());
                                        shipping_regions.set(String::new());
                                        condition.set("new".to_string());
                                        success.set(false);
                                        unsaved.reset();
                                    },
                                    "Create Another Product"
                                }
                            }
                        }
                    }
                } else {
                    div { class: "space-y-6",
                        div {
                            label { class: "block text-sm font-medium mb-2", "Product Title *" }
                            input {
                                r#type: "text",
                                class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                placeholder: "Enter product title",
                                value: "{title}",
                                oninput: move |e| title.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Description" }
                            textarea {
                                class: "w-full h-32 px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500 resize-none",
                                placeholder: "Describe your product...",
                                value: "{description}",
                                oninput: move |e| description.set(e.value()),
                            }
                        }
                        div { class: "grid grid-cols-2 gap-4",
                            div {
                                label { class: "block text-sm font-medium mb-2", "Price *" }
                                input {
                                    r#type: "number",
                                    class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                    placeholder: "0",
                                    min: "0",
                                    step: "any",
                                    value: "{price}",
                                    oninput: move |e| price.set(e.value()),
                                }
                            }
                            div {
                                label { class: "block text-sm font-medium mb-2", "Currency" }
                                select {
                                    class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                    value: "{currency}",
                                    onchange: move |e| currency.set(e.value()),
                                    option { value: "sats", "Sats" }
                                    option { value: "USD", "USD" }
                                    option { value: "EUR", "EUR" }
                                }
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Product Images" }
                            MediaUploader {
                                accept: "image/*",
                                on_upload: move |url: String| images.write().push(url),
                                button_label: if images.read().is_empty() {
                                    "Upload image".to_string()
                                } else {
                                    "Add another image".to_string()
                                },
                            }
                            p { class: "text-xs text-muted-foreground mt-1",
                                "Upload product images to Blossom (BUD-01)."
                            }
                        }
                        if !images.read().is_empty() {
                            div { class: "grid grid-cols-3 gap-2",
                                for (idx, img) in images.read().iter().enumerate() {
                                    div { key: "{idx}",
                                        class: "relative aspect-square bg-muted rounded-lg overflow-hidden group",
                                        img {
                                            src: "{img}",
                                            class: "w-full h-full object-cover",
                                        }
                                        button {
                                            r#type: "button",
                                            class: "absolute top-1 right-1 w-6 h-6 bg-black/60 text-white rounded-full text-xs hover:bg-black/80 opacity-0 group-hover:opacity-100 transition",
                                            onclick: move |_| {
                                                images.write().remove(idx);
                                            },
                                            "✕"
                                        }
                                    }
                                }
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Product Type" }
                            div { class: "flex gap-4",
                                button {
                                    r#type: "button",
                                    class: if !*is_digital.read() { "flex-1 py-3 px-4 bg-blue-500 text-white rounded-lg font-medium" } else { "flex-1 py-3 px-4 bg-muted text-muted-foreground rounded-lg font-medium hover:bg-accent transition" },
                                    onclick: move |_| is_digital.set(false),
                                    "📦 Physical"
                                }
                                button {
                                    r#type: "button",
                                    class: if *is_digital.read() { "flex-1 py-3 px-4 bg-blue-500 text-white rounded-lg font-medium" } else { "flex-1 py-3 px-4 bg-muted text-muted-foreground rounded-lg font-medium hover:bg-accent transition" },
                                    onclick: move |_| is_digital.set(true),
                                    "📥 Digital"
                                }
                            }
                        }
                        if !*is_digital.read() {
                            div {
                                label { class: "block text-sm font-medium mb-2", "Condition" }
                                select {
                                    class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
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
                        div {
                            label { class: "block text-sm font-medium mb-2", "Stock Quantity (optional)" }
                            input {
                                r#type: "number",
                                class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                placeholder: "Leave empty for unlimited",
                                min: "0",
                                value: "{stock}",
                                oninput: move |e| stock.set(e.value()),
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2",
                                "Categories (comma-separated)"
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                placeholder: "electronics, gadgets, accessories",
                                value: "{categories}",
                                oninput: move |e| categories.set(e.value()),
                            }
                        }
                        if !*is_digital.read() {
                            div {
                                label { class: "block text-sm font-medium mb-2",
                                    "Ships to (comma-separated)"
                                }
                                input {
                                    r#type: "text",
                                    class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                    placeholder: "Worldwide, US, EU",
                                    value: "{shipping_regions}",
                                    oninput: move |e| shipping_regions.set(e.value()),
                                }
                            }
                        }
                        if let Some(err) = error.read().as_ref() {
                            div { class: "bg-destructive/10 border border-destructive/50 text-destructive rounded-lg p-4",
                                "{err}"
                            }
                        }
                        {
                            // What the form wrote, and what the product keeps.
                            let kept = kept.read().clone();
                            rsx! {
                                button {
                                    class: "w-full py-4 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                    disabled: *saving.read() || title.read().trim().is_empty() || !price_valid,
                                    onclick: move |_| {
                                        saving.set(true);
                                        error.set(None);
                                        let is_digital_val = *is_digital.read();
                                        let Kept {
                                            d_tag,
                                            published_at,
                                            status,
                                            location,
                                            geohash,
                                            product_type,
                                            parent_product,
                                        } = kept.clone();
                                        let form_data = ProductFormData {
                                            title: title.read().clone(),
                                            description: description.read().clone(),
                                            price_amount: price.read().parse().unwrap_or(0.0),
                                            price_currency: currency.read().clone(),
                                            images: images.read().clone(),
                                            categories: categories
                                                .read()
                                                .split(',')
                                                .map(|s| s.trim().to_string())
                                                .filter(|s| !s.is_empty())
                                                .collect(),
                                            is_digital: is_digital_val,
                                            stock: stock.read().parse().ok(),
                                            specs: vec![],
                                            shipping_options: shipping_regions
                                                .read()
                                                .split(',')
                                                .map(|s| s.trim().to_string())
                                                .filter(|s| !s.is_empty())
                                                .collect(),
                                            condition: if is_digital_val { None } else { Some(condition.read().clone()) },
                                            published_at,
                                            status,
                                            location,
                                            geohash,
                                            summary_override: None,
                                            product_type,
                                            parent_product,
                                        };
                                        spawn(async move {
                                            let saved = if editing {
                                                update_product(&d_tag, form_data)
                                                    .await
                                                    .map(|_| log::info!("Product updated: {}", d_tag))
                                            } else {
                                                publish_product(form_data)
                                                    .await
                                                    .map(|d_tag| log::info!("Product published: {}", d_tag))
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
                                    },
                                    if *saving.read() {
                                        if editing { "Saving..." } else { "Publishing..." }
                                    } else if editing {
                                        "Save Changes"
                                    } else {
                                        "Publish Product"
                                    }
                                }
                            }
                        }
                        if editing {
                            Link {
                                to: Route::ShopMerchant {},
                                class: "block w-full py-3 text-center border border-border hover:bg-accent rounded-lg font-medium transition",
                                "Cancel"
                            }
                        }
                    }
                }
            }
        }
    }
}
