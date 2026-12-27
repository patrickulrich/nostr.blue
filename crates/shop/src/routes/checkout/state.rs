//! Checkout state, `CheckoutFormState` store, multi-asset batch grouping,
//! weight-banded shipping quoting, and encrypted `ShopDatabase` receipt persistence.

use crate::services::btc_price::{BCH_PRICES, BTC_PRICES, RateTableStoreExt};
use crate::services::payments::asset::PaymentAsset;
use crate::stores::shop_database::PersistedShopReceipt;
use crate::stores::shop_store::{
    self, calculate_fiat_item_total_bch_sats, calculate_item_total_bch_sats,
    calculate_item_total_grains, calculate_item_total_sats, item_payment_asset,
};
use crate::utils::format::format_npub_short;
use crate::utils::nip99::CartItem;
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::{
    currency_fraction_digits, quote_shipping_policy, CartLaneItem, CheckoutAssetKey,
    CheckoutBatch, FulfillmentLane, QuoteItemFulfillment, ShippingDestination,
    ShippingPolicyQuote, ShippingPolicyTable, ShippingPricingRates, ShippingQuoteError,
    ShippingQuoteItem,
};
use std::collections::{BTreeMap, HashMap};

/// Checkout progression steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckoutStep {
    #[default]
    Review,
    Shipping,
    Payment,
    Complete,
}

/// Shared checkout form state stored in a Dioxus `Store` and provided via context.
#[derive(Clone, Debug, Default, PartialEq, Store)]
pub struct CheckoutFormState {
    pub step: CheckoutStep,
    pub selected_batch_key: Option<String>,
    pub recipient_name: String,
    pub street1: String,
    pub street2: String,
    pub city: String,
    pub state_region: String,
    pub postal_code: String,
    pub country: String,
    pub phone: String,
    pub email: String,
    pub delivery_notes: String,
    pub selected_preset_id: Option<String>,
    pub pay_fiat_in_bch: bool,
    pub selected_rail: Option<String>,
}

impl CheckoutFormState {
    /// Format the current address fields into a clean multiline postal string.
    pub fn formatted_shipping_address(&self) -> Option<String> {
        let mut lines = Vec::new();
        if !self.recipient_name.trim().is_empty() {
            lines.push(self.recipient_name.trim().to_string());
        }
        if !self.street1.trim().is_empty() {
            lines.push(self.street1.trim().to_string());
        }
        if !self.street2.trim().is_empty() {
            lines.push(self.street2.trim().to_string());
        }
        let city_state_zip = [
            self.city.trim(),
            self.state_region.trim(),
            self.postal_code.trim(),
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
        if !city_state_zip.is_empty() {
            lines.push(city_state_zip);
        }
        let country = self.country.trim().to_ascii_uppercase();
        if !country.is_empty() {
            lines.push(country);
        }
        if !self.phone.trim().is_empty() {
            lines.push(format!("Tel: {}", self.phone.trim()));
        }
        if !self.delivery_notes.trim().is_empty() {
            lines.push(format!("Note: {}", self.delivery_notes.trim()));
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    pub fn destination(&self) -> ShippingDestination {
        ShippingDestination {
            country: self.country.trim().to_ascii_uppercase(),
            subdivision: (!self.state_region.trim().is_empty())
                .then(|| self.state_region.trim().to_string()),
            postal_code: (!self.postal_code.trim().is_empty())
                .then(|| self.postal_code.trim().to_string()),
        }
    }

    pub fn has_minimum_address(&self) -> bool {
        !self.recipient_name.trim().is_empty()
            && !self.street1.trim().is_empty()
            && !self.city.trim().is_empty()
            && self.country.trim().len() == 2
    }
}

/// Per-merchant payment tracking for single- and multi-merchant checkout
/// (`BTC/sats`, `Scruple/grains`, or `BCH/bch-sat`).
#[derive(Clone, Debug, PartialEq)]
pub struct MerchantPayment {
    pub pubkey: String,
    pub name: String,
    pub asset: PaymentAsset,
    pub lud16: String,
    pub amount_sats: u64,
    pub amount_grains: u64,
    pub amount_bch_sats: u64,
    pub shipping_sats: u64,
    pub shipping_option: Option<String>,
    pub shipping_cost_minor: Option<u64>,
    pub shipping_currency: Option<String>,
    pub policy_quote: Option<ShippingPolicyQuote>,
    pub cashu_mints: Vec<String>,
    pub cashu_p2pk: Option<String>,
    pub scruple_federations: Vec<(String, String)>,
    pub scruple_lock_pubkey: Option<String>,
    pub scruple_l1_address: Option<String>,
    pub bch_address: Option<String>,
    pub items: Vec<CartItem>,
    pub invoice: Option<String>,
    pub payment_hash: Option<String>,
    pub paid: bool,
    pub preimage: Option<String>,
    pub payment_medium: Option<String>,
}

/// Convert `CartItem` slice into pure `CartLaneItem`s for `partition_checkout_batches`.
pub fn cart_items_to_lane_items(items: &[CartItem]) -> Vec<CartLaneItem> {
    items
        .iter()
        .map(|item| {
            let lane = if item.product.format.is_digital() {
                FulfillmentLane::Digital
            } else if item.fulfillment_mode.as_deref() == Some("pickup")
                || item.event_market_coord.is_some()
            {
                FulfillmentLane::EventPickup {
                    market_coord: item.event_market_coord.clone().unwrap_or_default(),
                    occurrence_coord: item.event_occurrence_coord.clone().unwrap_or_default(),
                }
            } else {
                FulfillmentLane::Shipping
            };
            CartLaneItem {
                item_key: format!(
                    "{}:{}",
                    item.product.naddr,
                    item.event_occurrence_coord.as_deref().unwrap_or("")
                ),
                product_coord: item.product.coordinate.clone(),
                merchant_pubkey: item.product.pubkey.clone(),
                asset: CheckoutAssetKey::from_currency(&item.product.price.currency),
                lane,
                quantity: item.quantity,
                unit_amount_minor: item.product.price.to_sats().unwrap_or(0),
                currency: item.product.price.currency.clone(),
            }
        })
        .collect()
}

/// Resolve the actual `CartItem`s belonging to a selected `CheckoutBatch`.
pub fn items_for_checkout_batch(cart_items: &[CartItem], batch: &CheckoutBatch) -> Vec<CartItem> {
    cart_items
        .iter()
        .filter(|item| {
            let key = format!(
                "{}:{}",
                item.product.naddr,
                item.event_occurrence_coord.as_deref().unwrap_or("")
            );
            batch.items.iter().any(|b| b.item_key == key)
        })
        .cloned()
        .collect()
}

pub fn checkout_asset_to_payment_asset(key: CheckoutAssetKey) -> PaymentAsset {
    match key {
        CheckoutAssetKey::Btc => PaymentAsset::BtcSats,
        CheckoutAssetKey::Bch => PaymentAsset::BchSats,
        CheckoutAssetKey::Scruple => PaymentAsset::ScrupleGrains,
    }
}

/// Human-friendly label for a fulfillment lane batch pill.
pub fn batch_lane_label(batch: &CheckoutBatch) -> String {
    let lane_str = match &batch.primary_lane {
        FulfillmentLane::Digital => "Digital Delivery",
        FulfillmentLane::Shipping => "Shipping",
        FulfillmentLane::EventPickup { .. } => "Event Pickup",
    };
    let asset_str = match batch.asset {
        CheckoutAssetKey::Btc => "BTC",
        CheckoutAssetKey::Bch => "BCH",
        CheckoutAssetKey::Scruple => "XSL",
    };
    format!("{lane_str} · {asset_str}")
}

/// Build a frozen `ShippingPricingRates` snapshot from live `BTC_PRICES` & `BCH_PRICES`.
pub fn build_shipping_pricing_rates() -> ShippingPricingRates {
    let btc_map = BTC_PRICES.resolve().data().read().clone();
    let bch_map = BCH_PRICES.resolve().data().read().clone();
    let btc_usd = btc_map.get("USD").copied().filter(|&v| v > 0.0);
    let bch_usd = bch_map.get("USD").copied().filter(|&v| v > 0.0);

    let mut fiat_usd_rates = BTreeMap::new();
    fiat_usd_rates.insert("USD".to_string(), 1.0);
    if let Some(usd_per_btc) = btc_usd {
        for (code, fiat_per_btc) in &btc_map {
            if *fiat_per_btc > 0.0 && code != "USD" {
                fiat_usd_rates.insert(code.to_ascii_uppercase(), usd_per_btc / fiat_per_btc);
            }
        }
    }
    ShippingPricingRates {
        btc_usd,
        bch_usd,
        fiat_usd_rates,
    }
}

/// Quote a merchant's weight-banded `ShippingPolicyTable` for a buyer's items & destination.
pub fn quote_merchant_shipping_policy(
    policy: &ShippingPolicyTable,
    items: &[CartItem],
    destination: &ShippingDestination,
    rates: &ShippingPricingRates,
) -> Result<ShippingPolicyQuote, ShippingQuoteError> {
    let quote_items: Vec<ShippingQuoteItem> = items
        .iter()
        .map(|item| {
            let fulfillment = if item.product.format.is_digital() {
                QuoteItemFulfillment::Digital
            } else if item.fulfillment_mode.as_deref() == Some("pickup")
                || item.event_market_coord.is_some()
            {
                QuoteItemFulfillment::Pickup
            } else {
                QuoteItemFulfillment::Shipping
            };
            let digits = currency_fraction_digits(&item.product.price.currency);
            let scale = 10f64.powi(digits as i32);
            let unit_minor = (item.product.price.amount * scale).round().max(0.0) as u64;
            let subtotal_minor = unit_minor.saturating_mul(item.quantity as u64);
            ShippingQuoteItem {
                is_digital: item.product.format.is_digital(),
                fulfillment,
                quantity: item.quantity,
                weight_grams: item.product.weight_grams(),
                shipping_weight_allowance_grams: item
                    .product
                    .shipping_adjustments
                    .as_ref()
                    .and_then(|a| a.weight_allowance_grams),
                shipping_handling: item
                    .product
                    .shipping_adjustments
                    .as_ref()
                    .and_then(|a| a.handling.clone()),
                currency: item.product.price.currency.clone(),
                subtotal_minor,
            }
        })
        .collect();
    quote_shipping_policy(policy, &quote_items, destination, rates)
}

/// Compute intersected NIP-61 Cashu mints + P2PK readiness across EVERY merchant
/// in the current BTC checkout batch.
pub fn btc_checkout_cashu_target(payments: &[MerchantPayment]) -> (Vec<String>, Option<String>) {
    if payments.is_empty() {
        return (Vec::new(), None);
    }
    if payments
        .iter()
        .any(|m| m.cashu_p2pk.is_none() || m.cashu_mints.is_empty())
    {
        return (Vec::new(), None);
    }
    let mut common: Vec<String> = payments[0].cashu_mints.clone();
    for m in payments.iter().skip(1) {
        common.retain(|url| {
            let norm = url.trim().trim_end_matches('/');
            m.cashu_mints
                .iter()
                .any(|other| other.trim().trim_end_matches('/').eq_ignore_ascii_case(norm))
        });
    }
    if common.is_empty() {
        (Vec::new(), None)
    } else {
        (common, payments[0].cashu_p2pk.clone())
    }
}

/// One payment proof per merchant, keyed by merchant pubkey.
pub fn proofs_by_merchant(payments: &[MerchantPayment]) -> HashMap<String, String> {
    payments
        .iter()
        .filter_map(|p| {
            p.preimage
                .clone()
                .map(|preimage| (p.pubkey.clone(), preimage))
        })
        .collect()
}

/// One `(medium, proof)` pair per merchant for Scruple multi-merchant checkout.
pub fn scruple_proofs_by_merchant(payments: &[MerchantPayment]) -> HashMap<String, (String, String)> {
    payments
        .iter()
        .filter_map(|p| {
            let proof = p.preimage.clone()?;
            let medium = p.payment_medium.clone().unwrap_or_else(|| {
                if proof.starts_with("scashA") {
                    "scruple_ecash".to_string()
                } else {
                    "scruple_onchain".to_string()
                }
            });
            Some((p.pubkey.clone(), (medium, proof)))
        })
        .collect()
}

/// Persist a paid merchant receipt inside encrypted per-account `ShopDatabase`.
pub async fn persist_merchant_receipt_db(payment: &MerchantPayment) {
    let Some(preimage) = payment.preimage.as_ref().filter(|p| !p.is_empty()) else {
        return;
    };
    let (asset, amount_minor, default_medium) = match payment.asset {
        PaymentAsset::BtcSats => ("btc", payment.amount_sats, "lightning"),
        PaymentAsset::BchSats => ("bch", payment.amount_bch_sats, "bch_onchain"),
        PaymentAsset::ScrupleGrains => ("xsl", payment.amount_grains, "scruple"),
    };
    let receipt = PersistedShopReceipt {
        id: format!("{}:{}", payment.pubkey, preimage.chars().take(24).collect::<String>()),
        merchant_pubkey: payment.pubkey.clone(),
        merchant_name: payment.name.clone(),
        asset: asset.to_string(),
        amount_minor,
        proof_medium: payment
            .payment_medium
            .clone()
            .unwrap_or_else(|| default_medium.to_string()),
        proof: preimage.clone(),
        reference: payment
            .invoice
            .clone()
            .or_else(|| payment.bch_address.clone())
            .or_else(|| payment.scruple_l1_address.clone()),
        paid_at: crate::platform::timestamp::now_secs(),
    };
    if let Err(e) = shop_store::save_crash_receipt(&receipt).await {
        log::warn!("Failed to save encrypted crash receipt: {e}");
    }
}

/// Remove persisted crash receipts for completed merchant payments.
pub async fn clear_persisted_receipts_db(payments: &[MerchantPayment]) {
    for p in payments {
        if let Some(preimage) = p.preimage.as_ref().filter(|s| !s.is_empty()) {
            let id = format!(
                "{}:{}",
                p.pubkey,
                preimage.chars().take(24).collect::<String>()
            );
            let _ = shop_store::remove_crash_receipt(&id).await;
        }
    }
}

/// Group cart items deterministically by merchant for one specific `PaymentAsset`
/// and calculate exact integer subtotals (`sats`, `grains`, or `bch-sat`).
pub fn group_items_for_asset(
    items: &[CartItem],
    asset: PaymentAsset,
) -> Result<Vec<(String, Vec<CartItem>, u64)>, String> {
    let mut groups: BTreeMap<String, (Vec<CartItem>, u64)> = BTreeMap::new();
    for item in items {
        if item_payment_asset(item) != asset {
            continue;
        }
        let item_minor = match asset {
            PaymentAsset::BtcSats => calculate_item_total_sats(item)?,
            PaymentAsset::ScrupleGrains => calculate_item_total_grains(item)?,
            PaymentAsset::BchSats => calculate_item_total_bch_sats(item)?,
        };
        let entry = groups
            .entry(item.product.pubkey.clone())
            .or_insert_with(|| (Vec::new(), 0));
        entry.0.push(item.clone());
        entry.1 = entry.1.checked_add(item_minor).ok_or_else(|| {
            format!(
                "Merchant subtotal overflow for {}",
                format_npub_short(&item.product.pubkey)
            )
        })?;
    }
    let mut result = Vec::with_capacity(groups.len());
    for (pk, (merchant_items, total)) in groups {
        if total == 0 {
            return Err(format!(
                "Invalid zero total for merchant {}",
                format_npub_short(&pk)
            ));
        }
        result.push((pk, merchant_items, total));
    }
    Ok(result)
}

/// Group fiat-priced cart items by merchant and quote them in BCH satoshis using `BCH_PRICES`.
pub fn group_fiat_items_for_bch(
    items: &[CartItem],
) -> Result<Vec<(String, Vec<CartItem>, u64)>, String> {
    let mut groups: BTreeMap<String, (Vec<CartItem>, u64)> = BTreeMap::new();
    for item in items {
        if item_payment_asset(item) != PaymentAsset::BtcSats {
            continue;
        }
        let item_bch = calculate_fiat_item_total_bch_sats(item)?;
        let entry = groups
            .entry(item.product.pubkey.clone())
            .or_insert_with(|| (Vec::new(), 0));
        entry.0.push(item.clone());
        entry.1 = entry.1.checked_add(item_bch).ok_or_else(|| {
            format!(
                "Merchant BCH quote overflow for {}",
                format_npub_short(&item.product.pubkey)
            )
        })?;
    }
    let mut result = Vec::with_capacity(groups.len());
    for (pk, (merchant_items, total)) in groups {
        if total == 0 {
            return Err(format!(
                "Invalid zero BCH quote for merchant {}",
                format_npub_short(&pk)
            ));
        }
        result.push((pk, merchant_items, total));
    }
    Ok(result)
}

/// Validate a merchant's BOLT11 invoice against the exact sat amount approved by the buyer.
pub fn check_merchant_invoice(invoice: &str, amount_sats: u64) -> Result<String, String> {
    let parsed = crate::utils::bolt11::validate_invoice(
        invoice,
        crate::utils::bolt11::InvoiceExpectation::for_sats(amount_sats)?,
    )?;
    Ok(parsed.payment_hash().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nip99::{
        Product, ProductFormat, ProductPrice, ProductType, ProductVisibility, ShippingOption,
        ShippingService,
    };
    use nostrblue_protocol::nip99_commerce::partition_checkout_batches;

    fn sample_product(pubkey: &str, d_tag: &str, amount: f64, currency: &str) -> Product {
        let coord = format!("30402:{pubkey}:{d_tag}");
        Product {
            event_id: format!("ev-{d_tag}"),
            pubkey: pubkey.to_string(),
            d_tag: d_tag.to_string(),
            naddr: coord.clone(),
            coordinate: coord,
            title: format!("Product {d_tag}"),
            price: ProductPrice {
                amount,
                currency: currency.to_string(),
                frequency: None,
            },
            stock: Some(10),
            visibility: ProductVisibility::OnSale,
            product_type: ProductType::Simple,
            format: ProductFormat::Physical,
            ..Default::default()
        }
    }

    #[test]
    fn group_items_by_merchant_handles_three_plus_merchants_and_btc_and_shipping() {
        let shipping_naddr = "30406:merchant-b:express-test".to_string();
        let shipping = ShippingOption {
            event_id: "ev-ship".to_string(),
            pubkey: "merchant-b".to_string(),
            d_tag: "express-test".to_string(),
            naddr: shipping_naddr.clone(),
            coordinate: shipping_naddr.clone(),
            title: "Express".to_string(),
            base_price: 2_500.0,
            currency: "sats".to_string(),
            countries: vec!["US".to_string()],
            service: ShippingService::Express,
            ..Default::default()
        };
        crate::stores::shop_store::cache_shipping(shipping);

        let items = vec![
            CartItem {
                product: sample_product("merchant-a", "item1", 10_000.0, "sats"),
                quantity: 2,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product("merchant-b", "item2", 0.001, "BTC"),
                quantity: 1,
                selected_shipping: Some(shipping_naddr),
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product("merchant-c", "item3", 5_000.0, "sat"),
                quantity: 3,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
        ];

        let grouped = group_items_for_asset(&items, PaymentAsset::BtcSats)
            .expect("all three merchants should price cleanly");
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped[0].0, "merchant-a");
        assert_eq!(grouped[0].2, 20_000);
        assert_eq!(grouped[1].0, "merchant-b");
        assert_eq!(grouped[1].2, 102_500);
        assert_eq!(grouped[2].0, "merchant-c");
        assert_eq!(grouped[2].2, 15_000);
    }

    #[test]
    fn group_items_by_merchant_fails_closed_on_unconvertible_or_zero_price() {
        let zero_item = vec![CartItem {
            product: sample_product("merchant-zero", "free", 0.0, "sats"),
            quantity: 1,
            selected_shipping: None,
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        }];
        assert!(group_items_for_asset(&zero_item, PaymentAsset::BtcSats).is_err());

        let missing_shipping = vec![CartItem {
            product: sample_product("merchant-ship", "p1", 1_000.0, "sats"),
            quantity: 1,
            selected_shipping: Some("30406:merchant-ship:unloaded-shipping".to_string()),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        }];
        assert!(group_items_for_asset(&missing_shipping, PaymentAsset::BtcSats).is_err());
    }

    #[test]
    fn group_items_for_asset_partitions_btc_bch_and_scruple() {
        let mixed = vec![
            CartItem {
                product: sample_product("merchant-a", "btc-item", 10_000.0, "sats"),
                quantity: 1,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product("merchant-a", "xsl-item", 1.5, "XSL"),
                quantity: 2,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product("merchant-a", "bch-item", 0.05, "BCH"),
                quantity: 3,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
        ];
        let btc = group_items_for_asset(&mixed, PaymentAsset::BtcSats).expect("btc group");
        let xsl = group_items_for_asset(&mixed, PaymentAsset::ScrupleGrains).expect("xsl group");
        let bch = group_items_for_asset(&mixed, PaymentAsset::BchSats).expect("bch group");
        assert_eq!(btc[0].2, 10_000);
        assert_eq!(xsl[0].2, 300_000_000);
        assert_eq!(bch[0].2, 15_000_000);
    }

    #[test]
    fn cart_lane_partitioning_separates_pickup_and_shipping() {
        let m = "a".repeat(64);
        let items = vec![
            CartItem {
                product: sample_product(&m, "tee", 25_000.0, "sats"),
                quantity: 1,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product(&m, "coffee", 5_000.0, "sats"),
                quantity: 1,
                selected_shipping: None,
                event_market_coord: Some(format!("30409:{m}:fest")),
                event_occurrence_coord: Some(format!("31923:{m}:day1")),
                fulfillment_mode: Some("pickup".into()),
            },
        ];
        let batches = partition_checkout_batches(&cart_items_to_lane_items(&items));
        assert_eq!(batches.len(), 2);
    }

    #[test]
    fn proofs_by_merchant_isolates_per_merchant_preimages() {
        let payments = vec![
            MerchantPayment {
                pubkey: "pk-a".to_string(),
                name: "Alice".to_string(),
                asset: PaymentAsset::BtcSats,
                lud16: "alice@example.com".to_string(),
                amount_sats: 1000,
                amount_grains: 0,
                amount_bch_sats: 0,
                shipping_sats: 0,
                shipping_option: None,
                shipping_cost_minor: None,
                shipping_currency: None,
                policy_quote: None,
                cashu_mints: Vec::new(),
                cashu_p2pk: None,
                scruple_federations: Vec::new(),
                scruple_lock_pubkey: None,
                scruple_l1_address: None,
                bch_address: None,
                items: Vec::new(),
                invoice: None,
                payment_hash: None,
                paid: true,
                preimage: Some("preimage-a".to_string()),
                payment_medium: Some("lightning".to_string()),
            },
            MerchantPayment {
                pubkey: "pk-b".to_string(),
                name: "Bob".to_string(),
                asset: PaymentAsset::BtcSats,
                lud16: "bob@example.com".to_string(),
                amount_sats: 2000,
                amount_grains: 0,
                amount_bch_sats: 0,
                shipping_sats: 0,
                shipping_option: None,
                shipping_cost_minor: None,
                shipping_currency: None,
                policy_quote: None,
                cashu_mints: Vec::new(),
                cashu_p2pk: None,
                scruple_federations: Vec::new(),
                scruple_lock_pubkey: None,
                scruple_l1_address: None,
                bch_address: None,
                items: Vec::new(),
                invoice: None,
                payment_hash: None,
                paid: true,
                preimage: Some("preimage-b".to_string()),
                payment_medium: Some("lightning".to_string()),
            },
        ];
        let map = proofs_by_merchant(&payments);
        assert_eq!(map.get("pk-a").map(String::as_str), Some("preimage-a"));
        assert_eq!(map.get("pk-b").map(String::as_str), Some("preimage-b"));
    }
}
