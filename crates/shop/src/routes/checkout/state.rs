//! Checkout state, `CheckoutFormState` store, multi-asset batch grouping,
//! scoped weight-banded & flat shipping resolution, multi-merchant rail intersection,
//! batch fingerprinting, and encrypted `ShopDatabase` receipt persistence.

use crate::services::btc_price::{BCH_PRICES, BTC_PRICES, RateTableStoreExt};
use crate::services::payments::asset::PaymentAsset;
use crate::stores::shop_database::PersistedShopReceipt;
use crate::stores::shop_store::{
    self, calculate_fiat_item_total_bch_sats, calculate_item_total_bch_sats,
    calculate_item_total_grains, calculate_item_total_sats, calculate_merchant_flat_shipping_minor,
    canonicalize_shipping_coord, item_payment_asset, MerchantCheckoutAuthority,
};
use crate::utils::format::format_npub_short;
use crate::utils::nip99::{CartItem, ShippingOption, ShippingService};
use dioxus::prelude::*;
use nostrblue_protocol::nip99_commerce::{
    currency_fraction_digits, normalize_coordinate, quote_shipping_policy, CartLaneItem,
    CheckoutAssetKey, CheckoutBatch, EventOrderTagsInput, FulfillmentLane, QuoteItemFulfillment,
    ShippingDestination, ShippingPolicyQuote, ShippingPolicyTable, ShippingPricingRates,
    ShippingQuoteError, ShippingQuoteItem,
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
/// (`BTC/sats`, `Scruple/grains`, or `BCH/bch-sat`), including Event Market
/// organizer fee settlement & verified v2 evidence (`P1-26`, `P1-161`, `P1-163`, `P1-166`).
#[derive(Clone, Debug, PartialEq)]
pub struct MerchantPayment {
    pub pubkey: String,
    pub name: String,
    pub asset: PaymentAsset,
    pub lud16: String,
    pub lud06: Option<String>,
    /// Best validated Lightning target (`lud16` or `lud06` or NIP-A3 `lightning`).
    pub lightning_target: String,
    pub amount_sats: u64,
    pub amount_grains: u64,
    pub amount_bch_sats: u64,
    /// Shipping fee in the active settlement asset's minor units (`sats` / `bch-sat` / `grains`).
    pub shipping_sats: u64,
    /// Canonical `30406:<lower_pk>:<exact_d>` shipping coordinate (`P1-116`).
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
    /// Real settlement reference (BOLT11 invoice, Cashu mint URL, Scruple fed/L1 addr, BCH addr).
    pub payment_reference: Option<String>,
    /// Event Market organizer fee & verified v2 evidence (`P1-161`, `P1-163`, `P1-165`).
    pub organizer_pubkey: Option<String>,
    pub organizer_fee_sats: u64,
    pub organizer_fee_lightning_address: Option<String>,
    pub organizer_fee_paid: bool,
    pub organizer_fee_proof: Option<String>,
    pub organizer_fee_invoice: Option<String>,
    pub organizer_fee_payment_hash: Option<String>,
    pub event_order_tags: Option<EventOrderTagsInput>,
    /// True once this merchant's encrypted Kind-16/17 order has been delivered and persisted
    /// locally, preventing duplicate sends or regenerated pickup secrets on partial retries.
    pub order_submitted: bool,
}

/// Human-friendly error description for a weight-banded `ShippingQuoteError`.
pub fn quote_error_label(err: ShippingQuoteError) -> &'static str {
    match err {
        ShippingQuoteError::UnsupportedDestination => {
            "This seller's shipping policy does not currently ship to the entered destination."
        }
        ShippingQuoteError::MissingWeight => {
            "An item in this cart is missing a product weight required for table-rate quoting."
        }
        ShippingQuoteError::Overweight => {
            "Combined package weight exceeds this seller's maximum shipping weight tier."
        }
        ShippingQuoteError::CurrencyMismatch => {
            "Item currency does not match the seller's v1 shipping table currency."
        }
        ShippingQuoteError::RateRequired => {
            "Live FX exchange rate unavailable to convert shipping quote."
        }
        ShippingQuoteError::InvalidItems | ShippingQuoteError::InvalidPolicy => {
            "Shipping policy configuration could not be quoted cleanly."
        }
        ShippingQuoteError::NotRequired => "No physical shipping required.",
    }
}

/// True when `item` requires physical shipping (not digital and not Event Market pickup).
pub fn is_shipped_physical_item(item: &CartItem) -> bool {
    !item.product.format.is_digital()
        && item.fulfillment_mode.as_deref() != Some("pickup")
        && item.event_market_coord.is_none()
}

fn norm_coord(raw: &str) -> String {
    normalize_coordinate(raw).unwrap_or_else(|| raw.trim().to_ascii_lowercase())
}

/// Return all canonical `30406:<lower_pk>:<exact_d>` coordinates explicitly authorized by
/// `item` directly (`shipping_option` `30406:` tags) OR inherited via `30405:` collection
/// `shipping_option` references (`P1-23`, `P1-117`, `P1-143`).
pub fn item_authorized_shipping_coords(
    item: &CartItem,
    collection_shipping_map: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let mut coords: Vec<String> = Vec::new();
    for r in item.product.direct_shipping_option_refs() {
        if let Some(canon) = canonicalize_shipping_coord(&r.coordinate)
            && !coords.contains(&canon)
        {
            coords.push(canon);
        }
    }
    for raw in &item.product.shipping_options {
        if let Some(canon) = canonicalize_shipping_coord(raw)
            && !coords.contains(&canon)
        {
            coords.push(canon);
        }
    }
    for col_ref in item.product.shipping_collection_refs() {
        let col_key = norm_coord(&col_ref.coordinate);
        if let Some(inherited) = collection_shipping_map.get(&col_key) {
            for raw_opt in inherited {
                if let Some(canon) = canonicalize_shipping_coord(raw_opt)
                    && !coords.contains(&canon)
                {
                    coords.push(canon);
                }
            }
        }
    }
    coords
}

/// True if a flat Kind-30406 `ShippingOption` ships to `dest` (country + optional region/subdivision).
/// Kind-30406 `service == "pickup"` options are always eligible without a destination street/country (`CM-PROD-14`).
pub fn flat_option_matches_destination(opt: &ShippingOption, dest: &ShippingDestination) -> bool {
    if opt.service == ShippingService::Pickup {
        return true;
    }
    let country = dest.country.trim().to_ascii_uppercase();
    let country_ok = if opt.countries.is_empty()
        || opt.countries.iter().any(|c| {
            let t = c.trim();
            t.eq_ignore_ascii_case("WORLDWIDE")
                || t.eq_ignore_ascii_case("GLOBAL")
                || t.eq_ignore_ascii_case("ALL")
                || t == "*"
        }) {
        true
    } else if country.len() != 2 {
        false
    } else {
        opt.countries
            .iter()
            .any(|c| c.trim().eq_ignore_ascii_case(&country))
    };
    if !country_ok {
        return false;
    }

    if opt.regions.is_empty() {
        return true;
    }
    if opt.regions.iter().any(|r| {
        let t = r.trim();
        t.eq_ignore_ascii_case("WORLDWIDE")
            || t.eq_ignore_ascii_case("GLOBAL")
            || t.eq_ignore_ascii_case("ALL")
            || t == "*"
    }) {
        return true;
    }
    let subdiv = dest
        .subdivision
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    opt.regions.iter().any(|r| {
        let t = r.trim();
        (!country.is_empty() && t.eq_ignore_ascii_case(&country))
            || subdiv.is_some_and(|sub| t.eq_ignore_ascii_case(sub))
    })
}

/// Return all live weight-banded Kind-30406 policies strictly authorized by EVERY
/// physical shipped item for this merchant (`P1-143`, `P1-117`).
///
/// A weight-banded policy NEVER cascades unconditionally to unrelated items that do
/// not reference it directly or via a `30405:` collection!
pub fn eligible_policies_for_merchant(
    shipped_items: &[&CartItem],
    auth: &MerchantCheckoutAuthority,
) -> Vec<ShippingOption> {
    if shipped_items.is_empty() || auth.shipping_policies.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for policy in &auth.shipping_policies {
        if !policy.is_policy_table() {
            continue;
        }
        let Some(policy_coord) = canonicalize_shipping_coord(&policy.coordinate) else {
            continue;
        };
        let all_items_reference_policy = shipped_items.iter().all(|item| {
            item_authorized_shipping_coords(item, &auth.collection_shipping_map)
                .iter()
                .any(|c| c == &policy_coord)
        });
        if all_items_reference_policy
            && !out
                .iter()
                .any(|existing: &ShippingOption| canonicalize_shipping_coord(&existing.coordinate).as_deref() == Some(policy_coord.as_str()))
        {
            out.push(policy.clone());
        }
    }
    out
}

/// Return all live flat Kind-30406 shipping options that match `dest` AND are authorized
/// for EVERY physical shipped item for this merchant (`P1-23`, `P1-117`).
pub fn eligible_flat_shipping_options_for_merchant(
    shipped_items: &[&CartItem],
    auth: &MerchantCheckoutAuthority,
    dest: &ShippingDestination,
) -> Vec<ShippingOption> {
    if shipped_items.is_empty() || auth.flat_shipping_options.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for opt in &auth.flat_shipping_options {
        if opt.is_policy_table() || !flat_option_matches_destination(opt, dest) {
            continue;
        }
        let Some(opt_coord) = canonicalize_shipping_coord(&opt.coordinate) else {
            continue;
        };
        let authorized_for_all = shipped_items.iter().all(|item| {
            let item_auth = item_authorized_shipping_coords(item, &auth.collection_shipping_map);
            if item_auth.is_empty() {
                // Item placed no explicit shipping_option restriction: permit merchant's own flat zones.
                opt.pubkey.eq_ignore_ascii_case(&auth.merchant_pubkey)
            } else {
                item_auth.iter().any(|c| c == &opt_coord)
            }
        });
        if authorized_for_all
            && !out.iter().any(|existing: &ShippingOption| {
                canonicalize_shipping_coord(&existing.coordinate).as_deref()
                    == Some(opt_coord.as_str())
            })
        {
            out.push(opt.clone());
        }
    }
    out
}

/// Convert a `ShippingPolicyQuote` into the active `PaymentAsset`'s minor units.
/// Fails closed (`Err`) on missing FX or incompatible currency — NEVER falls back to `0` (`P1-23`).
pub fn policy_quote_to_asset_minor(
    pq: &ShippingPolicyQuote,
    asset: PaymentAsset,
) -> Result<u64, String> {
    if pq.amount_minor == 0 {
        return Ok(0);
    }
    match asset {
        PaymentAsset::BtcSats => pq.amount_sats.ok_or_else(|| {
            format!(
                "Live BTC/{} exchange rate unavailable to convert weight-banded shipping quote.",
                pq.currency
            )
        }),
        PaymentAsset::BchSats => {
            if pq.currency.eq_ignore_ascii_case("BCH-SAT")
                || pq.currency.eq_ignore_ascii_case("BCH_SAT")
                || pq.currency.eq_ignore_ascii_case("BCH")
            {
                Ok(pq.amount_minor)
            } else {
                let digits = currency_fraction_digits(&pq.currency);
                let major = (pq.amount_minor as f64) / 10_f64.powi(digits as i32);
                crate::services::btc_price::fiat_to_bch_sats(major, &pq.currency).ok_or_else(|| {
                    format!(
                        "Live BCH/{} exchange rate unavailable to convert weight-banded shipping quote.",
                        pq.currency
                    )
                })
            }
        }
        PaymentAsset::ScrupleGrains => {
            if pq.currency.eq_ignore_ascii_case("GRAINS") || pq.currency.eq_ignore_ascii_case("XSL")
            {
                Ok(pq.amount_minor)
            } else {
                Err(format!(
                    "Weight-banded shipping currency '{}' cannot be converted to Scruple grains.",
                    pq.currency
                ))
            }
        }
    }
}

/// Exclusive per-merchant shipping resolution outcome (`P1-23`, `P1-116`, `P1-117`, `P1-143`).
/// Guarantees at most ONE shipping method (weight-banded policy XOR flat option) per merchant
/// and fails closed on missing quotes, FX errors, malformed metadata, or unsupported destinations.
#[derive(Clone, Debug, PartialEq)]
pub enum MerchantShippingQuote {
    /// No physical shipping required (digital or Event Market pickup).
    NotRequired,
    /// Exactly ONE scoped weight-banded Kind-30406 policy quote.
    Policy {
        policy_coord: String,
        policy_title: String,
        quote: ShippingPolicyQuote,
        shipping_minor_in_asset: u64,
    },
    /// Exactly ONE flat Kind-30406 option + per-item `extra_cost * qty` surcharges.
    Flat {
        option_coord: String,
        option_title: String,
        base_minor_in_asset: u64,
        extra_minor_in_asset: u64,
        total_minor_in_asset: u64,
        currency: String,
        /// `true` when the selected Kind-30406 option has `service == "pickup"`
        /// (no street shipping address required — `CM-PROD-14`).
        is_pickup: bool,
    },
    /// Buyer must explicitly select a shipping method before proceeding.
    SelectionRequired { reason: String },
    /// Merchant has no shipping options/policies configured and items specify no shipping constraint.
    IncludedOrArranged,
    /// Blocking shipping failure (destination unsupported, quote error, FX error, malformed metadata).
    Blocked { reason: String },
}

impl MerchantShippingQuote {
    /// Returns `false` when fulfillment does not require a street shipping address
    /// (`NotRequired` for digital/Event-Market pickup, or a Kind-30406 `service == "pickup"`
    /// flat option — `CM-PROD-14`).
    pub fn requires_street_address(&self) -> bool {
        !matches!(self, Self::NotRequired | Self::Flat { is_pickup: true, .. })
    }
}

/// Resolve the single authoritative shipping method and exact fee for ONE merchant's items.
///
/// Enforces:
/// - Never double-charges flat shipping per item (`P1-23`).
/// - Never stacks flat shipping + weight-banded policy for the same merchant (`P1-23`).
/// - Never swallows policy quote errors or FX conversion failures to `0` (`P1-23`).
/// - Scopes weight-banded policies strictly to items referencing them (`P1-143`).
/// - Resolves `30405:` collection shipping inheritance and `extra_cost` surcharges (`P1-117`).
/// - Emits strictly canonical `30406:<lower_pk>:<exact_d>` coordinates (`P1-116`).
pub fn resolve_merchant_shipping(
    items: &[CartItem],
    auth: Option<&MerchantCheckoutAuthority>,
    dest: &ShippingDestination,
    rates: &ShippingPricingRates,
    asset: PaymentAsset,
) -> MerchantShippingQuote {
    let shipped_items: Vec<&CartItem> = items
        .iter()
        .filter(|i| is_shipped_physical_item(i))
        .collect();
    if shipped_items.is_empty() {
        return MerchantShippingQuote::NotRequired;
    }

    for item in &shipped_items {
        if item.product.has_malformed_shipping_metadata() {
            return MerchantShippingQuote::Blocked {
                reason: format!(
                    "\"{}\" has malformed shipping metadata and cannot be quoted.",
                    item.product.title
                ),
            };
        }
    }

    if dest.country.trim().len() != 2 {
        if let Some(auth) = auth {
            let eligible_pickups: Vec<ShippingOption> =
                eligible_flat_shipping_options_for_merchant(&shipped_items, auth, dest)
                    .into_iter()
                    .filter(|o| o.service == ShippingService::Pickup)
                    .collect();
            let selected_coords: Vec<Option<String>> = shipped_items
                .iter()
                .map(|i| {
                    i.selected_shipping
                        .as_deref()
                        .and_then(canonicalize_shipping_coord)
                })
                .collect();
            let selected_coord: Option<String> = match selected_coords.first().cloned().flatten() {
                Some(first)
                    if selected_coords
                        .iter()
                        .all(|c| c.as_deref() == Some(first.as_str())) =>
                {
                    Some(first)
                }
                _ => None,
            };
            if let Some(ref sel) = selected_coord
                && let Some(pickup_opt) = eligible_pickups.iter().find(|o| {
                    canonicalize_shipping_coord(&o.coordinate).as_deref() == Some(sel.as_str())
                })
            {
                return quote_single_flat(
                    sel,
                    pickup_opt,
                    &shipped_items,
                    asset,
                    &auth.collection_shipping_map,
                );
            }
            if !eligible_pickups.is_empty() {
                return MerchantShippingQuote::SelectionRequired {
                    reason: "Select a local pickup option or enter your 2-letter destination country for delivery."
                        .to_string(),
                };
            }
        }
        return MerchantShippingQuote::SelectionRequired {
            reason: "Enter your 2-letter destination country to calculate shipping.".to_string(),
        };
    }

    let Some(auth) = auth else {
        return MerchantShippingQuote::Blocked {
            reason: "Live merchant shipping options have not been verified yet.".to_string(),
        };
    };

    let eligible_policies = eligible_policies_for_merchant(&shipped_items, auth);
    let eligible_flats = eligible_flat_shipping_options_for_merchant(&shipped_items, auth, dest);

    let any_item_has_explicit_shipping = shipped_items.iter().any(|item| {
        !item_authorized_shipping_coords(item, &auth.collection_shipping_map).is_empty()
            || !item.product.shipping_options.is_empty()
            || !item.product.shipping_option_refs.is_empty()
    });

    if eligible_policies.is_empty() && eligible_flats.is_empty() {
        if any_item_has_explicit_shipping {
            return MerchantShippingQuote::Blocked {
                reason: "No shared shipping option or weight policy covers all items from this merchant for your destination.".to_string(),
            };
        }
        if !auth.flat_shipping_options.is_empty() {
            return MerchantShippingQuote::Blocked {
                reason: "This merchant does not ship to the entered destination country/region."
                    .to_string(),
            };
        }
        return MerchantShippingQuote::IncludedOrArranged;
    }

    // Read consistent canonical `30406:` selection across ALL shipped items for this merchant.
    let selected_coords: Vec<Option<String>> = shipped_items
        .iter()
        .map(|i| {
            i.selected_shipping
                .as_deref()
                .and_then(canonicalize_shipping_coord)
        })
        .collect();
    let selected_coord: Option<String> = match selected_coords.first().cloned().flatten() {
        Some(first) if selected_coords.iter().all(|c| c.as_deref() == Some(first.as_str())) => {
            Some(first)
        }
        _ => None,
    };

    let owned_shipped: Vec<CartItem> = shipped_items.iter().map(|i| (*i).clone()).collect();

    // Case 1: Selected coordinate matches an eligible weight-banded policy.
    if let Some(ref sel) = selected_coord
        && let Some(policy_opt) = eligible_policies
            .iter()
            .find(|p| canonicalize_shipping_coord(&p.coordinate).as_deref() == Some(sel.as_str()))
        && let Some(ref table) = policy_opt.policy_table
    {
        return quote_single_policy(sel, &policy_opt.title, table, &owned_shipped, dest, rates, asset);
    }

    // Case 2: Selected coordinate matches an eligible flat Kind-30406 option.
    if let Some(ref sel) = selected_coord
        && let Some(flat_opt) = eligible_flats
            .iter()
            .find(|o| canonicalize_shipping_coord(&o.coordinate).as_deref() == Some(sel.as_str()))
    {
        return quote_single_flat(
            sel,
            flat_opt,
            &shipped_items,
            asset,
            &auth.collection_shipping_map,
        );
    }

    // Case 3: No explicit selection yet.
    // If there is exactly ONE scoped weight-banded policy and ZERO flat options, quote it directly.
    if eligible_policies.len() == 1
        && eligible_flats.is_empty()
        && let Some(ref table) = eligible_policies[0].policy_table
        && let Some(policy_coord) = canonicalize_shipping_coord(&eligible_policies[0].coordinate)
    {
        return quote_single_policy(
            &policy_coord,
            &eligible_policies[0].title,
            table,
            &owned_shipped,
            dest,
            rates,
            asset,
        );
    }

    // Otherwise require explicit buyer selection (`P1-23`).
    MerchantShippingQuote::SelectionRequired {
        reason: "Select a shipping option for this merchant before continuing.".to_string(),
    }
}

fn quote_single_policy(
    policy_coord: &str,
    policy_title: &str,
    table: &ShippingPolicyTable,
    owned_shipped: &[CartItem],
    dest: &ShippingDestination,
    rates: &ShippingPricingRates,
    asset: PaymentAsset,
) -> MerchantShippingQuote {
    match quote_merchant_shipping_policy(table, owned_shipped, dest, rates) {
        Ok(quote) => match policy_quote_to_asset_minor(&quote, asset) {
            Ok(shipping_minor_in_asset) => MerchantShippingQuote::Policy {
                policy_coord: policy_coord.to_string(),
                policy_title: policy_title.to_string(),
                quote,
                shipping_minor_in_asset,
            },
            Err(reason) => MerchantShippingQuote::Blocked { reason },
        },
        Err(ShippingQuoteError::NotRequired) => MerchantShippingQuote::NotRequired,
        Err(err) => MerchantShippingQuote::Blocked {
            reason: quote_error_label(err).to_string(),
        },
    }
}

fn quote_single_flat(
    option_coord: &str,
    flat_opt: &ShippingOption,
    shipped_items: &[&CartItem],
    asset: PaymentAsset,
    collection_shipping_map: &HashMap<String, Vec<String>>,
) -> MerchantShippingQuote {
    match calculate_merchant_flat_shipping_minor(
        flat_opt,
        shipped_items,
        asset,
        collection_shipping_map,
    ) {
        Ok((base_minor_in_asset, extra_minor_in_asset)) => {
            match base_minor_in_asset.checked_add(extra_minor_in_asset) {
                Some(total_minor_in_asset) => MerchantShippingQuote::Flat {
                    option_coord: option_coord.to_string(),
                    option_title: flat_opt.title.clone(),
                    base_minor_in_asset,
                    extra_minor_in_asset,
                    total_minor_in_asset,
                    currency: match asset {
                        PaymentAsset::BtcSats => "SATS".to_string(),
                        PaymentAsset::BchSats => "BCH-SAT".to_string(),
                        PaymentAsset::ScrupleGrains => "GRAINS".to_string(),
                    },
                    is_pickup: flat_opt.service == ShippingService::Pickup,
                },
                None => MerchantShippingQuote::Blocked {
                    reason: "Shipping total overflow.".to_string(),
                },
            }
        }
        Err(reason) => MerchantShippingQuote::Blocked { reason },
    }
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

/// Compute intersected Scruple federations `(federation_id, gateway_url)` + SQIsign
/// readiness across EVERY merchant in the current Scruple checkout batch (`P1-26`).
pub fn scruple_checkout_ecash_target(
    payments: &[MerchantPayment],
) -> (Vec<(String, String)>, Option<String>) {
    if payments.is_empty() {
        return (Vec::new(), None);
    }
    if payments
        .iter()
        .any(|m| m.scruple_lock_pubkey.is_none() || m.scruple_federations.is_empty())
    {
        return (Vec::new(), None);
    }
    let mut common: Vec<(String, String)> = payments[0].scruple_federations.clone();
    for m in payments.iter().skip(1) {
        common.retain(|(fed_id, _)| {
            let norm = fed_id.trim();
            m.scruple_federations
                .iter()
                .any(|(other_id, _)| other_id.trim().eq_ignore_ascii_case(norm))
        });
    }
    if common.is_empty() {
        (Vec::new(), None)
    } else {
        (common, payments[0].scruple_lock_pubkey.clone())
    }
}

/// Deterministic SHA-256 fingerprint for a checkout batch, used to key the durable
/// per-order claim lock and pre-allocated deterministic `order_id` (`P1-26`).
pub fn checkout_batch_fingerprint(
    asset: PaymentAsset,
    payments: &[MerchantPayment],
    shipping_address: Option<&str>,
) -> String {
    use bitcoin_hashes::sha256::Hash as Sha256;
    let mut payload = format!("asset={asset:?}|addr={}|", shipping_address.unwrap_or(""));
    for p in payments {
        payload.push_str(&format!(
            "m={}:{}:{}:{}:{}:{}:{};",
            p.pubkey.to_ascii_lowercase(),
            p.amount_sats,
            p.amount_bch_sats,
            p.amount_grains,
            p.organizer_fee_sats,
            p.shipping_option.as_deref().unwrap_or(""),
            p.shipping_cost_minor.unwrap_or(0),
        ));
        for item in &p.items {
            payload.push_str(&format!(
                "i={}x{}@{}:{};",
                item.product.coordinate,
                item.quantity,
                item.product.price.amount.to_bits(),
                item.product.price.currency,
            ));
        }
    }
    Sha256::hash(payload.as_bytes()).to_string()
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
        id: format!(
            "{}:{}",
            payment.pubkey,
            preimage.chars().take(24).collect::<String>()
        ),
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
            .payment_reference
            .clone()
            .or_else(|| payment.invoice.clone())
            .or_else(|| payment.bch_address.clone())
            .or_else(|| payment.scruple_l1_address.clone()),
        paid_at: crate::platform::timestamp::now_secs(),
    };
    if let Err(e) = shop_store::save_crash_receipt(&receipt).await {
        log::warn!("Failed to save encrypted crash receipt: {e}");
    }
}

/// Persist a paid Event Market organizer fee receipt inside encrypted `ShopDatabase` (`P1-161`).
pub async fn persist_organizer_fee_receipt_db(payment: &MerchantPayment) {
    let Some(proof) = payment
        .organizer_fee_proof
        .as_ref()
        .filter(|p| !p.is_empty())
    else {
        return;
    };
    let receipt = PersistedShopReceipt {
        id: format!(
            "orgfee:{}:{}",
            payment.pubkey,
            proof.chars().take(24).collect::<String>()
        ),
        merchant_pubkey: payment
            .organizer_pubkey
            .clone()
            .unwrap_or_else(|| payment.pubkey.clone()),
        merchant_name: format!("{} (Event Fee)", payment.name),
        asset: "btc".to_string(),
        amount_minor: payment.organizer_fee_sats,
        proof_medium: "lightning".to_string(),
        proof: proof.clone(),
        reference: payment
            .organizer_fee_invoice
            .clone()
            .or_else(|| payment.organizer_fee_lightning_address.clone()),
        paid_at: crate::platform::timestamp::now_secs(),
    };
    if let Err(e) = shop_store::save_crash_receipt(&receipt).await {
        log::warn!("Failed to save organizer fee crash receipt: {e}");
    }
}

/// Remove persisted crash receipts for completed merchant & organizer fee payments.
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
        if let Some(org_proof) = p.organizer_fee_proof.as_ref().filter(|s| !s.is_empty()) {
            let id = format!(
                "orgfee:{}:{}",
                p.pubkey,
                org_proof.chars().take(24).collect::<String>()
            );
            let _ = shop_store::remove_crash_receipt(&id).await;
        }
    }
}

/// Group cart items deterministically by merchant for one specific `PaymentAsset`
/// and calculate exact product-only integer subtotals (`sats`, `grains`, or `bch-sat`).
/// Shipping is layered strictly ONCE at the merchant level via `resolve_merchant_shipping` (`P1-23`).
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

/// Group fiat-priced cart items by merchant and quote their product-only subtotals
/// in BCH satoshis using `BCH_PRICES`. Shipping is layered strictly ONCE at the merchant level (`P1-23`).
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

/// Validate a BOLT11 invoice against the exact satoshi amount approved by the buyer.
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
    use nostrblue_protocol::nip99_commerce::{
        partition_checkout_batches, ProductShippingOptionRef, ShippingDestinationRule,
        ShippingWeightBand, ShippingZoneTable,
    };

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

    fn sample_policy(pubkey: &str, d_tag: &str, currency: &str) -> ShippingOption {
        let coord = format!("30406:{pubkey}:{d_tag}");
        ShippingOption {
            event_id: format!("ev-{d_tag}"),
            pubkey: pubkey.to_string(),
            d_tag: d_tag.to_string(),
            naddr: coord.clone(),
            coordinate: coord,
            title: "Weight Policy".to_string(),
            base_price: 0.0,
            currency: currency.to_string(),
            policy_table: Some(ShippingPolicyTable {
                version: 2,
                title: Some("Weight Policy".to_string()),
                currency: currency.to_string(),
                origin_country: "US".to_string(),
                weight_allowance_grams: 0,
                handling_minor: 0,
                domestic: Some(ShippingZoneTable {
                    free_shipping_threshold_minor: None,
                    rules: vec![ShippingDestinationRule {
                        country: "US".to_string(),
                        subdivision: None,
                        postal_prefix: None,
                        bands: vec![ShippingWeightBand {
                            max_weight_grams: 2_000,
                            price_minor: 500, // 500 sats or $5.00
                        }],
                    }],
                }),
                international: None,
            }),
            ..Default::default()
        }
    }

    fn sample_flat(pubkey: &str, d_tag: &str, price: f64, currency: &str, countries: &[&str]) -> ShippingOption {
        let coord = format!("30406:{pubkey}:{d_tag}");
        ShippingOption {
            event_id: format!("ev-{d_tag}"),
            pubkey: pubkey.to_string(),
            d_tag: d_tag.to_string(),
            naddr: coord.clone(),
            coordinate: coord,
            title: format!("Flat {d_tag}"),
            base_price: price,
            currency: currency.to_string(),
            countries: countries.iter().map(|s| (*s).to_string()).collect(),
            service: ShippingService::Express,
            ..Default::default()
        }
    }

    fn base_payment(pk: &str) -> MerchantPayment {
        MerchantPayment {
            pubkey: pk.to_string(),
            name: pk.to_string(),
            asset: PaymentAsset::BtcSats,
            lud16: format!("{pk}@example.com"),
            lud06: None,
            lightning_target: format!("{pk}@example.com"),
            amount_sats: 1_000,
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
            preimage: Some(format!("preimage-{pk}")),
            payment_medium: Some("lightning".to_string()),
            payment_reference: None,
            organizer_pubkey: None,
            organizer_fee_sats: 0,
            organizer_fee_lightning_address: None,
            organizer_fee_paid: false,
            organizer_fee_proof: None,
            organizer_fee_invoice: None,
            organizer_fee_payment_hash: None,
            event_order_tags: None,
            order_submitted: false,
        }
    }

    #[test]
    fn group_items_is_product_only_and_shipping_is_charged_once_per_merchant() {
        let pk_a = "a".repeat(64);
        let pk_b = "b".repeat(64);
        let pk_c = "c".repeat(64);
        let flat = sample_flat(&pk_b, "express-test", 2_500.0, "sats", &["US"]);
        let flat_coord = flat.coordinate.clone();

        let mut p_b1 = sample_product(&pk_b, "item2a", 0.001, "BTC");
        p_b1.shipping_option_refs.push(ProductShippingOptionRef {
            coordinate: flat_coord.clone(),
            d_tag: Some("express-test".into()),
            extra_cost: Some(300.0), // +300 sats per qty? BTC item -> test in sats below!
            extra_cost_malformed: false,
        });
        p_b1.price = ProductPrice {
            amount: 100_000.0,
            currency: "sats".to_string(),
            frequency: None,
        };
        let mut p_b2 = sample_product(&pk_b, "item2b", 25_000.0, "sats");
        p_b2.shipping_option_refs.push(ProductShippingOptionRef {
            coordinate: flat_coord.clone(),
            d_tag: Some("express-test".into()),
            extra_cost: None,
            extra_cost_malformed: false,
        });

        let items = vec![
            CartItem {
                product: sample_product(&pk_a, "item1", 10_000.0, "sats"),
                quantity: 2,
                selected_shipping: None,
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: p_b1,
                quantity: 2,
                selected_shipping: Some(flat_coord.clone()),
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: p_b2,
                quantity: 1,
                selected_shipping: Some(flat_coord.clone()),
                event_market_coord: None,
                event_occurrence_coord: None,
                fulfillment_mode: None,
            },
            CartItem {
                product: sample_product(&pk_c, "item3", 5_000.0, "sat"),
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
        assert_eq!(grouped[0].2, 20_000);
        // Product-only subtotal for merchant B: 2*100_000 + 25_000 = 225_000 (NO double-charged shipping!)
        assert_eq!(grouped[1].2, 225_000);
        assert_eq!(grouped[2].2, 15_000);

        // Now resolve merchant B shipping ONCE: 2_500 base + (2 * 300 extra_cost) = 3_100!
        let auth_b = MerchantCheckoutAuthority {
            merchant_pubkey: pk_b.clone(),
            flat_shipping_options: vec![flat],
            ..Default::default()
        };
        let dest = ShippingDestination {
            country: "US".to_string(),
            subdivision: None,
            postal_code: None,
        };
        let quote = resolve_merchant_shipping(
            &grouped[1].1,
            Some(&auth_b),
            &dest,
            &ShippingPricingRates::default(),
            PaymentAsset::BtcSats,
        );
        assert_eq!(
            quote,
            MerchantShippingQuote::Flat {
                option_coord: flat_coord,
                option_title: "Flat express-test".to_string(),
                base_minor_in_asset: 2_500,
                extra_minor_in_asset: 600,
                total_minor_in_asset: 3_100,
                currency: "SATS".to_string(),
                is_pickup: false,
            }
        );
    }

    #[test]
    fn weight_policy_is_strictly_scoped_and_never_cascades_to_unrelated_items() {
        let pk = "d".repeat(64);
        let policy = sample_policy(&pk, "usps-table", "SATS");
        let policy_coord = policy.coordinate.clone();
        let flat = sample_flat(&pk, "flat-us", 1_200.0, "sats", &["US"]);

        // Item WITHOUT policy ref must NOT get policy unconditionally applied (`P1-143`)
        let mut unrelated = sample_product(&pk, "mug", 10_000.0, "sats");
        unrelated.weight = Some((300.0, "g".to_string()));
        let auth = MerchantCheckoutAuthority {
            merchant_pubkey: pk.clone(),
            shipping_policy: Some(policy.clone()),
            shipping_policies: vec![policy.clone()],
            flat_shipping_options: vec![flat.clone()],
            ..Default::default()
        };
        let dest = ShippingDestination {
            country: "US".to_string(),
            subdivision: None,
            postal_code: None,
        };
        let item_unrelated = CartItem {
            product: unrelated,
            quantity: 1,
            selected_shipping: None,
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        };
        assert!(eligible_policies_for_merchant(&[&item_unrelated], &auth).is_empty());
        // With flat option available and no selection yet, buyer must explicitly select (`P1-23`)
        assert!(matches!(
            resolve_merchant_shipping(
                &[item_unrelated],
                Some(&auth),
                &dest,
                &ShippingPricingRates::default(),
                PaymentAsset::BtcSats,
            ),
            MerchantShippingQuote::SelectionRequired { .. }
        ));

        // Item WITH explicit policy ref (via 30405 collection!) DOES scope cleanly to that policy (`P1-117`, `P1-143`)
        let col_coord = format!("30405:{pk}:heavy-goods");
        let mut scoped_prod = sample_product(&pk, "kettlebell", 50_000.0, "sats");
        scoped_prod.weight = Some((1_000.0, "g".to_string()));
        scoped_prod.shipping_option_refs.push(ProductShippingOptionRef {
            coordinate: col_coord.clone(),
            d_tag: Some("heavy-goods".into()),
            extra_cost: None,
            extra_cost_malformed: false,
        });
        let mut auth_col = MerchantCheckoutAuthority {
            merchant_pubkey: pk,
            shipping_policies: vec![policy],
            flat_shipping_options: vec![flat],
            ..Default::default()
        };
        auth_col
            .collection_shipping_map
            .insert(col_coord, vec![policy_coord.clone()]);

        let item_scoped = CartItem {
            product: scoped_prod,
            quantity: 1,
            selected_shipping: Some(policy_coord.clone()),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        };
        // Policy resolves cleanly and NEVER stacks with flat!
        let res = resolve_merchant_shipping(
            &[item_scoped],
            Some(&auth_col),
            &dest,
            &ShippingPricingRates::default(),
            PaymentAsset::BtcSats,
        );
        match res {
            MerchantShippingQuote::Policy {
                policy_coord: pc,
                shipping_minor_in_asset,
                ..
            } => {
                assert_eq!(pc, policy_coord);
                assert_eq!(shipping_minor_in_asset, 500);
            }
            other => panic!("expected scoped Policy quote, got {other:?}"),
        }
    }

    #[test]
    fn policy_fx_or_destination_failure_fails_closed_never_zero() {
        let pk = "e".repeat(64);
        let usd_policy = sample_policy(&pk, "usd-table", "USD");
        let policy_coord = usd_policy.coordinate.clone();
        let mut prod = sample_product(&pk, "book", 20_000.0, "sats");
        prod.weight = Some((500.0, "g".to_string()));
        prod.shipping_option_refs.push(ProductShippingOptionRef {
            coordinate: policy_coord.clone(),
            d_tag: Some("usd-table".into()),
            extra_cost: None,
            extra_cost_malformed: false,
        });
        let auth = MerchantCheckoutAuthority {
            merchant_pubkey: pk,
            shipping_policies: vec![usd_policy],
            ..Default::default()
        };
        let item = CartItem {
            product: prod,
            quantity: 1,
            selected_shipping: Some(policy_coord),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        };

        // Missing BTC/USD rate -> Blocked (NEVER 0!)
        let us_dest = ShippingDestination {
            country: "US".to_string(),
            subdivision: None,
            postal_code: None,
        };
        assert!(matches!(
            resolve_merchant_shipping(
                &[item.clone()],
                Some(&auth),
                &us_dest,
                &ShippingPricingRates::default(),
                PaymentAsset::BtcSats,
            ),
            MerchantShippingQuote::Blocked { .. }
        ));

        // Unsupported destination (CA when only US domestic exists) -> Blocked (NEVER 0!)
        let ca_dest = ShippingDestination {
            country: "CA".to_string(),
            subdivision: None,
            postal_code: None,
        };
        assert!(matches!(
            resolve_merchant_shipping(
                &[item],
                Some(&auth),
                &ca_dest,
                &ShippingPricingRates {
                    btc_usd: Some(100_000.0),
                    bch_usd: None,
                    fiat_usd_rates: BTreeMap::from([("USD".to_string(), 1.0)]),
                },
                PaymentAsset::BtcSats,
            ),
            MerchantShippingQuote::Blocked { .. }
        ));
    }

    #[test]
    fn scruple_checkout_ecash_target_intersects_federations_across_merchants() {
        let mut p1 = base_payment("pk-a");
        p1.asset = PaymentAsset::ScrupleGrains;
        p1.scruple_lock_pubkey = Some("lock-a".to_string());
        p1.scruple_federations = vec![
            ("fed-1".to_string(), "https://fed1.example".to_string()),
            ("fed-2".to_string(), "https://fed2.example".to_string()),
        ];

        let mut p2 = base_payment("pk-b");
        p2.asset = PaymentAsset::ScrupleGrains;
        p2.scruple_lock_pubkey = Some("lock-b".to_string());
        p2.scruple_federations = vec![
            ("FED-2".to_string(), "https://fed2.example".to_string()),
            ("fed-3".to_string(), "https://fed3.example".to_string()),
        ];

        let (common, lock) = scruple_checkout_ecash_target(&[p1.clone(), p2]);
        assert_eq!(common.len(), 1);
        assert_eq!(common[0].0, "fed-2");
        assert!(lock.is_some());

        let mut p3 = base_payment("pk-c");
        p3.asset = PaymentAsset::ScrupleGrains;
        p3.scruple_lock_pubkey = Some("lock-c".to_string());
        p3.scruple_federations = vec![("fed-9".to_string(), "https://fed9.example".to_string())];
        let (none_common, no_lock) = scruple_checkout_ecash_target(&[p1, p3]);
        assert!(none_common.is_empty());
        assert!(no_lock.is_none());
    }

    #[test]
    fn group_items_by_merchant_fails_closed_on_zero_price_or_malformed_shipping() {
        let pk = "f".repeat(64);
        let zero_item = vec![CartItem {
            product: sample_product(&pk, "free", 0.0, "sats"),
            quantity: 1,
            selected_shipping: None,
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        }];
        assert!(group_items_for_asset(&zero_item, PaymentAsset::BtcSats).is_err());

        let mut malformed_prod = sample_product(&pk, "badship", 1_000.0, "sats");
        malformed_prod.shipping_adjustments_malformed = true;
        let bad_items = vec![CartItem {
            product: malformed_prod,
            quantity: 1,
            selected_shipping: None,
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        }];
        assert!(group_items_for_asset(&bad_items, PaymentAsset::BtcSats).is_err());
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
        let payments = vec![base_payment("pk-a"), base_payment("pk-b")];
        let map = proofs_by_merchant(&payments);
        assert_eq!(map.get("pk-a").map(String::as_str), Some("preimage-pk-a"));
        assert_eq!(map.get("pk-b").map(String::as_str), Some("preimage-pk-b"));
    }

    #[test]
    fn checkout_batch_fingerprint_is_deterministic() {
        let p = base_payment("pk-a");
        let fp1 = checkout_batch_fingerprint(PaymentAsset::BtcSats, std::slice::from_ref(&p), Some("123 Way"));
        let fp2 = checkout_batch_fingerprint(PaymentAsset::BtcSats, std::slice::from_ref(&p), Some("123 Way"));
        let fp3 = checkout_batch_fingerprint(PaymentAsset::BtcSats, &[p], Some("456 Road"));
        assert_eq!(fp1, fp2);
        assert_eq!(fp1.len(), 64);
        assert_ne!(fp1, fp3);
    }

    #[test]
    fn pickup_shipping_option_resolves_without_country_or_street_address() {
        let pk = "e".repeat(64);
        let mut pickup_opt = sample_flat(&pk, "store-pickup", 0.0, "sats", &["US"]);
        pickup_opt.service = ShippingService::Pickup;
        let pickup_coord = pickup_opt.coordinate.clone();

        let item = CartItem {
            product: sample_product(&pk, "coffee-bag", 8_000.0, "sats"),
            quantity: 1,
            selected_shipping: Some(pickup_coord.clone()),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        };
        let auth = MerchantCheckoutAuthority {
            merchant_pubkey: pk,
            flat_shipping_options: vec![pickup_opt],
            ..Default::default()
        };
        let empty_dest = ShippingDestination {
            country: String::new(),
            subdivision: None,
            postal_code: None,
        };

        let resolved = resolve_merchant_shipping(
            &[item],
            Some(&auth),
            &empty_dest,
            &ShippingPricingRates::default(),
            PaymentAsset::BtcSats,
        );
        assert_eq!(
            resolved,
            MerchantShippingQuote::Flat {
                option_coord: pickup_coord,
                option_title: "Flat store-pickup".to_string(),
                base_minor_in_asset: 0,
                extra_minor_in_asset: 0,
                total_minor_in_asset: 0,
                currency: "SATS".to_string(),
                is_pickup: true,
            }
        );
        assert!(!resolved.requires_street_address());
    }
}
