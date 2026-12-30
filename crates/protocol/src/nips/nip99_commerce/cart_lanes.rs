//! Multi-asset and fulfillment-lane checkout batch partitioning.
//!
//! Ensures every checkout batch is coherent across settlement asset (`BTC`,
//! `BCH`, `Scruple`), merchant pubkey, and fulfillment lane (`Digital`,
//! `Shipping`, or distinct `EventPickup` market occurrences). Digital items may
//! coalesce ONLY into a sole `Shipping` batch for the same `(merchant, asset)`
//! and are NEVER coalesced into `EventPickup` batches.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::normalize_currency_identity;

/// Settlement asset family for checkout batch partitioning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckoutAssetKey {
    Btc,
    Bch,
    Scruple,
}

impl CheckoutAssetKey {
    pub fn from_currency(currency: &str) -> Self {
        match normalize_currency_identity(currency).as_str() {
            "BCH" | "BCH-SAT" => Self::Bch,
            "XSL" | "GRAINS" => Self::Scruple,
            _ => Self::Btc,
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::Btc => "btc",
            Self::Bch => "bch",
            Self::Scruple => "xsl",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Btc => "Bitcoin (Sats)",
            Self::Bch => "Bitcoin Cash (BCH)",
            Self::Scruple => "Scruple (XSL)",
        }
    }
}

/// Fulfillment lane for an item in the shopping cart.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FulfillmentLane {
    Digital,
    Shipping,
    EventPickup {
        market_coord: String,
        occurrence_coord: String,
    },
}

impl FulfillmentLane {
    pub fn is_physical(&self) -> bool {
        !matches!(self, Self::Digital)
    }

    pub fn lane_key(&self) -> String {
        match self {
            Self::Digital => "digital".to_string(),
            Self::Shipping => "shipping".to_string(),
            Self::EventPickup {
                market_coord,
                occurrence_coord,
            } => format!("pickup:{market_coord}:{occurrence_coord}"),
        }
    }
}

/// Minimal cart line item input for lane partitioning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CartLaneItem {
    pub item_key: String,
    pub product_coord: String,
    pub merchant_pubkey: String,
    pub asset: CheckoutAssetKey,
    pub lane: FulfillmentLane,
    pub quantity: u32,
    pub unit_amount_minor: u64,
    pub currency: String,
}

/// Coherent checkout batch ready for shipping/pickup & single-asset payment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckoutBatch {
    pub batch_key: String,
    pub merchant_pubkey: String,
    pub asset: CheckoutAssetKey,
    pub primary_lane: FulfillmentLane,
    pub has_digital_items: bool,
    pub items: Vec<CartLaneItem>,
}

/// Partition cart items into coherent checkout batches by `(merchant, asset, lane)`.
///
/// Rules:
/// - Items with different merchants or different settlement assets never mix.
/// - Distinct physical lanes (`Shipping` vs `EventPickup`, or two different
///   Event Market occurrences) are always partitioned into separate batches.
/// - `Digital` items for a `(merchant, asset)` coalesce ONLY into a sole
///   `FulfillmentLane::Shipping` batch for that `(merchant, asset)`. They are
///   NEVER coalesced into `FulfillmentLane::EventPickup` batches so Event Market
///   pickup metadata and Digital Delivery UI never collide or drop.
pub fn partition_checkout_batches(items: &[CartLaneItem]) -> Vec<CheckoutBatch> {
    let mut by_merchant_asset: BTreeMap<(String, CheckoutAssetKey), Vec<CartLaneItem>> =
        BTreeMap::new();
    for item in items {
        let merchant = item.merchant_pubkey.trim().to_ascii_lowercase();
        let mut normalized = item.clone();
        normalized.merchant_pubkey = merchant.clone();
        by_merchant_asset
            .entry((merchant, item.asset))
            .or_default()
            .push(normalized);
    }

    let mut batches = Vec::new();

    for ((merchant, asset), group_items) in by_merchant_asset {
        let mut digital_items: Vec<CartLaneItem> = Vec::new();
        let mut physical_lanes: BTreeMap<FulfillmentLane, Vec<CartLaneItem>> = BTreeMap::new();

        for item in group_items {
            if item.lane.is_physical() {
                physical_lanes
                    .entry(item.lane.clone())
                    .or_default()
                    .push(item);
            } else {
                digital_items.push(item);
            }
        }

        let only_shipping = physical_lanes.len() == 1
            && physical_lanes
                .keys()
                .next()
                .is_some_and(|lane| matches!(lane, FulfillmentLane::Shipping));
        if only_shipping && !digital_items.is_empty() {
            // Safe to coalesce digital items into the sole standard Shipping batch,
            // never into an EventPickup batch.
            let (lane, mut lane_items) = physical_lanes.into_iter().next().unwrap();
            lane_items.extend(digital_items);
            let batch_key = format!("{merchant}:{}:{}", asset.code(), lane.lane_key());
            batches.push(CheckoutBatch {
                batch_key,
                merchant_pubkey: merchant,
                asset,
                primary_lane: lane,
                has_digital_items: true,
                items: lane_items,
            });
            continue;
        }

        if !digital_items.is_empty() {
            let lane = FulfillmentLane::Digital;
            let batch_key = format!("{merchant}:{}:{}", asset.code(), lane.lane_key());
            batches.push(CheckoutBatch {
                batch_key,
                merchant_pubkey: merchant.clone(),
                asset,
                primary_lane: lane,
                has_digital_items: true,
                items: digital_items,
            });
        }

        for (lane, lane_items) in physical_lanes {
            let batch_key = format!("{merchant}:{}:{}", asset.code(), lane.lane_key());
            batches.push(CheckoutBatch {
                batch_key,
                merchant_pubkey: merchant.clone(),
                asset,
                primary_lane: lane,
                has_digital_items: false,
                items: lane_items,
            });
        }
    }

    batches
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_item(key: &str, merchant: &str, asset: CheckoutAssetKey, lane: FulfillmentLane) -> CartLaneItem {
        CartLaneItem {
            item_key: key.into(),
            product_coord: format!("30402:{merchant}:{key}"),
            merchant_pubkey: merchant.into(),
            asset,
            lane,
            quantity: 1,
            unit_amount_minor: 1000,
            currency: match asset {
                CheckoutAssetKey::Btc => "SATS".into(),
                CheckoutAssetKey::Bch => "BCH".into(),
                CheckoutAssetKey::Scruple => "XSL".into(),
            },
        }
    }

    #[test]
    fn test_coalesces_digital_with_single_physical_lane() {
        let m = "a".repeat(64);
        let batches = partition_checkout_batches(&[
            mk_item("shirt", &m, CheckoutAssetKey::Btc, FulfillmentLane::Shipping),
            mk_item("ebook", &m, CheckoutAssetKey::Btc, FulfillmentLane::Digital),
        ]);
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].primary_lane, FulfillmentLane::Shipping);
        assert!(batches[0].has_digital_items);
        assert_eq!(batches[0].items.len(), 2);
    }

    #[test]
    fn test_splits_conflicting_physical_lanes_and_assets() {
        let m = "a".repeat(64);
        let pickup = FulfillmentLane::EventPickup {
            market_coord: format!("30409:{m}:mkt"),
            occurrence_coord: format!("31923:{m}:occ1"),
        };
        let batches = partition_checkout_batches(&[
            mk_item("shirt", &m, CheckoutAssetKey::Btc, FulfillmentLane::Shipping),
            mk_item("coffee", &m, CheckoutAssetKey::Btc, pickup),
            mk_item("ebook", &m, CheckoutAssetKey::Btc, FulfillmentLane::Digital),
            mk_item("silver", &m, CheckoutAssetKey::Scruple, FulfillmentLane::Shipping),
        ]);
        // BTC: Digital separate + Shipping separate + EventPickup separate; Scruple: Shipping separate
        assert_eq!(batches.len(), 4);
    }

    #[test]
    fn test_never_coalesces_digital_into_event_pickup_batch() {
        let m = "a".repeat(64);
        let pickup = FulfillmentLane::EventPickup {
            market_coord: format!("30409:{m}:mkt"),
            occurrence_coord: format!("31923:{m}:occ1"),
        };
        let batches = partition_checkout_batches(&[
            mk_item("coffee", &m, CheckoutAssetKey::Btc, pickup.clone()),
            mk_item("ebook", &m, CheckoutAssetKey::Btc, FulfillmentLane::Digital),
        ]);
        assert_eq!(batches.len(), 2);
        let digital_batch = batches
            .iter()
            .find(|b| b.primary_lane == FulfillmentLane::Digital)
            .expect("digital items must keep their own batch");
        assert!(digital_batch.has_digital_items);
        assert_eq!(digital_batch.items.len(), 1);
        assert_eq!(digital_batch.items[0].item_key, "ebook");

        let pickup_batch = batches
            .iter()
            .find(|b| b.primary_lane == pickup)
            .expect("event pickup items must stay in their own batch");
        assert!(!pickup_batch.has_digital_items);
        assert_eq!(pickup_batch.items.len(), 1);
        assert_eq!(pickup_batch.items[0].item_key, "coffee");
    }
}
