use crate::components::ShopProductForm;
use dioxus::prelude::*;

/// `/shop/product/:naddr/edit` — edit a listing.
#[component]
pub fn ShopProductEdit(naddr: String) -> Element {
    rsx! {
        ShopProductForm { naddr: Some(naddr) }
    }
}
