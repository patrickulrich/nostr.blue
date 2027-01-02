//! Marketplace vertical route wrappers and coarse `wasm-split` boundary.
//!
//! All `/marketplace/*` routes, the slide-over `ShopCartSheet`, and NIP-99 /
//! NIP-15 address viewers dispatch through a single `SHOP_LOADER` split module
//! (`module = "shop"`) so `nostrblue-shop` stays out of first-visit `main.wasm`.

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

pub use nostrblue_shop::routes::ShopBrowseQuery;

static SHOP_CHUNK_INIT: Once = Once::new();

fn register_shopper_presets_adapter() {
    lifecycle::register_vertical_prefs_adapter(
        "shopper_presets",
        lifecycle::VerticalPrefsAdapter {
            apply_json: |val| {
                if val.is_null() {
                    nostrblue_shop::stores::shop_store::apply_synced_shopper_presets_clear();
                } else if let Ok(presets) = serde_json::from_value::<
                    nostrblue_shop::stores::shop_store::ShopperPresetsData,
                >(val)
                {
                    nostrblue_shop::stores::shop_store::apply_synced_shopper_presets(presets);
                }
            },
            snapshot_json: || {
                nostrblue_shop::stores::shop_store::snapshot_shopper_presets_for_sync()
                    .and_then(|p| serde_json::to_value(p).ok())
            },
        },
    );
}

fn ensure_shop_chunk_initialized() {
    SHOP_CHUNK_INIT.call_once(|| {
        nostrblue_shop::init();
        lifecycle::register_vertical_signal_reset_hook(|| {
            nostrblue_shop::stores::shop_store::clear_caches();
            nostrblue_shop::stores::shop_store::reset_orders_loaded_flag();
        });
        // Re-scope `SHOP_DB` across guest->login and account-switch transitions (`P0-19`).
        lifecycle::register_login_start_sync_hook(|| {
            nostrblue_shop::stores::shop_store::reset_shop_for_account_transition();
            if dioxus::core::Runtime::try_current().is_some() {
                crate::platform::spawn::spawn_forever_catch_unwind("shop_account_reinit", async {
                    if let Err(e) = nostrblue_shop::stores::shop_store::init_shop_store().await {
                        log::warn!("Failed to reinitialize shop store on login: {e}");
                    }
                });
            }
        });
        lifecycle::register_login_post_relays_hook(|_generation| {
            Box::pin(async {
                if let Err(e) =
                    nostrblue_shop::stores::shop_store::ensure_shop_db_for_current_account().await
                {
                    log::warn!("Failed to ensure shop DB after relays applied: {e}");
                }
            })
        });
        // Use a detached runtime-lifetime task (never scope-bound `spawn`) so
        // unmounting the first transient shop component cannot cancel DB init.
        // Strict startup order:
        // 1. `init_shop_store()` opens `SHOP_DB` and restores persisted orders +
        //    encrypted device-local shopper presets (so `device_local_only` is known).
        // 2. Register the `shopper_presets` vertical prefs adapter ONLY AFTER
        //    device-local presets are loaded so buffered NIP-78 blobs cannot race
        //    against or overwrite a local `device_local_only` opt-out.
        // 3. Register/drain buffered NIP-17 commerce rumors AFTER `SHOP_DB` &
        //    persisted orders are loaded.
        if dioxus::core::Runtime::try_current().is_some() {
            crate::platform::spawn::spawn_forever_catch_unwind("shop_chunk_init", async {
                if let Err(e) = nostrblue_shop::stores::shop_store::init_shop_store().await {
                    log::warn!("Failed to initialize shop store: {e}");
                }
                nostrblue_shop::stores::shop_store::load_device_local_shopper_presets().await;
                register_shopper_presets_adapter();
                lifecycle::register_commerce_rumor_ingestor(
                    nostrblue_shop::stores::shop_store::ingest_unwrapped_commerce_rumor,
                );
            });
        } else {
            register_shopper_presets_adapter();
        }
    });
}

#[cfg(test)]
pub fn ensure_shop_chunk_initialized_for_test() {
    ensure_shop_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum ShopChunkArgs {
    Home { query: ShopBrowseQuery },
    ProductNew,
    ProductEdit { naddr: String },
    Cart,
    Checkout,
    Orders,
    Merchant,
    MerchantOrders,
    CollectionNew,
    ShippingNew,
    ShippingPolicy,
    Search { q: String },
    Merchants,
    Storefront { npub: String },
    Collections,
    Events,
    EventNew,
    EventDetail { naddr: String },
    Legacy,
    LegacyStall { naddr: String },
    CartSheet,
    ProductViewer { naddr: String },
    CollectionViewer { naddr: String },
    Nip15AddressViewer { naddr: String, kind: u16 },
    ProductCard { product: Box<nostrblue_core::utils::nips::nip99::Product> },
    Nip15StallCard { event: Box<NostrEvent> },
    Nip15ProductCard { event: Box<NostrEvent> },
    Nip15MarketplaceCard { event: Box<NostrEvent> },
    Nip15AuctionCard { event: Box<NostrEvent> },
}

fn render_shop_chunk(args: ShopChunkArgs) -> Element {
    ensure_shop_chunk_initialized();
    match args {
        ShopChunkArgs::Home { query } => rsx! { nostrblue_shop::routes::ShopHome { query } },
        ShopChunkArgs::ProductNew => rsx! { nostrblue_shop::routes::ShopProductNew {} },
        ShopChunkArgs::ProductEdit { naddr } => {
            rsx! { nostrblue_shop::routes::ShopProductEdit { naddr } }
        }
        ShopChunkArgs::Cart => rsx! { nostrblue_shop::routes::ShopCart {} },
        ShopChunkArgs::Checkout => rsx! { nostrblue_shop::routes::ShopCheckout {} },
        ShopChunkArgs::Orders => rsx! { nostrblue_shop::routes::ShopOrders {} },
        ShopChunkArgs::Merchant => rsx! { nostrblue_shop::routes::ShopMerchant {} },
        ShopChunkArgs::MerchantOrders => rsx! { nostrblue_shop::routes::ShopMerchantOrders {} },
        ShopChunkArgs::CollectionNew => rsx! { nostrblue_shop::routes::ShopCollectionNew {} },
        ShopChunkArgs::ShippingNew => rsx! { nostrblue_shop::routes::ShopShippingNew {} },
        ShopChunkArgs::ShippingPolicy => rsx! { nostrblue_shop::routes::ShopShippingPolicy {} },
        ShopChunkArgs::Search { q } => rsx! { nostrblue_shop::routes::ShopSearch { q } },
        ShopChunkArgs::Merchants => rsx! { nostrblue_shop::routes::ShopMerchants {} },
        ShopChunkArgs::Storefront { npub } => {
            rsx! { nostrblue_shop::routes::ShopStorefront { npub } }
        }
        ShopChunkArgs::Collections => rsx! { nostrblue_shop::routes::ShopCollections {} },
        ShopChunkArgs::Events => rsx! { nostrblue_shop::routes::ShopEvents {} },
        ShopChunkArgs::EventNew => rsx! { nostrblue_shop::routes::ShopEventNew {} },
        ShopChunkArgs::EventDetail { naddr } => {
            rsx! { nostrblue_shop::routes::ShopEventDetail { naddr } }
        }
        ShopChunkArgs::Legacy => rsx! { nostrblue_shop::routes::ShopLegacy {} },
        ShopChunkArgs::LegacyStall { naddr } => {
            rsx! { nostrblue_shop::routes::ShopLegacyStall { naddr } }
        }
        ShopChunkArgs::CartSheet => rsx! { nostrblue_shop::routes::ShopCartSheet {} },
        ShopChunkArgs::ProductViewer { naddr } => {
            rsx! { nostrblue_shop::components::viewers::shop_product_viewer::ShopProductViewer { naddr } }
        }
        ShopChunkArgs::CollectionViewer { naddr } => {
            rsx! { nostrblue_shop::components::viewers::shop_collection_viewer::ShopCollectionViewer { naddr } }
        }
        ShopChunkArgs::Nip15AddressViewer { naddr, kind } => {
            rsx! { nostrblue_shop::components::shop::Nip15AddressViewer { naddr, kind } }
        }
        ShopChunkArgs::ProductCard { product } => {
            rsx! { nostrblue_shop::components::shop::ProductCard { product: *product } }
        }
        ShopChunkArgs::Nip15StallCard { event } => {
            if let Ok(stall) = nostrblue_protocol::nip15::parse_stall(&event) {
                rsx! {
                    nostrblue_shop::components::shop::Nip15StallCard {
                        stall,
                        compact: true,
                    }
                }
            } else {
                rsx! {}
            }
        }
        ShopChunkArgs::Nip15ProductCard { event } => {
            if let Ok(product) = nostrblue_protocol::nip15::parse_product(&event) {
                rsx! {
                    nostrblue_shop::components::shop::Nip15ProductCard {
                        product,
                        compact: true,
                    }
                }
            } else {
                rsx! {}
            }
        }
        ShopChunkArgs::Nip15MarketplaceCard { event } => {
            if let Ok(marketplace) = nostrblue_protocol::nip15::parse_marketplace(&event) {
                rsx! {
                    nostrblue_shop::components::shop::Nip15MarketplaceCard { marketplace }
                }
            } else {
                rsx! {}
            }
        }
        ShopChunkArgs::Nip15AuctionCard { event } => {
            if let Ok(auction) = nostrblue_protocol::nip15::parse_auction(&event) {
                rsx! {
                    nostrblue_shop::components::shop::Nip15AuctionCard {
                        auction,
                        auto_load_bids: false,
                    }
                }
            } else {
                rsx! {}
            }
        }
    }
}

crate::define_vertical_loader!(
    pub static SHOP_LOADER: ShopChunkArgs,
    module = "shop",
    entry = render_shop_chunk
);

#[component]
pub fn ShopHome(query: ShopBrowseQuery) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Home { query },
            label: "Marketplace".to_string(),
        }
    }
}

#[component]
pub fn ShopProductNew() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::ProductNew,
            label: "New Listing".to_string(),
        }
    }
}

#[component]
pub fn ShopProductEdit(naddr: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::ProductEdit { naddr },
            label: "Edit Listing".to_string(),
        }
    }
}

#[component]
pub fn ShopCart() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Cart,
            label: "Shopping Cart".to_string(),
        }
    }
}

#[component]
pub fn ShopCheckout() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Checkout,
            label: "Checkout".to_string(),
        }
    }
}

#[component]
pub fn ShopOrders() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Orders,
            label: "Orders".to_string(),
        }
    }
}

#[component]
pub fn ShopMerchant() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Merchant,
            label: "Seller Studio".to_string(),
        }
    }
}

#[component]
pub fn ShopMerchantOrders() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::MerchantOrders,
            label: "Merchant Orders".to_string(),
        }
    }
}

#[component]
pub fn ShopCollectionNew() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::CollectionNew,
            label: "New Collection".to_string(),
        }
    }
}

#[component]
pub fn ShopShippingNew() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::ShippingNew,
            label: "New Shipping Option".to_string(),
        }
    }
}

#[component]
pub fn ShopShippingPolicy() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::ShippingPolicy,
            label: "Shipping Policy".to_string(),
        }
    }
}

#[component]
pub fn ShopSearch(q: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Search { q },
            label: "Marketplace Search".to_string(),
        }
    }
}

#[component]
pub fn ShopMerchants() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Merchants,
            label: "Merchants".to_string(),
        }
    }
}

#[component]
pub fn ShopStorefront(npub: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Storefront { npub },
            label: "Storefront".to_string(),
        }
    }
}

#[component]
pub fn ShopCollections() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Collections,
            label: "Collections".to_string(),
        }
    }
}

#[component]
pub fn ShopEvents() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Events,
            label: "Event Markets".to_string(),
        }
    }
}

#[component]
pub fn ShopEventNew() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::EventNew,
            label: "New Event Market".to_string(),
        }
    }
}

#[component]
pub fn ShopEventDetail(naddr: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::EventDetail { naddr },
            label: "Event Market".to_string(),
        }
    }
}

#[component]
pub fn ShopLegacy() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Legacy,
            label: "Legacy Stalls".to_string(),
        }
    }
}

#[component]
pub fn ShopLegacyStall(naddr: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::LegacyStall { naddr },
            label: "Legacy Stall".to_string(),
        }
    }
}

#[component]
pub fn ShopCartSheetLazy() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::CartSheet,
            label: "Shopping Cart".to_string(),
            compact: true,
        }
    }
}

#[component]
pub fn ShopProductViewerLazy(naddr: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::ProductViewer { naddr },
            label: "Product".to_string(),
        }
    }
}

#[component]
pub fn ShopCollectionViewerLazy(naddr: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::CollectionViewer { naddr },
            label: "Collection".to_string(),
        }
    }
}

#[component]
pub fn Nip15AddressViewerLazy(naddr: String, kind: u16) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Nip15AddressViewer { naddr, kind },
            label: "Marketplace Listing".to_string(),
        }
    }
}

#[component]
pub fn ProductCardLazy(product: nostrblue_core::utils::nips::nip99::Product) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::ProductCard { product: Box::new(product) },
            label: "Product".to_string(),
            compact: true,
        }
    }
}

#[component]
pub fn Nip15StallCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Nip15StallCard { event },
            label: "Stall".to_string(),
            compact: true,
        }
    }
}

#[component]
pub fn Nip15ProductCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Nip15ProductCard { event },
            label: "Product".to_string(),
            compact: true,
        }
    }
}

#[component]
pub fn Nip15MarketplaceCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Nip15MarketplaceCard { event },
            label: "Marketplace".to_string(),
            compact: true,
        }
    }
}

#[component]
pub fn Nip15AuctionCardLazy(event: Box<NostrEvent>) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: SHOP_LOADER,
            args: ShopChunkArgs::Nip15AuctionCard { event },
            label: "Auction".to_string(),
            compact: true,
        }
    }
}
