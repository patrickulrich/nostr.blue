//! Shop/Marketplace components (NIP-99)
//!
//! Components for displaying products, cart, checkout, and orders
/// Default maximum quantity for items without explicit stock limit
pub const DEFAULT_MAX_QUANTITY: u32 = 99;
mod cart_item;
mod cart_summary;
mod category_selector;
mod condition_badge;
mod image_carousel;
mod merchant_card;
mod nip15_cards;
mod order_card;
mod order_status_badge;
mod price_display;
mod product_card;
mod product_grid;
mod quantity_selector;
mod review_card;
mod review_form;
mod variation_selector;
pub use cart_item::CartItemCard;
pub use cart_summary::CartSummary;
#[allow(unused_imports)]
pub use category_selector::CategorySelector;
pub use condition_badge::ConditionBadge;
pub use image_carousel::ImageCarousel;
pub use merchant_card::MerchantCard;
pub use nip15_cards::{
    Nip15AddressViewer, Nip15AuctionCard, Nip15MarketplaceCard, Nip15ProductCard, Nip15StallCard,
};
#[allow(unused_imports)]
pub use order_card::OrderCard;
pub use order_status_badge::OrderStatusBadge;
pub use price_display::PriceDisplay;
pub use product_card::{ProductCard, ProductCardSkeleton};
#[allow(unused_imports)]
pub use product_grid::ProductGrid;
pub use quantity_selector::QuantitySelector;
pub use review_card::ReviewCard;
pub use review_form::ReviewForm;
pub use variation_selector::ProductVariationSelector;
