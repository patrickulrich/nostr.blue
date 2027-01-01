//! Cart management for the shop store
//!
//! Handles adding/removing items (including Event Market pickup metadata),
//! quantity updates, shipping selection, cart slide-over drawer control,
//! cross-platform cart persistence, and satoshi total recalculation.

use super::*;
use crate::stores::shop_database::{clear_persisted_cart, load_persisted_cart, save_persisted_cart};

fn cart_occurrence_matches(item_occ: Option<&str>, target_occ: Option<&str>) -> bool {
    let norm = |s: Option<&str>| -> Option<String> {
        s.map(str::trim).filter(|v| !v.is_empty()).map(|v| {
            nostrblue_protocol::nip99_commerce::normalize_coordinate(v)
                .unwrap_or_else(|| v.to_ascii_lowercase())
        })
    };
    norm(item_occ) == norm(target_occ)
}

/// Returns `true` if `item` matches the exact cart lane `(product.naddr, event_occurrence_coord)`
/// so dual shipped + pickup or multi-occurrence Event Market lanes never collide (`CM-PROD-14`).
pub fn cart_item_matches_lane(
    item: &CartItem,
    naddr: &str,
    event_occurrence_coord: Option<&str>,
) -> bool {
    item.product.naddr == naddr
        && cart_occurrence_matches(item.event_occurrence_coord.as_deref(), event_occurrence_coord)
}

/// Restore persisted cart items into memory (called on shop store initialization).
pub fn restore_persisted_cart() {
    ensure_shop_reset_hook_registered();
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

/// Canonicalize a Kind-30406 shipping reference (`naddr1...` or `30406:<PK>:<d>`)
/// into `30406:<lowercase_64_hex_pubkey>:<exact_case_d_tag>`.
pub fn canonicalize_shipping_coord(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(norm) = nostrblue_protocol::nip99_commerce::normalize_coordinate(trimmed)
        && norm.starts_with("30406:")
    {
        return Some(norm);
    }
    if let Ok(nip19) = Nip19Coordinate::from_bech32(trimmed)
        && nip19.coordinate.kind.as_u16() == KIND_SHIPPING
        && !nip19.coordinate.identifier.is_empty()
    {
        return Some(format!(
            "{KIND_SHIPPING}:{}:{}",
            nip19.coordinate.public_key.to_hex().to_ascii_lowercase(),
            nip19.coordinate.identifier
        ));
    }
    if let Some(cached) = get_cached_shipping(trimmed) {
        return nostrblue_protocol::nip99_commerce::normalize_coordinate(&cached.coordinate)
            .filter(|c| c.starts_with("30406:"))
            .or_else(|| {
                (!cached.coordinate.trim().is_empty()).then(|| cached.coordinate.trim().to_string())
            });
    }
    None
}

/// Validate that `product` is directly purchasable and carries no malformed shipping metadata
/// before admitting it into the shopping cart (`P1-146`, `P1-147`, `P1-149`).
pub fn validate_product_for_cart(product: &Product) -> std::result::Result<(), String> {
    if product.product_type == ProductType::Variable {
        return Err(
            "Select a concrete variation before adding a variable product to your cart.".to_string(),
        );
    }
    if product.stock == Some(0) {
        return Err(format!("\"{}\" is currently out of stock.", product.title));
    }
    if !product.is_purchasable() {
        return Err(format!(
            "\"{}\" is not currently available for purchase.",
            product.title
        ));
    }
    if product.has_malformed_shipping_metadata() {
        return Err(format!(
            "\"{}\" has malformed shipping metadata and cannot be checked out safely.",
            product.title
        ));
    }
    Ok(())
}

/// Add a product to the cart with optional Event Market / fulfillment metadata.
pub fn add_to_cart_with_context(
    product: Product,
    quantity: u32,
    event_market_coord: Option<String>,
    event_occurrence_coord: Option<String>,
    fulfillment_mode: Option<String>,
) {
    ensure_shop_reset_hook_registered();
    if let Err(reason) = validate_product_for_cart(&product) {
        log::warn!("Refusing to add product {} to cart: {reason}", product.coordinate);
        return;
    }
    let qty = quantity.max(1);
    let max_stock = product.stock;
    if matches!(max_stock, Some(0)) {
        return;
    }
    let mut items = CART_ITEMS.write();
    if let Some(existing) = items
        .iter_mut()
        .find(|item| cart_item_matches_lane(item, &product.naddr, event_occurrence_coord.as_deref()))
    {
        let next = existing.quantity.saturating_add(qty);
        existing.quantity = match max_stock {
            Some(s) => next.min(s),
            None => next,
        };
        existing.product = product;
        if fulfillment_mode.is_some() {
            existing.fulfillment_mode = fulfillment_mode;
        }
    } else {
        let clamped_qty = match max_stock {
            Some(s) => qty.min(s),
            None => qty,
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

fn update_cart_quantity_in_vec(
    items: &mut Vec<CartItem>,
    naddr: &str,
    event_occurrence_coord: Option<&str>,
    quantity: u32,
) {
    if quantity == 0 {
        items.retain(|item| !cart_item_matches_lane(item, naddr, event_occurrence_coord));
    } else if let Some(idx) = items
        .iter()
        .position(|item| cart_item_matches_lane(item, naddr, event_occurrence_coord))
    {
        let non_purchasable = !items[idx].product.is_purchasable()
            || items[idx].product.stock == Some(0)
            || items[idx].product.product_type == ProductType::Variable;
        if non_purchasable {
            items.remove(idx);
        } else {
            items[idx].quantity = match items[idx].product.stock {
                Some(s) => quantity.min(s),
                None => quantity,
            };
        }
    }
}

/// Update quantity for a specific cart lane `(naddr, event_occurrence_coord)`.
/// Strictly honors `stock == Some(0)` as out-of-stock (never unlimited) and removes
/// non-purchasable / Variable parent items cleanly (`CM-PROD-14`).
pub fn update_cart_quantity(naddr: &str, event_occurrence_coord: Option<&str>, quantity: u32) {
    let mut items = CART_ITEMS.write();
    update_cart_quantity_in_vec(&mut items, naddr, event_occurrence_coord, quantity);
    let snapshot = items.clone();
    drop(items);
    save_persisted_cart(&snapshot);
    recalculate_cart_total();
}

/// Clamp cart item quantity by coordinate to `available_stock` (used by checkout
/// `InsufficientStock` recovery). Removes the item if `available_stock == 0`.
pub fn clamp_cart_item_to_stock(coordinate: &str, available_stock: u32) {
    let target = normalize_shop_coord(coordinate);
    let mut items = CART_ITEMS.write();
    let mut changed = false;
    if available_stock == 0 {
        let before = items.len();
        items.retain(|item| normalize_shop_coord(&item.product.coordinate) != target);
        changed = items.len() != before;
    } else {
        for item in items.iter_mut() {
            if normalize_shop_coord(&item.product.coordinate) == target {
                if item.quantity > available_stock {
                    item.quantity = available_stock;
                    changed = true;
                }
                if item.product.stock != Some(available_stock) {
                    item.product.stock = Some(available_stock);
                    changed = true;
                }
            }
        }
    }
    if changed {
        let snapshot = items.clone();
        drop(items);
        if snapshot.is_empty() {
            clear_persisted_cart();
        } else {
            save_persisted_cart(&snapshot);
        }
        recalculate_cart_total();
    }
}

fn remove_from_cart_in_vec(
    items: &mut Vec<CartItem>,
    naddr: &str,
    event_occurrence_coord: Option<&str>,
) {
    items.retain(|item| !cart_item_matches_lane(item, naddr, event_occurrence_coord));
}

/// Remove a specific cart lane `(naddr, event_occurrence_coord)` from the cart (`CM-PROD-14`).
pub fn remove_from_cart(naddr: &str, event_occurrence_coord: Option<&str>) {
    let mut items = CART_ITEMS.write();
    remove_from_cart_in_vec(&mut items, naddr, event_occurrence_coord);
    let snapshot = items.clone();
    drop(items);
    if snapshot.is_empty() {
        clear_persisted_cart();
    } else {
        save_persisted_cart(&snapshot);
    }
    recalculate_cart_total();
}

fn set_cart_item_shipping_in_vec(
    items: &mut [CartItem],
    naddr: &str,
    event_occurrence_coord: Option<&str>,
    shipping_ref: Option<String>,
) {
    let normalized = shipping_ref.and_then(|s| {
        canonicalize_shipping_coord(&s).or_else(|| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        })
    });
    if let Some(item) = items
        .iter_mut()
        .find(|item| cart_item_matches_lane(item, naddr, event_occurrence_coord))
    {
        item.selected_shipping = normalized;
    }
}

/// Set shipping option for a specific cart lane `(naddr, event_occurrence_coord)`
/// (normalizing to canonical `30406:<lower_pk>:<exact_d>` — `CM-PROD-14`).
#[allow(dead_code)]
pub fn set_cart_item_shipping(
    naddr: &str,
    event_occurrence_coord: Option<&str>,
    shipping_ref: Option<String>,
) {
    let mut items = CART_ITEMS.write();
    set_cart_item_shipping_in_vec(&mut items, naddr, event_occurrence_coord, shipping_ref);
    let snapshot = items.clone();
    drop(items);
    save_persisted_cart(&snapshot);
    recalculate_cart_total();
}

/// Attach (or clear) one canonical `30406:<lower_pk>:<exact_d>` shipping option across
/// ALL physical shipped cart items belonging to `merchant_pubkey` (`P1-23`, `P1-116`).
pub fn set_merchant_cart_shipping(
    merchant_pubkey: &str,
    item_naddrs: &[String],
    shipping_ref: Option<String>,
) {
    let normalized = shipping_ref.and_then(|s| {
        canonicalize_shipping_coord(&s).or_else(|| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        })
    });
    let mut items = CART_ITEMS.write();
    let mut changed = false;
    for item in items.iter_mut() {
        let is_shipped_physical = !item.product.format.is_digital()
            && item.fulfillment_mode.as_deref() != Some("pickup")
            && item.event_market_coord.is_none();
        if is_shipped_physical
            && item.product.pubkey.eq_ignore_ascii_case(merchant_pubkey)
            && (item_naddrs.is_empty() || item_naddrs.iter().any(|n| n == &item.product.naddr))
        {
            item.selected_shipping = normalized.clone();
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
            cart_item_matches_lane(
                item,
                &done.product.naddr,
                done.event_occurrence_coord.as_deref(),
            )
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

/// Refresh a product snapshot inside the cart (e.g. after accepting live listing updates
/// during checkout pre-flight verification). Rebinds ALL authoritative listing fields
/// (price, weight, dimensions, shipping options & refs, adjustments, stock, signed event ID).
pub fn refresh_cart_product_snapshot(updated: &Product) {
    let target = normalize_shop_coord(&updated.coordinate);
    let mut items = CART_ITEMS.write();
    let mut changed = false;
    for item in items.iter_mut() {
        if normalize_shop_coord(&item.product.coordinate) == target {
            item.product = updated.clone();
            if updated.format.is_digital() {
                item.selected_shipping = None;
            }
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

/// Validate a cart item is eligible for pricing (fails closed on malformed shipping metadata).
fn check_item_shipping_metadata_valid(item: &CartItem) -> std::result::Result<(), String> {
    if !item.product.format.is_digital()
        && item.fulfillment_mode.as_deref() != Some("pickup")
        && item.product.has_malformed_shipping_metadata()
    {
        return Err(format!(
            "\"{}\" has malformed shipping metadata (extra_cost or shipping_adjustments).",
            item.product.title
        ));
    }
    Ok(())
}

/// Convert a currency-denominated extra shipping cost (from `shipping_option` tag element 2)
/// into the active settlement asset's minor units. Fails closed on precision or FX error.
pub fn convert_shipping_amount_to_asset_minor(
    amount: f64,
    currency: &str,
    asset: crate::services::payments::asset::PaymentAsset,
) -> std::result::Result<u64, String> {
    use crate::services::payments::asset::PaymentAsset;
    if !amount.is_finite() || amount < 0.0 {
        return Err("Shipping amount must be finite and non-negative".to_string());
    }
    if amount == 0.0 {
        return Ok(0);
    }
    nostrblue_protocol::nip99_commerce::validate_amount_for_currency(amount, currency)?;
    match asset {
        PaymentAsset::BtcSats => {
            let p = crate::utils::nip99::ProductPrice::new(amount, currency);
            p.to_sats().ok_or_else(|| {
                format!("Unable to convert shipping amount {amount} {currency} to sats")
            })
        }
        PaymentAsset::ScrupleGrains => {
            let p = crate::utils::nip99::ProductPrice::new(amount, currency);
            p.to_grains().ok_or_else(|| {
                format!("Shipping amount {amount} {currency} is not denominated in Scruple (XSL/grains)")
            })
        }
        PaymentAsset::BchSats => {
            let p = crate::utils::nip99::ProductPrice::new(amount, currency);
            if let Some(bch) = p.to_bch_sats() {
                Ok(bch)
            } else if p.is_fiat() {
                crate::services::btc_price::fiat_to_bch_sats(amount, currency).ok_or_else(|| {
                    format!("Live BCH/{currency} exchange rate unavailable for shipping amount")
                })
            } else {
                Err(format!(
                    "Unable to convert shipping amount {amount} {currency} to Bitcoin Cash"
                ))
            }
        }
    }
}

/// Resolve per-item `extra_cost` surcharge (in the item's native currency) for a selected
/// canonical `30406:` shipping coordinate, honoring BOTH direct `30406:` refs and inherited
/// `30405:` collection refs (`P1-117`). Fails closed if `extra_cost_malformed` is set.
pub fn resolve_item_shipping_extra_cost(
    product: &Product,
    selected_30406_coord: &str,
    collection_shipping_map: &HashMap<String, Vec<String>>,
) -> std::result::Result<Option<f64>, String> {
    if product.has_malformed_shipping_metadata() {
        return Err(format!(
            "\"{}\" has malformed shipping metadata.",
            product.title
        ));
    }
    let target = normalize_shop_coord(selected_30406_coord);
    if let Some(direct) = product.shipping_extra_cost_for(&target)? {
        return Ok(Some(direct));
    }
    for col_ref in product.shipping_collection_refs() {
        let col_key = normalize_shop_coord(&col_ref.coordinate);
        if let Some(inherited_opts) = collection_shipping_map.get(&col_key)
            && inherited_opts
                .iter()
                .any(|opt_coord| normalize_shop_coord(opt_coord) == target)
        {
            if col_ref.extra_cost_malformed {
                return Err(format!(
                    "Malformed extra_cost on collection shipping_option '{}'",
                    col_ref.coordinate
                ));
            }
            if col_ref.extra_cost.is_some() {
                return Ok(col_ref.extra_cost);
            }
        }
    }
    Ok(None)
}

/// Calculate the exact product-only satoshi line subtotal for a single cart item
/// (`unit_price_sats * quantity`).
///
/// Shipping is NEVER added per line item (`P1-23`) so multi-item orders from the
/// same merchant cannot double-charge flat shipping or stack flat + weight-banded policies.
pub fn calculate_item_total_sats(item: &CartItem) -> std::result::Result<u64, String> {
    check_item_shipping_metadata_valid(item)?;
    let unit_sats = item.product.price.to_sats().ok_or_else(|| {
        format!(
            "Unable to convert price {} {} to sats for '{}'",
            item.product.price.amount, item.product.price.currency, item.product.title
        )
    })?;
    unit_sats
        .checked_mul(item.quantity as u64)
        .ok_or_else(|| format!("Price overflow for '{}'", item.product.title))
}

/// Determine the settlement asset (`BtcSats`, `ScrupleGrains`, or `BchSats`) of a cart item.
pub fn item_payment_asset(item: &CartItem) -> crate::services::payments::asset::PaymentAsset {
    crate::services::payments::asset::PaymentAsset::from_currency_code(&item.product.price.currency)
}

/// Calculate the exact product-only Scruple grain line subtotal for a single cart item
/// (`unit_grains * quantity`). Shipping is layered once at the merchant level (`P1-23`).
pub fn calculate_item_total_grains(item: &CartItem) -> std::result::Result<u64, String> {
    check_item_shipping_metadata_valid(item)?;
    let unit_grains = item.product.price.to_grains().ok_or_else(|| {
        format!(
            "Item '{}' ({} {}) is not priced in Scruple (XSL/grains)",
            item.product.title, item.product.price.amount, item.product.price.currency
        )
    })?;
    unit_grains
        .checked_mul(item.quantity as u64)
        .ok_or_else(|| format!("Price overflow for '{}'", item.product.title))
}

/// Calculate the exact product-only Bitcoin Cash satoshi line subtotal for a single cart item
/// (`unit_bch_sats * quantity`). Shipping is layered once at the merchant level (`P1-23`).
pub fn calculate_item_total_bch_sats(item: &CartItem) -> std::result::Result<u64, String> {
    check_item_shipping_metadata_valid(item)?;
    let unit_bch_sats = item.product.price.to_bch_sats().ok_or_else(|| {
        format!(
            "Item '{}' ({} {}) is not priced in Bitcoin Cash (BCH/bch-sat)",
            item.product.title, item.product.price.amount, item.product.price.currency
        )
    })?;
    unit_bch_sats
        .checked_mul(item.quantity as u64)
        .ok_or_else(|| format!("Price overflow for '{}'", item.product.title))
}

/// Convert a fiat-priced cart item's product-only line subtotal into Bitcoin Cash satoshis
/// using the live `BCH_PRICES` quote table (used when buyer opts into "Pay in BCH" on fiat listings).
/// Shipping is layered once at the merchant level (`P1-23`).
pub fn calculate_fiat_item_total_bch_sats(item: &CartItem) -> std::result::Result<u64, String> {
    check_item_shipping_metadata_valid(item)?;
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
    unit_bch_sats
        .checked_mul(item.quantity as u64)
        .ok_or_else(|| format!("BCH quote overflow for '{}'", item.product.title))
}

/// Calculate ONE merchant-level flat shipping charge (base flat option + per-item `extra_cost * qty`
/// surcharges) in `asset`'s minor units (`P1-23`, `P1-117`). Fails closed on missing FX,
/// incompatible currency, malformed `extra_cost`, or overflow.
pub fn calculate_merchant_flat_shipping_minor(
    shipping: &ShippingOption,
    shipped_items: &[&CartItem],
    asset: crate::services::payments::asset::PaymentAsset,
    collection_shipping_map: &HashMap<String, Vec<String>>,
) -> std::result::Result<(u64, u64), String> {
    if shipping.is_policy_table() {
        return Err(
            "Weight-banded shipping policies must be quoted via quote_shipping_policy".to_string(),
        );
    }
    let base_minor =
        convert_shipping_amount_to_asset_minor(shipping.base_price, &shipping.currency, asset)?;
    let canonical_coord = normalize_shop_coord(&shipping.coordinate);
    let mut extra_total: u64 = 0;
    for item in shipped_items {
        if let Some(extra_unit) =
            resolve_item_shipping_extra_cost(&item.product, &canonical_coord, collection_shipping_map)?
        {
            let unit_minor = convert_shipping_amount_to_asset_minor(
                extra_unit,
                &item.product.price.currency,
                asset,
            )?;
            let line_extra = unit_minor
                .checked_mul(item.quantity as u64)
                .ok_or_else(|| format!("Shipping extra_cost overflow for '{}'", item.product.title))?;
            extra_total = extra_total
                .checked_add(line_extra)
                .ok_or_else(|| "Merchant shipping extra_cost overflow".to_string())?;
        }
    }
    Ok((base_minor, extra_total))
}

/// Build a normalized `30405:<merchant>:<d>` -> `Vec<30406:<merchant>:<d>>` shipping
/// inheritance map from a set of collections (admitting only same-author `30406:` refs).
pub fn build_collection_shipping_map_from_collections<'a>(
    collections: impl IntoIterator<Item = &'a ProductCollection>,
) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for col in collections {
        let col_key = normalize_shop_coord(&col.coordinate);
        if col_key.is_empty() {
            continue;
        }
        let col_author = col.pubkey.trim().to_ascii_lowercase();
        let entry = map.entry(col_key).or_default();
        for raw_ship in &col.shipping_options {
            let norm_ship = normalize_shop_coord(raw_ship);
            let same_author_shipping =
                nostrblue_protocol::nip99_commerce::parse_coord_parts(&norm_ship).is_some_and(
                    |(k, pk, _)| {
                        k == nostrblue_protocol::nip99_commerce::KIND_SHIPPING && pk == col_author
                    },
                );
            if same_author_shipping && !entry.contains(&norm_ship) {
                entry.push(norm_ship);
            }
        }
    }
    map
}

/// Build a cached `30405:` -> `Vec<30406:>` shipping inheritance map from
/// `MY_COLLECTIONS` and `ALL_COLLECTIONS` using `.peek()`.
pub(super) fn cached_collection_shipping_map() -> HashMap<String, Vec<String>> {
    let my_cols = MY_COLLECTIONS.peek().clone();
    let all_cols = ALL_COLLECTIONS.peek().clone();
    build_collection_shipping_map_from_collections(my_cols.iter().chain(all_cols.iter()))
}

/// Recalculate cart totals separately for Bitcoin (sats), Scruple (grains), and Bitcoin Cash (bch-sat).
/// Layers AT MOST ONE flat shipping cost per `(merchant, asset)` group (never per line item).
pub(super) fn recalculate_cart_total() {
    use crate::services::payments::asset::PaymentAsset;
    let items = CART_ITEMS.read();
    let mut total_sats: u64 = 0;
    let mut total_grains: u64 = 0;
    let mut total_bch_sats: u64 = 0;

    let mut merchant_groups: HashMap<(String, PaymentAsset), Vec<&CartItem>> = HashMap::new();
    for item in items.iter() {
        let asset = item_payment_asset(item);
        merchant_groups
            .entry((item.product.pubkey.to_ascii_lowercase(), asset))
            .or_default()
            .push(item);
    }

    let collection_shipping_map = cached_collection_shipping_map();
    for ((_, asset), group_items) in merchant_groups {
        let mut subtotal: u64 = 0;
        for item in &group_items {
            let line_res = match asset {
                PaymentAsset::BtcSats => calculate_item_total_sats(item),
                PaymentAsset::ScrupleGrains => calculate_item_total_grains(item),
                PaymentAsset::BchSats => calculate_item_total_bch_sats(item),
            };
            match line_res {
                Ok(v) => subtotal = subtotal.saturating_add(v),
                Err(e) => log::debug!("Cart item conversion pending: {}", e),
            }
        }
        let shipped_items: Vec<&CartItem> = group_items
            .iter()
            .copied()
            .filter(|i| {
                !i.product.format.is_digital()
                    && i.fulfillment_mode.as_deref() != Some("pickup")
                    && i.event_market_coord.is_none()
            })
            .collect();
        if let Some(ship_ref) = shipped_items
            .iter()
            .find_map(|i| i.selected_shipping.as_deref())
            && let Some(shipping) = get_cached_shipping(ship_ref)
            && !shipping.is_policy_table()
            && let Ok((base, extra)) = calculate_merchant_flat_shipping_minor(
                &shipping,
                &shipped_items,
                asset,
                &collection_shipping_map,
            )
        {
            subtotal = subtotal.saturating_add(base).saturating_add(extra);
        }
        match asset {
            PaymentAsset::BtcSats => total_sats = total_sats.saturating_add(subtotal),
            PaymentAsset::ScrupleGrains => total_grains = total_grains.saturating_add(subtotal),
            PaymentAsset::BchSats => total_bch_sats = total_bch_sats.saturating_add(subtotal),
        }
    }
    *CART_TOTAL_SATS.write() = total_sats;
    *CART_TOTAL_GRAINS.write() = total_grains;
    *CART_TOTAL_BCH_SATS.write() = total_bch_sats;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::payments::asset::PaymentAsset;
    use crate::utils::nip99::{
        ProductFormat, ProductPrice, ProductShippingOptionRef, ProductType, ProductVisibility,
        ShippingService,
    };

    fn make_product(d_tag: &str, price_sats: f64) -> Product {
        let pk = "a".repeat(64);
        let coord = format!("30402:{pk}:{d_tag}");
        Product {
            d_tag: d_tag.to_string(),
            event_id: format!("ev-{d_tag}"),
            pubkey: pk,
            naddr: coord.clone(),
            coordinate: coord,
            title: format!("Item {d_tag}"),
            price: ProductPrice::new(price_sats, "sats"),
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            visibility: ProductVisibility::OnSale,
            stock: Some(5),
            ..Default::default()
        }
    }

    #[test]
    fn validate_product_for_cart_rejects_variable_hidden_zero_stock_and_malformed_shipping() {
        let mut variable = make_product("shirt", 1_000.0);
        variable.product_type = ProductType::Variable;
        assert!(validate_product_for_cart(&variable).is_err());

        let mut hidden = make_product("secret", 1_000.0);
        hidden.visibility = ProductVisibility::Hidden;
        assert!(validate_product_for_cart(&hidden).is_err());

        let mut oos = make_product("empty", 1_000.0);
        oos.stock = Some(0);
        assert!(validate_product_for_cart(&oos).is_err());

        let mut bad_adj = make_product("bad-adj", 1_000.0);
        bad_adj.shipping_adjustments_malformed = true;
        assert!(validate_product_for_cart(&bad_adj).is_err());

        let mut bad_extra = make_product("bad-extra", 1_000.0);
        bad_extra.shipping_option_refs.push(ProductShippingOptionRef {
            coordinate: format!("30406:{}:std", "a".repeat(64)),
            d_tag: Some("std".into()),
            extra_cost: None,
            extra_cost_malformed: true,
        });
        assert!(validate_product_for_cart(&bad_extra).is_err());

        let ok = make_product("valid", 1_000.0);
        assert!(validate_product_for_cart(&ok).is_ok());
    }

    #[test]
    fn item_totals_are_product_only_and_merchant_flat_shipping_charges_once_plus_extra_cost() {
        let pk = "a".repeat(64);
        let ship_coord = format!("30406:{pk}:Standard-US");
        let col_coord = format!("30405:{pk}:Heavy-Col");
        let mut p1 = make_product("mug", 5_000.0);
        p1.shipping_option_refs.push(ProductShippingOptionRef {
            coordinate: ship_coord.clone(),
            d_tag: Some("Standard-US".into()),
            extra_cost: Some(300.0),
            extra_cost_malformed: false,
        });
        let mut p2 = make_product("kettle", 10_000.0);
        p2.shipping_option_refs.push(ProductShippingOptionRef {
            coordinate: col_coord.clone(),
            d_tag: Some("Heavy-Col".into()),
            extra_cost: Some(500.0),
            extra_cost_malformed: false,
        });

        let c1 = CartItem {
            product: p1,
            quantity: 2,
            selected_shipping: Some(ship_coord.clone()),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        };
        let c2 = CartItem {
            product: p2,
            quantity: 1,
            selected_shipping: Some(ship_coord.clone()),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        };

        // Product-only subtotals MUST NOT include flat shipping per line item
        assert_eq!(calculate_item_total_sats(&c1).unwrap(), 10_000);
        assert_eq!(calculate_item_total_sats(&c2).unwrap(), 10_000);

        let shipping = ShippingOption {
            pubkey: pk.clone(),
            d_tag: "Standard-US".into(),
            coordinate: ship_coord.clone(),
            title: "Standard".into(),
            base_price: 2_000.0,
            currency: "SATS".into(),
            countries: vec!["US".into()],
            service: ShippingService::Standard,
            ..Default::default()
        };
        let mut col_map = HashMap::new();
        col_map.insert(col_coord, vec![ship_coord.clone()]);

        // One base flat charge (2000) + c1 extra (300 * 2 = 600) + c2 collection extra (500 * 1 = 500)
        let (base, extra) =
            calculate_merchant_flat_shipping_minor(&shipping, &[&c1, &c2], PaymentAsset::BtcSats, &col_map)
                .unwrap();
        assert_eq!(base, 2_000);
        assert_eq!(extra, 1_100);
    }

    #[test]
    fn cart_mutations_isolate_shipped_and_event_occurrence_lanes_for_same_product() {
        let org = "b".repeat(64);
        let prod = make_product("bread", 4_000.0);
        let naddr = prod.naddr.clone();
        let occ_sat = format!("31923:{org}:fair-sat");
        let occ_sun = format!("31923:{org}:fair-sun");
        let ship_coord = format!("30406:{}:us-std", "a".repeat(64));

        let mut cart = vec![
            CartItem {
                product: prod.clone(),
                quantity: 1,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: Some("shipping".into()),
            },
            CartItem {
                product: prod.clone(),
                quantity: 2,
                selected_shipping: None,
                event_market_coord: Some(format!("30409:{org}:fair")),
                event_occurrence_coord: Some(occ_sat.clone()),
                fulfillment_mode: Some("pickup".into()),
            },
            CartItem {
                product: prod,
                quantity: 3,
                selected_shipping: None,
                event_market_coord: Some(format!("30409:{org}:fair")),
                event_occurrence_coord: Some(occ_sun.clone()),
                fulfillment_mode: Some("pickup".into()),
            },
        ];

        // Mutating quantity on Saturday pickup (even with uppercase hex pubkey) MUST NOT alter
        // shipped or Sunday lanes, while respecting NIP-01 case-sensitive `d`-tags.
        let occ_sat_upper_pk = format!("31923:{}:fair-sat", org.to_ascii_uppercase());
        update_cart_quantity_in_vec(&mut cart, &naddr, Some(&occ_sat_upper_pk), 4);
        assert_eq!(cart[0].quantity, 1);
        assert_eq!(cart[1].quantity, 4);
        assert_eq!(cart[2].quantity, 3);

        // Setting shipping on shipped lane (None occurrence) MUST NOT touch pickup lanes.
        set_cart_item_shipping_in_vec(&mut cart, &naddr, None, Some(ship_coord.clone()));
        assert_eq!(cart[0].selected_shipping.as_deref(), Some(ship_coord.as_str()));
        assert_eq!(cart[1].selected_shipping, None);
        assert_eq!(cart[2].selected_shipping, None);

        // Removing Saturday pickup lane MUST leave shipped and Sunday pickup lanes intact.
        remove_from_cart_in_vec(&mut cart, &naddr, Some(&occ_sat));
        assert_eq!(cart.len(), 2);
        assert_eq!(cart[0].event_occurrence_coord, None);
        assert_eq!(cart[1].event_occurrence_coord.as_deref(), Some(occ_sun.as_str()));
    }

    #[test]
    fn build_collection_shipping_map_filters_same_author_and_resolves_extra_cost() {
        let merchant_pk = "a".repeat(64);
        let attacker_pk = "b".repeat(64);
        let col_coord = format!("30405:{merchant_pk}:holiday");
        let ship_coord = format!("30406:{merchant_pk}:us-std");
        let foreign_ship = format!("30406:{attacker_pk}:evil-std");
        let col = ProductCollection {
            d_tag: "holiday".into(),
            event_id: "ev-col".into(),
            pubkey: merchant_pk.clone(),
            naddr: col_coord.clone(),
            coordinate: col_coord.clone(),
            created_at: 100,
            title: "Holiday".into(),
            products: Vec::new(),
            description: None,
            summary: None,
            image: None,
            location: None,
            geohash: None,
            shipping_options: vec![ship_coord.clone(), foreign_ship.clone()],
        };
        let map = build_collection_shipping_map_from_collections([&col]);
        assert_eq!(map.get(&col_coord), Some(&vec![ship_coord.clone()]));

        let mut p = make_product("gift", 5_000.0);
        p.shipping_option_refs = vec![ProductShippingOptionRef {
            coordinate: col_coord,
            d_tag: Some("holiday".into()),
            extra_cost: Some(400.0),
            extra_cost_malformed: false,
        }];
        let item = CartItem {
            product: p,
            quantity: 2,
            selected_shipping: Some(ship_coord.clone()),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: Some("shipping".into()),
        };
        let shipping = ShippingOption {
            coordinate: ship_coord,
            pubkey: merchant_pk,
            base_price: 1_500.0,
            currency: "SATS".into(),
            countries: vec!["US".into()],
            service: ShippingService::Standard,
            ..Default::default()
        };
        let (base, extra) = calculate_merchant_flat_shipping_minor(
            &shipping,
            &[&item],
            PaymentAsset::BtcSats,
            &map,
        )
        .unwrap();
        assert_eq!(base, 1_500);
        assert_eq!(extra, 800);
    }
}
