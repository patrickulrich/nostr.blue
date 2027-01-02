//! CartItemCard component - displays an item in the shopping cart
use super::{PriceDisplay, QuantitySelector};
use crate::components::icons::ShoppingBagIcon;
use crate::utils::nip99::{CartItem, ProductPrice};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct CartItemCardProps {
    pub item: CartItem,
    pub on_quantity_change: EventHandler<(String, Option<String>, u32)>,
    pub on_remove: EventHandler<(String, Option<String>)>,
}

/// Cart item card with quantity controls
#[component]
pub fn CartItemCard(props: CartItemCardProps) -> Element {
    let item = &props.item;
    let product = &item.product;
    let image_url = product.images.first().map(|img| img.url.clone());
    let line_price = ProductPrice {
        amount: item.line_total(),
        currency: product.price.currency.clone(),
        frequency: product.price.frequency.clone(),
    };
    rsx! {
        div { class: "flex gap-4 p-4 bg-card border border-border rounded-lg",
            div { class: "w-20 h-20 shrink-0 bg-muted rounded overflow-hidden",
                if let Some(img_url) = &image_url {
                    img {
                        src: "{img_url}",
                        class: "w-full h-full object-cover",
                        alt: "{product.title}",
                    }
                } else {
                    div { class: "w-full h-full flex items-center justify-center text-muted-foreground",
                        ShoppingBagIcon { class: "w-7 h-7" }
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                h3 { class: "font-medium line-clamp-2 mb-1", "{product.title}" }
                div { class: "text-sm text-muted-foreground mb-2 flex flex-wrap items-center gap-1.5",
                    PriceDisplay { price: product.price.clone(), compact: true }
                    span { "each" }
                    if let Some(stock) = product.stock {
                        if stock == 0 {
                            span { class: "text-destructive font-medium", "· Out of stock" }
                        } else if item.quantity >= stock {
                            span { class: "text-yellow-600 dark:text-yellow-500 font-medium",
                                "· Max available"
                            }
                        } else if stock <= 5 {
                            span { class: "text-yellow-600 dark:text-yellow-500",
                                "· {stock} left"
                            }
                        }
                    }
                }
                div { class: "flex items-center justify-between",
                    QuantitySelector {
                        quantity: item.quantity,
                        max: product.stock.unwrap_or(crate::components::shop::DEFAULT_MAX_QUANTITY),
                        on_change: {
                            let naddr = product.naddr.clone();
                            let occ = item.event_occurrence_coord.clone();
                            let on_change = props.on_quantity_change;
                            move |qty| on_change.call((naddr.clone(), occ.clone(), qty))
                        },
                    }
                    button {
                        r#type: "button",
                        class: "text-sm text-destructive hover:underline cursor-pointer",
                        onclick: {
                            let naddr = product.naddr.clone();
                            let occ = item.event_occurrence_coord.clone();
                            let on_remove = props.on_remove;
                            move |_| on_remove.call((naddr.clone(), occ.clone()))
                        },
                        "Remove"
                    }
                }
            }
            div { class: "shrink-0 text-right",
                PriceDisplay { price: line_price, compact: true }
            }
        }
    }
}
