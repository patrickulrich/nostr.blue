//! Cart management for the shop store
//!
//! Handles adding/removing items (including Event Market pickup metadata),
//! quantity updates, shipping selection, cart slide-over drawer control,
//! cross-platform cart persistence, and satoshi total recalculation.

use super::*;
use crate::stores::shop_database::{clear_persisted_cart, load_persisted_cart, save_persisted_cart};

/// Restore persisted cart items into memory (called on shop store initialization).
pub fn restore_persisted_cart() {
    let saved = load_persisted_cart();
    if !saved.is_empty() && CART_ITEMS.peek().is_empty() {
        *CART_ITEMS.write() = saved;
        recalculate_cart_total();
    }
}

/// Open the slide-over CartSheet from any `/marketplace/*` page.
pub fn open_cart_drawer() {
    *CART_DRAWER_OPEN.write() = true;
}

/// Close the slide-over CartSheet.
pub fn close_cart_drawer() {
    *CART_DRAWER_OPEN.write() = false;
}

/// Add a product to the cart (standard storefront listing).
pub fn add_to_cart(product: Product, quantity: u32) {
    add_to_cart_with_context(product, quantity, None, None, None);
}

/// Add a product to the cart with optional Event Market / fulfillment metadata.
pub fn add_to_cart_with_context(
    product: Product,
    quantity: u32,
    event_market_coord: Option<String>,
    event_occurrence_coord: Option<String>,
    fulfillment_mode: Option<String>,
) {
    let qty = quantity.max(1);
    let max_stock = product.stock;
    let mut items = CART_ITEMS.write();
    if let Some(existing) = items.iter_mut().find(|item| {
        item.product.naddr == product.naddr
            && item.event_occurrence_coord == event_occurrence_coord
    }) {
        let next = existing.quantity.saturating_add(qty);
        existing.quantity = match max_stock {
            Some(s) if s > 0 => next.min(s),
            _ => next,
        };
        if fulfillment_mode.is_some() {
            existing.fulfillment_mode = fulfillment_mode;
        }
    } else {
        let clamped_qty = match max_stock {
            Some(s) if s > 0 => qty.min(s),
            _ => qty,
        };
        items.push(CartItem {
            product,
            quantity: clamped_qty,
            selected_shipping: None,
            event_market_coord,
            event_occurrence_coord,
            fulfillment_mode,
        });
    }
    let snapshot = items.clone();
    drop(items);
    save_persisted_cart(&snapshot);
    recalculate_cart_total();
}

/// Update quantity for a cart item.
pub fn update_cart_quantity(naddr: &str, quantity: u32) {
    let mut items = CART_ITEMS.write();
    if quantity == 0 {
        items.retain(|item| item.product.naddr != naddr);
    } else if let Some(item) = items.iter_mut().find(|item| item.product.naddr == naddr) {
        item.quantity = match item.product.stock {
            Some(s) if s > 0 => quantity.min(s),
            _ => quantity,
        };
    }
    let snapshot = items.clone();
    drop(items);
    save_persisted_cart(&snapshot);
    recalculate_cart_total();
}

/// Remove an item from the cart.
pub fn remove_from_cart(naddr: &str) {
    let mut items = CART_ITEMS.write();
    items.retain(|item| item.product.naddr != naddr);
    let snapshot = items.clone();
    drop(items);
    save_persisted_cart(&snapshot);
    recalculate_cart_total();
}

/// Set shipping option for a cart item.
pub fn set_cart_item_shipping(naddr: &str, shipping_naddr: Option<String>) {
    let mut items = CART_ITEMS.write();
    if let Some(item) = items.iter_mut().find(|item| item.product.naddr == naddr) {
        item.selected_shipping = shipping_naddr;
    }
    let snapshot = items.clone();
    drop(items);
    save_persisted_cart(&snapshot);
    recalculate_cart_total();
}

/// Remove all items belonging to a specific settlement asset (used after single-asset checkout
/// when a cart contains both Bitcoin and Scruple items).
#[allow(dead_code)]
pub fn remove_asset_items_from_cart(asset: crate::services::payments::asset::PaymentAsset) {
    let mut items = CART_ITEMS.write();
    items.retain(|item| item_payment_asset(item) != asset);
    let snapshot = items.clone();
    drop(items);
    if snapshot.is_empty() {
        clear_persisted_cart();
    } else {
        save_persisted_cart(&snapshot);
    }
    recalculate_cart_total();
}

/// Remove only the specific checked-out cart items (identified by `(naddr, event_occurrence_coord)`).
pub fn remove_cart_items_for_batch(checked_out: &[CartItem]) {
    let mut items = CART_ITEMS.write();
    items.retain(|item| {
        !checked_out.iter().any(|done| {
            done.product.naddr == item.product.naddr
                && done.event_occurrence_coord == item.event_occurrence_coord
        })
    });
    let snapshot = items.clone();
    drop(items);
    if snapshot.is_empty() {
        clear_persisted_cart();
    } else {
        save_persisted_cart(&snapshot);
    }
    recalculate_cart_total();
}

/// Refresh a product snapshot inside the cart (e.g. after accepting live price updates
/// during checkout pre-flight verification).
pub fn refresh_cart_product_snapshot(updated: &Product) {
    let mut items = CART_ITEMS.write();
    let mut changed = false;
    for item in items.iter_mut() {
        if item.product.coordinate.eq_ignore_ascii_case(&updated.coordinate) {
            item.product = updated.clone();
            if let Some(stock) = updated.stock
                && stock > 0
                && item.quantity > stock
            {
                item.quantity = stock;
            }
            changed = true;
        }
    }
    if changed {
        let snapshot = items.clone();
        drop(items);
        save_persisted_cart(&snapshot);
        recalculate_cart_total();
    }
}

/// Clear the entire cart.
pub fn clear_cart() {
    CART_ITEMS.write().clear();
    *CART_TOTAL_SATS.write() = 0;
    *CART_TOTAL_GRAINS.write() = 0;
    *CART_TOTAL_BCH_SATS.write() = 0;
    clear_persisted_cart();
}

/// Get cart item count.
pub fn get_cart_count() -> usize {
    CART_ITEMS
        .read()
        .iter()
        .map(|item| item.quantity as usize)
        .sum()
}

/// Group cart items by merchant pubkey (preserving insertion order).
pub fn group_cart_by_merchant(items: &[CartItem]) -> Vec<(String, Vec<CartItem>)> {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, Vec<CartItem>> = HashMap::new();
    for item in items {
        let pk = item.product.pubkey.clone();
        if !grouped.contains_key(&pk) {
            order.push(pk.clone());
        }
        grouped.entry(pk).or_default().push(item.clone());
    }
    order
        .into_iter()
        .filter_map(|pk| grouped.remove(&pk).map(|list| (pk, list)))
        .collect()
}

/// Calculate the exact satoshi total for a single cart item, including quantity
/// and selected shipping cost. Fails closed if currency conversion (`to_sats()`)
/// is unavailable (e.g. unloaded FX rate or unsupported currency) or overflows.
pub fn calculate_item_total_sats(item: &CartItem) -> std::result::Result<u64, String> {
    let unit_sats = item.product.price.to_sats().ok_or_else(|| {
        format!(
            "Unable to convert price {} {} to sats for '{}'",
            item.product.price.amount, item.product.price.currency, item.product.title
        )
    })?;
    let mut item_total = unit_sats
        .checked_mul(item.quantity as u64)
        .ok_or_else(|| format!("Price overflow for '{}'", item.product.title))?;
    // Event Market pickup items incur zero shipping cost.
    if item.fulfillment_mode.as_deref() == Some("pickup") {
        return Ok(item_total);
    }
    if let Some(shipping_naddr) = &item.selected_shipping {
        let shipping = get_cached_shipping(shipping_naddr).ok_or_else(|| {
            format!(
                "Selected shipping option not loaded for '{}'",
                item.product.title
            )
        })?;
        let shipping_sats = shipping.to_sats().ok_or_else(|| {
            format!(
                "Unable to convert shipping {} {} to sats for '{}'",
                shipping.base_price, shipping.currency, shipping.title
            )
        })?;
        item_total = item_total
            .checked_add(shipping_sats)
            .ok_or_else(|| format!("Shipping total overflow for '{}'", item.product.title))?;
    }
    Ok(item_total)
}

/// Determine the settlement asset (`BtcSats` vs `ScrupleGrains`) of a cart item.
pub fn item_payment_asset(item: &CartItem) -> crate::services::payments::asset::PaymentAsset {
    crate::services::payments::asset::PaymentAsset::from_currency_code(&item.product.price.currency)
}

/// Calculate the exact Scruple grain total for a single Scruple-priced cart item,
/// including quantity and selected shipping cost. Fails closed if the item is not
/// Scruple-priced, shipping is non-Scruple and non-free, or arithmetic overflows.
pub fn calculate_item_total_grains(item: &CartItem) -> std::result::Result<u64, String> {
    let unit_grains = item.product.price.to_grains().ok_or_else(|| {
        format!(
            "Item '{}' ({} {}) is not priced in Scruple (XSL/grains)",
            item.product.title, item.product.price.amount, item.product.price.currency
        )
    })?;
    let mut item_total = unit_grains
        .checked_mul(item.quantity as u64)
        .ok_or_else(|| format!("Price overflow for '{}'", item.product.title))?;
    if item.fulfillment_mode.as_deref() == Some("pickup") {
        return Ok(item_total);
    }
    if let Some(shipping_naddr) = &item.selected_shipping {
        let shipping = get_cached_shipping(shipping_naddr).ok_or_else(|| {
            format!(
                "Selected shipping option not loaded for '{}'",
                item.product.title
            )
        })?;
        let shipping_grains = shipping.to_grains().ok_or_else(|| {
            format!(
                "Shipping rate {} {} for '{}' is not denominated in Scruple (XSL/grains)",
                shipping.base_price, shipping.currency, shipping.title
            )
        })?;
        item_total = item_total
            .checked_add(shipping_grains)
            .ok_or_else(|| format!("Shipping total overflow for '{}'", item.product.title))?;
    }
    Ok(item_total)
}

/// Calculate the exact Bitcoin Cash satoshi total for a single BCH-priced cart item,
/// including quantity and selected shipping cost. Fails closed if the item is not
/// BCH-priced, shipping is non-BCH and non-free, or arithmetic overflows.
pub fn calculate_item_total_bch_sats(item: &CartItem) -> std::result::Result<u64, String> {
    let unit_bch_sats = item.product.price.to_bch_sats().ok_or_else(|| {
        format!(
            "Item '{}' ({} {}) is not priced in Bitcoin Cash (BCH/bch-sat)",
            item.product.title, item.product.price.amount, item.product.price.currency
        )
    })?;
    let mut item_total = unit_bch_sats
        .checked_mul(item.quantity as u64)
        .ok_or_else(|| format!("Price overflow for '{}'", item.product.title))?;
    if item.fulfillment_mode.as_deref() == Some("pickup") {
        return Ok(item_total);
    }
    if let Some(shipping_naddr) = &item.selected_shipping {
        let shipping = get_cached_shipping(shipping_naddr).ok_or_else(|| {
            format!(
                "Selected shipping option not loaded for '{}'",
                item.product.title
            )
        })?;
        let shipping_bch_sats = shipping.to_bch_sats().ok_or_else(|| {
            format!(
                "Shipping rate {} {} for '{}' is not denominated in Bitcoin Cash (BCH/bch-sat)",
                shipping.base_price, shipping.currency, shipping.title
            )
        })?;
        item_total = item_total
            .checked_add(shipping_bch_sats)
            .ok_or_else(|| format!("Shipping total overflow for '{}'", item.product.title))?;
    }
    Ok(item_total)
}

/// Convert a fiat-priced cart item (and optional fiat/free shipping) into Bitcoin Cash satoshis
/// using the live `BCH_PRICES` quote table (used when buyer opts into "Pay in BCH" on fiat listings).
pub fn calculate_fiat_item_total_bch_sats(item: &CartItem) -> std::result::Result<u64, String> {
    if !item.product.price.is_fiat() {
        return Err(format!(
            "Item '{}' is not fiat-priced ({})",
            item.product.title, item.product.price.currency
        ));
    }
    let unit_bch_sats = crate::services::btc_price::fiat_to_bch_sats(
        item.product.price.amount,
        &item.product.price.currency,
    )
    .ok_or_else(|| {
        format!(
            "Live BCH/{} exchange rate unavailable for '{}'",
            item.product.price.currency, item.product.title
        )
    })?;
    let mut item_total = unit_bch_sats
        .checked_mul(item.quantity as u64)
        .ok_or_else(|| format!("BCH quote overflow for '{}'", item.product.title))?;
    if item.fulfillment_mode.as_deref() == Some("pickup") {
        return Ok(item_total);
    }
    if let Some(shipping_naddr) = &item.selected_shipping {
        let shipping = get_cached_shipping(shipping_naddr).ok_or_else(|| {
            format!(
                "Selected shipping option not loaded for '{}'",
                item.product.title
            )
        })?;
        let ship_bch_sats = if shipping.base_price == 0.0 {
            0
        } else if let Some(bch) = shipping.to_bch_sats() {
            bch
        } else {
            crate::services::btc_price::fiat_to_bch_sats(shipping.base_price, &shipping.currency)
                .ok_or_else(|| {
                    format!(
                        "Unable to quote shipping {} {} in BCH for '{}'",
                        shipping.base_price, shipping.currency, shipping.title
                    )
                })?
        };
        item_total = item_total
            .checked_add(ship_bch_sats)
            .ok_or_else(|| format!("Shipping BCH quote overflow for '{}'", item.product.title))?;
    }
    Ok(item_total)
}

/// Recalculate cart totals separately for Bitcoin (sats), Scruple (grains), and Bitcoin Cash (bch-sat).
pub(super) fn recalculate_cart_total() {
    use crate::services::payments::asset::PaymentAsset;
    let items = CART_ITEMS.read();
    let mut total_sats: u64 = 0;
    let mut total_grains: u64 = 0;
    let mut total_bch_sats: u64 = 0;
    for item in items.iter() {
        match item_payment_asset(item) {
            PaymentAsset::BtcSats => match calculate_item_total_sats(item) {
                Ok(item_sats) => {
                    total_sats = total_sats.saturating_add(item_sats);
                }
                Err(e) => {
                    log::debug!("Cart item sat conversion pending: {}", e);
                }
            },
            PaymentAsset::ScrupleGrains => match calculate_item_total_grains(item) {
                Ok(item_grains) => {
                    total_grains = total_grains.saturating_add(item_grains);
                }
                Err(e) => {
                    log::debug!("Cart item grain conversion pending: {}", e);
                }
            },
            PaymentAsset::BchSats => match calculate_item_total_bch_sats(item) {
                Ok(item_bch) => {
                    total_bch_sats = total_bch_sats.saturating_add(item_bch);
                }
                Err(e) => {
                    log::debug!("Cart item BCH conversion pending: {}", e);
                }
            },
        }
    }
    *CART_TOTAL_SATS.write() = total_sats;
    *CART_TOTAL_GRAINS.write() = total_grains;
    *CART_TOTAL_BCH_SATS.write() = total_bch_sats;
}
