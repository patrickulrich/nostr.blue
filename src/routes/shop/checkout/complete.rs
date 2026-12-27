//! Checkout Step 4: Order Confirmation & Next-Lane Continuation (`complete.rs`).

use super::state::{CheckoutFormState, CheckoutFormStateStoreExt, CheckoutStep};
use crate::components::icons::CheckCircleIcon;
use crate::components::CopyButton;
use crate::routes::Route;
use crate::stores::shop_store;
use dioxus::prelude::*;

#[component]
pub fn CompleteStep(order_id: Option<String>) -> Element {
    let form = use_context::<Store<CheckoutFormState>>();
    let remaining_cart = *shop_store::CART_TOTAL_ITEMS.read();

    rsx! {
        div { class: "rounded-3xl border border-border/80 bg-card p-8 text-center space-y-5",
            div { class: "w-14 h-14 rounded-2xl bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 flex items-center justify-center mx-auto",
                CheckCircleIcon { class: "w-8 h-8" }
            }
            div { class: "space-y-1.5",
                h2 { class: "text-xl font-bold text-foreground", "Order Placed!" }
                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                    "Your encrypted NIP-17 order and payment receipt have been delivered to the seller's inbox relays."
                }
            }
            if let Some(ref oid) = order_id {
                div { class: "inline-flex items-center gap-2 px-3.5 py-2 rounded-xl border border-border bg-muted/40 text-xs",
                    span { class: "text-muted-foreground", "Order ID:" }
                    code { class: "font-mono font-semibold text-foreground", "{oid}" }
                    CopyButton {
                        value: oid.clone(),
                        icon: true,
                        label: String::new(),
                        copied_label: String::new(),
                        title: "Copy order ID".to_string(),
                        class: "p-1 hover:bg-accent rounded transition".to_string(),
                    }
                }
            }
            if remaining_cart > 0 {
                div { class: "rounded-2xl border border-primary/25 bg-primary/8 p-4 space-y-2.5 text-xs",
                    p { class: "font-medium text-foreground",
                        "You still have {remaining_cart} item(s) in another checkout lane."
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| {
                            form.selected_batch_key().set(None);
                            form.step().set(CheckoutStep::Review);
                        },
                        "Checkout Next Lane"
                    }
                }
            }
            div { class: "flex flex-wrap justify-center gap-3 pt-2",
                Link {
                    to: Route::ShopOrders {},
                    class: "px-5 py-2.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                    "View My Orders"
                }
                Link {
                    to: Route::ShopHome { query: Default::default() },
                    class: "px-5 py-2.5 rounded-xl text-xs font-semibold border border-border bg-background hover:bg-accent transition",
                    "Continue Shopping"
                }
            }
        }
    }
}
