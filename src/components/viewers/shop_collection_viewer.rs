//! Shop Collection - View a product collection (NIP-99 Kind 30405)
use super::ViewerShell;
use crate::components::shop::ProductCard;
use crate::routes::Route;
use crate::stores::nostr_client;
use crate::stores::shop_store::{fetch_collection_by_naddr, fetch_collection_products};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::{Product, ProductCollection};
use dioxus::prelude::*;
/// Collection detail page
#[component]
pub fn ShopCollectionViewer(naddr: String) -> Element {
    let mut collection = use_signal(|| None::<ProductCollection>);
    let mut products = use_signal(Vec::<Product>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut products_error = use_signal(|| None::<String>);
    let naddr_clone = naddr.clone();
    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let naddr = naddr_clone.clone();
        spawn(async move {
            loading.set(true);
            error.set(None);
            products_error.set(None);
            match fetch_collection_by_naddr(&naddr).await {
                Ok(Some(c)) => {
                    match fetch_collection_products(&c).await {
                        Ok(p) => products.set(p),
                        Err(e) => {
                            log::error!("Failed to fetch collection products: {}", e);
                            products_error.set(Some(e));
                        }
                    }
                    collection.set(Some(c));
                }
                Ok(None) => collection.set(None),
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    });
    let col_opt = collection.read().clone();
    let header_title = col_opt
        .as_ref()
        .map(|c| c.title.clone())
        .unwrap_or_else(|| "Collection".to_string());
    let content = col_opt.map(|col| {
        rsx! {
            div { class: "p-4 space-y-6",
                div { class: "space-y-2",
                    h1 { class: "text-2xl md:text-3xl font-bold", "{col.title}" }
                    if let Some(desc) = &col.description {
                        p { class: "text-muted-foreground", "{desc}" }
                    }
                    div { class: "flex items-center gap-4 text-sm text-muted-foreground",
                        span { "{products.read().len()} products" }
                        span { "by {truncate_pubkey(&col.pubkey)}" }
                    }
                }
                if let Some(image) = &col.image {
                    div { class: "aspect-[3/1] bg-muted rounded-lg overflow-hidden",
                        img {
                            src: "{image}",
                            class: "w-full h-full object-cover",
                            loading: "lazy",
                        }
                    }
                }
                if let Some(err) = products_error.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/50 text-destructive rounded-lg p-4 mb-4",
                        "Failed to load products: {err}"
                    }
                }
                if products.read().is_empty() && products_error.read().is_none() {
                    div { class: "text-center py-12 bg-muted/50 rounded-lg",
                        div { class: "text-6xl mb-4", "📦" }
                        h2 { class: "text-lg font-semibold mb-2", "No products yet" }
                        p { class: "text-muted-foreground",
                            "This collection doesn't have any products."
                        }
                    }
                } else if !products.read().is_empty() {
                    div { class: "grid grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-4",
                        for product in products.read().iter() {
                            ProductCard {
                                key: "{product.naddr}",
                                product: product.clone(),
                                show_add_to_cart: true,
                            }
                        }
                    }
                }
            }
        }
    });
    rsx! {
        ViewerShell {
            back_to: Route::ShopHome {},
            back_label: "Marketplace".to_string(),
            title: header_title,
            max_width: "max-w-6xl",
            what: "collection".to_string(),
            not_found_picture: "📚".to_string(),
            loading,
            error,
            content,
        }
    }
}
