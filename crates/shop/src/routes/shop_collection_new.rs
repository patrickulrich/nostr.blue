//! Shop Collection New - Create a new product collection (NIP-99 Kind 30405)
use crate::components::composer::{ComposerCard, ComposerField, ComposerShell, ComposerWidth};
use crate::components::icons::{CheckIcon, ShoppingBagIcon};
use crate::components::MediaUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::shop_store::{fetch_my_products, publish_collection, CollectionFormData};
use crate::utils::nip99::Product;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;

/// Collection creation form
#[component]
pub fn ShopCollectionNew() -> Element {
    let mut title = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut selected_products = use_signal(Vec::<String>::new);
    let mut available_products = use_signal(Vec::<Product>::new);
    let mut loading_products = use_signal(|| true);
    let mut publishing = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);

    let content_hash = use_memo(move || {
        let selected = selected_products.read().join("\0");
        calculate_multi_hash(&[
            &title.read(),
            &description.read(),
            &image_url.read(),
            &selected,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    use_effect(move || {
        if !*nostr_client::CLIENT_INITIALIZED.read() || !*HAS_SIGNER.read() {
            return;
        }
        spawn(async move {
            loading_products.set(true);
            match fetch_my_products().await {
                Ok(products) => available_products.set(products),
                Err(e) => log::error!("Failed to fetch products: {}", e),
            }
            loading_products.set(false);
        });
    });

    let handle_submit = use_callback(move |_: ()| {
        if *publishing.peek() || *success.peek() {
            return;
        }
        publishing.set(true);
        error.set(None);
        let form_data = CollectionFormData {
            title: title.read().clone(),
            description: description.read().clone(),
            image: if image_url.read().trim().is_empty() {
                None
            } else {
                Some(image_url.read().clone())
            },
            products: selected_products.read().clone(),
            shipping_options: vec![],
        };
        spawn(async move {
            match publish_collection(form_data, None).await {
                Ok(d_tag) => {
                    log::info!("Collection published: {}", d_tag);
                    unsaved.mark_saved(*content_hash.peek());
                    success.set(true);
                }
                Err(e) => {
                    error.set(Some(e));
                }
            }
            publishing.set(false);
        });
    });

    let can_submit = !*success.read()
        && !*publishing.read()
        && !title.read().trim().is_empty()
        && !selected_products.read().is_empty();

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::ShoppingBagIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-emerald-500"),
            title: "New Collection".to_string(),
            subtitle: Some("NIP-99 Kind 30405 · Product collection".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::shop_merchant().into()),
            submit_label: "Create Collection".to_string(),
            submitting_label: "Creating…".to_string(),
            can_submit,
            is_submitting: *publishing.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *success.read() {
                ComposerCard {
                    div { class: "text-center py-8 space-y-4",
                        div { class: "w-14 h-14 rounded-full bg-emerald-500/12 text-emerald-500 flex items-center justify-center mx-auto",
                            CheckIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "space-y-1",
                            h2 { class: "text-lg font-bold", "Collection Created!" }
                            p { class: "text-sm text-muted-foreground", "Your collection is now live." }
                        }
                        div { class: "flex flex-col sm:flex-row items-center justify-center gap-2.5 pt-2",
                            Link {
                                to: crate::route_paths::shop_merchant(),
                                class: "w-full sm:w-auto px-5 py-2.5 rounded-full text-sm font-semibold text-white bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 transition text-center",
                                "View My Collections"
                            }
                            button {
                                r#type: "button",
                                class: "w-full sm:w-auto px-5 py-2.5 rounded-full border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                                onclick: move |_| {
                                    title.set(String::new());
                                    description.set(String::new());
                                    image_url.set(String::new());
                                    selected_products.set(Vec::new());
                                    success.set(false);
                                    unsaved.reset();
                                },
                                "Create Another Collection"
                            }
                        }
                    }
                }
            } else {
                ComposerCard {
                    title: Some("Collection Details".to_string()),

                    ComposerField { label: "Collection Title".to_string(), required: true,
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                            placeholder: "e.g., Summer Sale, Best Sellers",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }
                    ComposerField { label: "Description".to_string(),
                        textarea {
                            class: "w-full h-24 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                            placeholder: "Describe this collection...",
                            value: "{description}",
                            oninput: move |e| description.set(e.value()),
                        }
                    }
                    ComposerField { label: "Cover Image".to_string(),
                        div { class: "space-y-2.5",
                            input {
                                r#type: "url",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "https://example.com/collection-image.jpg or upload below",
                                value: "{image_url}",
                                oninput: move |e| image_url.set(e.value()),
                            }
                            MediaUploader {
                                accept: "image/*",
                                button_label: "Upload Cover to Blossom".to_string(),
                                on_upload: move |url: String| image_url.set(url),
                            }
                            if !image_url.read().is_empty() {
                                div { class: "aspect-video bg-muted rounded-xl overflow-hidden max-w-xs border border-border",
                                    img {
                                        src: "{image_url}",
                                        class: "w-full h-full object-cover",
                                    }
                                }
                            }
                        }
                    }
                }

                ComposerCard {
                    title: Some(format!("Select Products ({} selected)", selected_products.read().len())),
                    description: Some("Pick at least one of your listed products to include in this collection.".to_string()),

                    if *loading_products.read() {
                        div { class: "text-muted-foreground text-sm py-4", {tr("common.loading")} }
                    } else if available_products.read().is_empty() {
                        div { class: "bg-muted/40 rounded-xl p-5 text-center space-y-2",
                            p { class: "text-sm text-muted-foreground", "No products available" }
                            Link {
                                to: crate::route_paths::shop_product_new(),
                                class: "text-blue-500 hover:underline text-sm font-medium",
                                "Create a product first"
                            }
                        }
                    } else {
                        div { class: "border border-border rounded-xl max-h-64 overflow-y-auto scrollbar-styled divide-y divide-border",
                            for product in available_products.read().iter() {
                                {
                                    let coord = product.coordinate.clone();
                                    let is_selected = selected_products.read().contains(&coord);
                                    let product_title = product.title.clone();
                                    let product_img = product.images.first().map(|i| i.url.clone());
                                    let coord_for_click = coord.clone();
                                    rsx! {
                                        button {
                                            key: "{coord}",
                                            r#type: "button",
                                            class: if is_selected {
                                                "w-full p-3 flex items-center gap-3 bg-blue-500/10 text-left transition cursor-pointer"
                                            } else {
                                                "w-full p-3 flex items-center gap-3 hover:bg-accent text-left transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let mut selected = selected_products.write();
                                                if selected.contains(&coord_for_click) {
                                                    selected.retain(|c| c != &coord_for_click);
                                                } else {
                                                    selected.push(coord_for_click.clone());
                                                }
                                            },
                                            div { class: if is_selected {
                                                "w-5 h-5 rounded border-2 border-blue-500 bg-blue-500 flex items-center justify-center shrink-0"
                                            } else {
                                                "w-5 h-5 rounded border-2 border-border shrink-0"
                                            },
                                                if is_selected {
                                                    CheckIcon { class: "w-3 h-3 text-white".to_string() }
                                                }
                                            }
                                            div { class: "w-10 h-10 bg-muted rounded-lg overflow-hidden shrink-0 flex items-center justify-center",
                                                if let Some(ref img) = product_img {
                                                    img { src: "{img}", class: "w-full h-full object-cover" }
                                                } else {
                                                    ShoppingBagIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                                }
                                            }
                                            span { class: "flex-1 text-sm font-medium truncate", "{product_title}" }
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
