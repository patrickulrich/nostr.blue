use crate::components::ShopProductForm;
use dioxus::prelude::*;

/// `/shop/product/new` — list a product.
#[component]
pub fn ShopProductNew() -> Element {
    rsx! {
        ShopProductForm { naddr: None }
    }
}
