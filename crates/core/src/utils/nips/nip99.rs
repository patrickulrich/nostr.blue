//! NIP-99 Marketplace Protocol Parsing Utilities
//!
//! Handles parsing of marketplace events per the market-spec protocol:
//! - Kind 30402: Product Listing (addressable)
//! - Kind 30405: Product Collection (addressable)
//! - Kind 30406: Shipping Option (addressable)
//! - Kind 31555: Product Review (addressable)
//! - Kind 16: Order Messages (via NIP-17 gift wrap)
//! - Kind 17: Payment Receipts (via NIP-17 gift wrap)
//!
//! This module provides data structures and parsing functions for a full
//! decentralized marketplace implementation on Nostr.
#![cfg_attr(not(feature = "marketplace"), allow(dead_code))]
use crate::utils::event::{tag_value, tag_values, tag_list, build_naddr};
use nostr_sdk::prelude::*;
#[allow(unused_imports)]
pub use nostrblue_protocol::nip99_commerce::{
    ListingStatus, OrderChatEntry, OrderFlowKind, OrderMessageKind, OrderTimelineEntry,
    ProductShippingAdjustments, ProductShippingOptionRef, SellerOrderQueue,
    ShippingPolicyTable,
};
use serde::{Deserialize, Serialize};
/// Extract product display name from NIP-99 coordinate (30402:pubkey:d-tag)
///
/// Parses the d-tag from a coordinate string and converts dashes to spaces
/// for human-readable display. Falls back to the full coordinate if malformed.
///
/// # Examples
/// ```
/// use nostrblue_core::utils::nips::nip99::extract_product_name_from_coordinate;
/// let coord = "30402:abc123:vintage-camera";
/// assert_eq!(extract_product_name_from_coordinate(coord), "vintage-camera");
/// ```
pub fn extract_product_name_from_coordinate(coordinate: &str) -> String {
    coordinate
        .splitn(3, ':')
        .nth(2)
        .map(|s| s.to_string())
        .unwrap_or_else(|| coordinate.to_string())
}
/// Product listing (addressable)
pub const KIND_PRODUCT: u16 = 30402;
/// Product collection (addressable)
pub const KIND_COLLECTION: u16 = 30405;
/// Shipping option (addressable)
pub const KIND_SHIPPING: u16 = 30406;
/// Product review (addressable)
pub const KIND_REVIEW: u16 = 31555;
/// Order messages (encrypted via NIP-17)
pub const KIND_ORDER_MESSAGE: u16 = 16;
/// Payment receipts (encrypted via NIP-17)
pub const KIND_PAYMENT_RECEIPT: u16 = 17;
/// Product type classification
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProductType {
    #[default]
    Simple,
    Variable,
    Variation,
}
impl ProductType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProductType::Simple => "simple",
            ProductType::Variable => "variable",
            ProductType::Variation => "variation",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "simple" => Some(ProductType::Simple),
            "variable" => Some(ProductType::Variable),
            "variation" => Some(ProductType::Variation),
            _ => None,
        }
    }
}
impl std::fmt::Display for ProductType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Product format (digital vs physical)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProductFormat {
    #[default]
    Digital,
    Physical,
}
impl ProductFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProductFormat::Digital => "digital",
            ProductFormat::Physical => "physical",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "digital" => Some(ProductFormat::Digital),
            "physical" => Some(ProductFormat::Physical),
            _ => None,
        }
    }
    pub fn is_digital(&self) -> bool {
        matches!(self, ProductFormat::Digital)
    }
    pub fn is_physical(&self) -> bool {
        matches!(self, ProductFormat::Physical)
    }
}
impl std::fmt::Display for ProductFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Product visibility status
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ProductVisibility {
    Hidden,
    #[default]
    OnSale,
    PreOrder,
}
impl ProductVisibility {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProductVisibility::Hidden => "hidden",
            ProductVisibility::OnSale => "on-sale",
            ProductVisibility::PreOrder => "pre-order",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "hidden" => Some(ProductVisibility::Hidden),
            "on-sale" | "onsale" => Some(ProductVisibility::OnSale),
            "pre-order" | "preorder" => Some(ProductVisibility::PreOrder),
            _ => None,
        }
    }
    #[allow(dead_code)]
    pub fn is_visible(&self) -> bool {
        !matches!(self, ProductVisibility::Hidden)
    }
}
impl std::fmt::Display for ProductVisibility {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Shipping service type
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ShippingService {
    #[default]
    Standard,
    Express,
    Overnight,
    Pickup,
}
impl ShippingService {
    pub fn as_str(&self) -> &'static str {
        match self {
            ShippingService::Standard => "standard",
            ShippingService::Express => "express",
            ShippingService::Overnight => "overnight",
            ShippingService::Pickup => "pickup",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "standard" => Some(ShippingService::Standard),
            "express" => Some(ShippingService::Express),
            "overnight" => Some(ShippingService::Overnight),
            "pickup" => Some(ShippingService::Pickup),
            _ => None,
        }
    }
}
impl std::fmt::Display for ShippingService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Order status from marketplace spec
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OrderStatus {
    #[default]
    Pending,
    Confirmed,
    Processing,
    Completed,
    Cancelled,
}
impl OrderStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            OrderStatus::Pending => "pending",
            OrderStatus::Confirmed => "confirmed",
            OrderStatus::Processing => "processing",
            OrderStatus::Completed => "completed",
            OrderStatus::Cancelled => "cancelled",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            // Merchant "accepted" / "invoiced" on a Pay-Later order does NOT imply
            // payment settlement; keep unpaid orders in Pending so Pay/Cancel UI stays live.
            "pending" | "invoiced" | "accepted" => Some(OrderStatus::Pending),
            "confirmed" | "paid" => Some(OrderStatus::Confirmed),
            "processing" | "shipped" => Some(OrderStatus::Processing),
            "completed" | "complete" | "delivered" => Some(OrderStatus::Completed),
            "cancelled" | "canceled" => Some(OrderStatus::Cancelled),
            _ => None,
        }
    }
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            OrderStatus::Pending | OrderStatus::Confirmed | OrderStatus::Processing
        )
    }
}
impl std::fmt::Display for OrderStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Shipping status
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ShippingStatus {
    #[default]
    Processing,
    Shipped,
    Delivered,
    Exception,
}
impl ShippingStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ShippingStatus::Processing => "processing",
            ShippingStatus::Shipped => "shipped",
            ShippingStatus::Delivered => "delivered",
            ShippingStatus::Exception => "exception",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "processing" => Some(ShippingStatus::Processing),
            "shipped" => Some(ShippingStatus::Shipped),
            "delivered" => Some(ShippingStatus::Delivered),
            "exception" => Some(ShippingStatus::Exception),
            _ => None,
        }
    }
}
impl std::fmt::Display for ShippingStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Order message type (for Kind 16)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderMessageType {
    OrderCreation = 1,
    PaymentRequest = 2,
    StatusUpdate = 3,
    ShippingUpdate = 4,
    Message = 5,
    /// Distinct payment confirmation / receipt (`"receipt"` / `"payment_receipt"`).
    PaymentReceipt = 6,
}
impl OrderMessageType {
    /// Parse from numeric type value (per market-spec protocol)
    /// Used when receiving messages encoded with numeric type IDs
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(OrderMessageType::OrderCreation),
            2 => Some(OrderMessageType::PaymentRequest),
            3 => Some(OrderMessageType::StatusUpdate),
            4 => Some(OrderMessageType::ShippingUpdate),
            5 => Some(OrderMessageType::Message),
            6 => Some(OrderMessageType::PaymentReceipt),
            _ => None,
        }
    }
    /// Parse from string representation
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "order" | "order_creation" => Some(OrderMessageType::OrderCreation),
            "payment" | "payment_request" | "payment_proof" => {
                Some(OrderMessageType::PaymentRequest)
            }
            "status" | "status_update" => Some(OrderMessageType::StatusUpdate),
            "shipping" | "shipping_update" => Some(OrderMessageType::ShippingUpdate),
            "message" => Some(OrderMessageType::Message),
            "receipt" | "payment_receipt" => Some(OrderMessageType::PaymentReceipt),
            _ => None,
        }
    }
    /// Numeric type value per the market-spec protocol (kind 16 `type` tag).
    pub fn as_u8(&self) -> u8 {
        match self {
            OrderMessageType::OrderCreation => 1,
            OrderMessageType::PaymentRequest => 2,
            OrderMessageType::StatusUpdate => 3,
            OrderMessageType::ShippingUpdate => 4,
            OrderMessageType::Message => 5,
            OrderMessageType::PaymentReceipt => 2,
        }
    }
    /// Convert to string for JSON serialization
    pub fn as_str(&self) -> &'static str {
        match self {
            OrderMessageType::OrderCreation => "order",
            OrderMessageType::PaymentRequest => "payment",
            OrderMessageType::StatusUpdate => "status",
            OrderMessageType::ShippingUpdate => "shipping",
            OrderMessageType::Message => "message",
            OrderMessageType::PaymentReceipt => "receipt",
        }
    }
}
impl std::fmt::Display for OrderMessageType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Product price with currency and optional subscription frequency
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProductPrice {
    /// Price amount (decimal)
    pub amount: f64,
    /// Currency code (ISO 4217 or "sats")
    pub currency: String,
    /// Optional subscription frequency (ISO 8601 duration: D, W, M, Y)
    pub frequency: Option<String>,
}
impl ProductPrice {
    pub fn new(amount: f64, currency: &str) -> Self {
        Self {
            amount,
            currency: currency.to_uppercase(),
            frequency: None,
        }
    }
    pub fn with_frequency(amount: f64, currency: &str, frequency: &str) -> Self {
        Self {
            amount,
            currency: currency.to_uppercase(),
            frequency: Some(frequency.to_string()),
        }
    }
    /// Display price accurately in listing-native currency (exact sats, 8-decimal BTC,
    /// zero-decimal & 2-decimal fiat).
    pub fn display(&self) -> String {
        let base = nostrblue_protocol::nip99_commerce::format_market_price(
            self.amount,
            &self.currency,
        );
        match &self.frequency {
            Some(freq) if !freq.trim().is_empty() => format!("{base} / {}", freq.trim()),
            _ => base,
        }
    }
    /// Compact price label for dense cards (e.g. `$29.00`, `45,000 sats`, `0.001 BTC`).
    pub fn display_compact(&self) -> String {
        let base = nostrblue_protocol::nip99_commerce::format_market_price_compact(
            self.amount,
            &self.currency,
        );
        match &self.frequency {
            Some(freq) if !freq.trim().is_empty() => format!("{base}/{}", freq.trim()),
            _ => base,
        }
    }
    /// Check if this price is denominated in Scruple (`XSL` or `grains`).
    pub fn is_scruple(&self) -> bool {
        self.currency.eq_ignore_ascii_case("xsl")
            || self.currency.eq_ignore_ascii_case("grain")
            || self.currency.eq_ignore_ascii_case("grains")
    }
    /// Check if this price is denominated in Bitcoin Cash (`BCH` or `bch-sat`).
    pub fn is_bch(&self) -> bool {
        self.currency.eq_ignore_ascii_case("bch")
            || self.currency.eq_ignore_ascii_case("bch-sat")
            || self.currency.eq_ignore_ascii_case("bch_sat")
    }
    /// Check if this price is denominated in fiat (not BTC/sats, Scruple, or BCH).
    pub fn is_fiat(&self) -> bool {
        !self.is_scruple()
            && !self.is_bch()
            && !self.is_sats()
            && !self.currency.eq_ignore_ascii_case("btc")
    }
    /// Get price in Bitcoin Cash satoshis (`1 BCH = 100,000,000 bch-sat`).
    /// Returns `None` for non-BCH currencies (never silently converts BTC/XSL/fiat to BCH).
    pub fn to_bch_sats(&self) -> Option<u64> {
        if self.amount < 0.0 || !self.amount.is_finite() {
            return None;
        }
        if self.currency.eq_ignore_ascii_case("bch-sat")
            || self.currency.eq_ignore_ascii_case("bch_sat")
        {
            let rounded = self.amount.round();
            if !rounded.is_finite() || rounded < 0.0 || rounded > Self::MAX_SAFE_MINOR_UNITS as f64 {
                return None;
            }
            return Some(rounded as u64);
        }
        if self.currency.eq_ignore_ascii_case("bch") {
            let sats = (self.amount * 100_000_000.0).round();
            if sats < 0.0 || !sats.is_finite() || sats > Self::MAX_SAFE_MINOR_UNITS as f64 {
                return None;
            }
            return Some(sats as u64);
        }
        None
    }
    /// Maximum safe integer minor-unit amount (21,000,000 BTC/XSL = 2.1e15 sats/grains).
    /// Prevents large/malicious floats from silently saturating to `u64::MAX`.
    const MAX_SAFE_MINOR_UNITS: u64 = 2_100_000_000_000_000;

    /// Get price in Scruple grains (`1 XSL = 100,000,000 grains`).
    /// Returns `None` for non-Scruple currencies (never silently converts BTC/fiat to XSL).
    pub fn to_grains(&self) -> Option<u64> {
        if self.amount < 0.0 || !self.amount.is_finite() {
            return None;
        }
        if self.currency.eq_ignore_ascii_case("grain")
            || self.currency.eq_ignore_ascii_case("grains")
        {
            let rounded = self.amount.round();
            if !rounded.is_finite() || rounded < 0.0 || rounded > Self::MAX_SAFE_MINOR_UNITS as f64 {
                return None;
            }
            return Some(rounded as u64);
        }
        if self.currency.eq_ignore_ascii_case("xsl") {
            let grains = (self.amount * 100_000_000.0).round();
            if grains < 0.0 || !grains.is_finite() || grains > Self::MAX_SAFE_MINOR_UNITS as f64 {
                return None;
            }
            return Some(grains as u64);
        }
        None
    }
    /// Get price in satoshis
    /// Returns the amount directly if currency is sats/sat or converts BTC directly.
    /// Converts from fiat using exchange rate if available.
    /// Returns None if currency is Scruple or BCH, conversion is not possible (no exchange rate), or amount is invalid.
    pub fn to_sats(&self) -> Option<u64> {
        if self.amount < 0.0 || !self.amount.is_finite() || self.is_scruple() || self.is_bch() {
            return None;
        }
        if self.currency.eq_ignore_ascii_case("sats") || self.currency.eq_ignore_ascii_case("sat") {
            let rounded = self.amount.round();
            if !rounded.is_finite() || rounded < 0.0 || rounded > Self::MAX_SAFE_MINOR_UNITS as f64 {
                return None;
            }
            return Some(rounded as u64);
        }
        if self.currency.eq_ignore_ascii_case("btc") {
            let sats = (self.amount * 100_000_000.0).round();
            if sats < 0.0 || !sats.is_finite() || sats > Self::MAX_SAFE_MINOR_UNITS as f64 {
                return None;
            }
            return Some(sats as u64);
        }
        crate::services::btc_price::fiat_to_sats(self.amount, &self.currency)
            .filter(|&s| s <= Self::MAX_SAFE_MINOR_UNITS)
    }
    /// Check if this price is in sats (no conversion needed)
    pub fn is_sats(&self) -> bool {
        self.currency.eq_ignore_ascii_case("sats") || self.currency.eq_ignore_ascii_case("sat")
    }
}
impl Default for ProductPrice {
    fn default() -> Self {
        Self {
            amount: 0.0,
            currency: "USD".to_string(),
            frequency: None,
        }
    }
}
/// Product image with optional dimensions, sorting order, and NIP-92 `imeta` fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProductImage {
    pub url: String,
    pub dimensions: Option<String>,
    pub sort_order: Option<i32>,
    #[serde(default)]
    pub alt: Option<String>,
    #[serde(default)]
    pub blurhash: Option<String>,
    #[serde(default)]
    pub mime: Option<String>,
}
/// Product specification (key-value pair)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProductSpec {
    pub key: String,
    pub value: String,
}
/// Product parsed from Kind 30402 event
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Product {
    /// Unique product identifier (d-tag)
    pub d_tag: String,
    /// Event ID (hex)
    pub event_id: String,
    /// Merchant pubkey (hex)
    pub pubkey: String,
    /// NIP-19 naddr for this product
    pub naddr: String,
    /// Coordinate string: "30402:pubkey:d-tag"
    pub coordinate: String,
    /// Created timestamp
    pub created_at: u64,
    /// Original publish timestamp (NIP-99 `published_at` tag); falls back to created_at
    pub published_at: Option<u64>,
    /// Product title
    pub title: String,
    /// Price information
    pub price: ProductPrice,
    /// Product description (markdown content)
    pub description: Option<String>,
    /// Short summary
    pub summary: Option<String>,
    /// Product type (simple/variable/variation)
    pub product_type: ProductType,
    /// Product format (digital/physical)
    pub format: ProductFormat,
    /// Visibility status
    pub visibility: ProductVisibility,
    /// Stock quantity
    pub stock: Option<u32>,
    /// Product images
    pub images: Vec<ProductImage>,
    /// Product specifications
    pub specs: Vec<ProductSpec>,
    /// Category tags
    pub categories: Vec<String>,
    /// Shipping option references (coordinates)
    pub shipping_options: Vec<String>,
    /// Structured shipping option references preserving optional `extra_cost`.
    #[serde(default)]
    pub shipping_option_refs: Vec<ProductShippingOptionRef>,
    /// Optional per-product weight allowance and handling adjustments (v2 shipping policies).
    #[serde(default)]
    pub shipping_adjustments: Option<ProductShippingAdjustments>,
    /// True if the listing carries a malformed or duplicate `shipping_adjustments` tag.
    #[serde(default)]
    pub shipping_adjustments_malformed: bool,
    /// True if the listing carries duplicate `price` tags or conflicting legacy JSON price fields.
    #[serde(default)]
    pub price_evidence_malformed: bool,
    /// Collection references (coordinates)
    pub collections: Vec<String>,
    /// Parent product reference (for variations)
    pub parent_product: Option<String>,
    /// Location string
    pub location: Option<String>,
    /// Geohash
    pub geohash: Option<String>,
    /// Weight [value, unit]
    pub weight: Option<(f64, String)>,
    /// Dimensions [l×w×h, unit]
    pub dimensions: Option<(String, String)>,
    /// Product condition (new, like_new, used, fair, refurbished)
    pub condition: Option<String>,
    /// Download URL for digital products (sent after purchase)
    pub download_url: Option<String>,
    /// License key for software products
    pub license_key: Option<String>,
    /// Content hash for verification (sha256)
    pub content_hash: Option<String>,
    /// File size in bytes
    pub file_size: Option<u64>,
    /// MIME type (e.g., "application/pdf", "video/mp4")
    pub file_type: Option<String>,
    /// Listing status (NIP-99 base spec): "active" or "sold". None when not set.
    pub status: Option<String>,
    /// Optional NIP-36 content warning reason.
    #[serde(default)]
    pub content_warning: Option<String>,
}
impl Product {
    /// Canonical Open Markets listing status applying full precedence rules.
    pub fn listing_status(&self) -> ListingStatus {
        nostrblue_protocol::nip99_commerce::resolve_listing_status(
            self.status.as_deref(),
            Some(self.visibility.as_str()),
            self.stock,
            self.product_type == ProductType::Variable,
        )
    }
    /// Check if product is in stock (`type=variable` parents hold stock on child variations).
    pub fn is_in_stock(&self) -> bool {
        self.product_type == ProductType::Variable || self.stock.map(|s| s > 0).unwrap_or(true)
    }
    /// Check if product is visible in public browse feeds.
    #[allow(dead_code)]
    pub fn is_visible(&self) -> bool {
        self.listing_status().is_browse_visible()
    }
    /// Check if product can currently be purchased (direct link or browse).
    pub fn is_purchasable(&self) -> bool {
        self.listing_status().is_purchasable() && !self.price_evidence_malformed
    }
    /// Normalized product weight in integer grams.
    pub fn weight_grams(&self) -> Option<u64> {
        self.weight
            .as_ref()
            .and_then(|(val, unit)| nostrblue_protocol::nip99_commerce::weight_to_grams(*val, unit))
    }
    /// Normalized product dimensions in centimeters `(L, W, H)`.
    pub fn dimensions_cm(&self) -> Option<(f64, f64, f64)> {
        self.dimensions.as_ref().and_then(|(dims, unit)| {
            nostrblue_protocol::nip99_commerce::parse_dimensions_cm(dims, unit)
        })
    }
    /// Check if product requires shipping
    #[allow(dead_code)]
    pub fn requires_shipping(&self) -> bool {
        self.format.is_physical()
    }
    /// Check if this is a digital product with delivery content
    pub fn has_digital_delivery(&self) -> bool {
        self.format == ProductFormat::Digital
            && (self.download_url.is_some() || self.license_key.is_some())
    }
    /// Check if the listing is marked sold (NIP-99 `status` tag = "sold")
    pub fn is_sold(&self) -> bool {
        self.status
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("sold"))
            .unwrap_or(false)
    }
    /// Get download info for display
    pub fn get_download_info(&self) -> Option<String> {
        if let Some(ref file_type) = self.file_type {
            let size_str = self.file_size.map(format_file_size).unwrap_or_default();
            if size_str.is_empty() {
                Some(file_type.clone())
            } else {
                Some(format!("{} - {}", file_type, size_str))
            }
        } else {
            self.file_size.map(format_file_size)
        }
    }
}
/// Format file size in human-readable format
fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}
/// Product Collection parsed from Kind 30405 event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProductCollection {
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    pub title: String,
    pub products: Vec<String>,
    pub description: Option<String>,
    pub summary: Option<String>,
    pub image: Option<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub shipping_options: Vec<String>,
}
/// Shipping Option parsed from Kind 30406 event (supports both flat zone options
/// and weight-banded shipping policy tables).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShippingOption {
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub created_at: u64,
    pub title: String,
    pub base_price: f64,
    pub currency: String,
    pub countries: Vec<String>,
    pub service: ShippingService,
    pub description: Option<String>,
    pub carrier: Option<String>,
    pub regions: Vec<String>,
    pub duration_min: Option<u32>,
    pub duration_max: Option<u32>,
    pub duration_unit: Option<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub weight_min: Option<(f64, String)>,
    pub weight_max: Option<(f64, String)>,
    pub dim_min: Option<(String, String)>,
    pub dim_max: Option<(String, String)>,
    pub price_per_weight: Option<(f64, String)>,
    pub price_per_volume: Option<(f64, String)>,
    pub price_per_distance: Option<(f64, String)>,
    /// Optional weight-banded shipping policy table (`kind 30406` v1/v2).
    #[serde(default)]
    pub policy_table: Option<ShippingPolicyTable>,
}
impl ShippingOption {
    /// Returns true if this shipping option represents a weight-banded policy table.
    pub fn is_policy_table(&self) -> bool {
        self.policy_table.is_some()
    }
    /// Display price with currency
    pub fn display_price(&self) -> String {
        if self.policy_table.is_some() {
            return format!("Weight-banded ({})", self.currency.to_uppercase());
        }
        if self.base_price <= 0.0 {
            "Free".to_string()
        } else {
            nostrblue_protocol::nip99_commerce::format_market_price(
                self.base_price,
                &self.currency,
            )
        }
    }
    /// Check if this shipping rate is denominated in Scruple (`XSL` or `grains`).
    pub fn is_scruple(&self) -> bool {
        self.currency.eq_ignore_ascii_case("xsl")
            || self.currency.eq_ignore_ascii_case("grain")
            || self.currency.eq_ignore_ascii_case("grains")
    }
    /// Check if this shipping rate is denominated in Bitcoin Cash (`BCH` or `bch-sat`).
    pub fn is_bch(&self) -> bool {
        self.currency.eq_ignore_ascii_case("bch")
            || self.currency.eq_ignore_ascii_case("bch-sat")
            || self.currency.eq_ignore_ascii_case("bch_sat")
    }
    /// Convert shipping price to Bitcoin Cash satoshis.
    /// Weight-banded policy tables MUST be quoted via `quote_shipping_policy` (always `None` here).
    /// Free flat shipping (`base_price == 0.0`) returns `Some(0)` regardless of currency.
    pub fn to_bch_sats(&self) -> Option<u64> {
        if self.is_policy_table() {
            return None;
        }
        if self.base_price < 0.0 || !self.base_price.is_finite() {
            return None;
        }
        if self.base_price == 0.0 {
            return Some(0);
        }
        if self.currency.eq_ignore_ascii_case("bch-sat")
            || self.currency.eq_ignore_ascii_case("bch_sat")
        {
            return Some(self.base_price.round() as u64);
        }
        if self.currency.eq_ignore_ascii_case("bch") {
            let sats = (self.base_price * 100_000_000.0).round();
            if sats < 0.0 || !sats.is_finite() || sats > u64::MAX as f64 {
                return None;
            }
            return Some(sats as u64);
        }
        None
    }
    /// Convert shipping price to Scruple grains.
    /// Weight-banded policy tables MUST be quoted via `quote_shipping_policy` (always `None` here).
    /// Free flat shipping (`base_price == 0.0`) returns `Some(0)` regardless of currency.
    pub fn to_grains(&self) -> Option<u64> {
        if self.is_policy_table() {
            return None;
        }
        if self.base_price < 0.0 || !self.base_price.is_finite() {
            return None;
        }
        if self.base_price == 0.0 {
            return Some(0);
        }
        if self.currency.eq_ignore_ascii_case("grain")
            || self.currency.eq_ignore_ascii_case("grains")
        {
            return Some(self.base_price.round() as u64);
        }
        if self.currency.eq_ignore_ascii_case("xsl") {
            let grains = (self.base_price * 100_000_000.0).round();
            if grains < 0.0 || !grains.is_finite() || grains > u64::MAX as f64 {
                return None;
            }
            return Some(grains as u64);
        }
        None
    }
    /// Convert shipping price to satoshis.
    /// Weight-banded policy tables MUST be quoted via `quote_shipping_policy` (always `None` here).
    /// Returns None if currency is not supported or conversion fails.
    pub fn to_sats(&self) -> Option<u64> {
        if self.is_policy_table() {
            return None;
        }
        if self.base_price < 0.0 || !self.base_price.is_finite() {
            return None;
        }
        if self.base_price == 0.0 {
            return Some(0);
        }
        if self.is_scruple() || self.is_bch() {
            return None;
        }
        if self.currency.eq_ignore_ascii_case("sats") || self.currency.eq_ignore_ascii_case("sat") {
            return Some(self.base_price.round() as u64);
        }
        if self.currency.eq_ignore_ascii_case("btc") {
            let sats = (self.base_price * 100_000_000.0).round();
            if sats < 0.0 || !sats.is_finite() || sats > u64::MAX as f64 {
                return None;
            }
            return Some(sats as u64);
        }
        crate::services::btc_price::fiat_to_sats(self.base_price, &self.currency)
    }
    /// Display delivery estimate
    pub fn display_duration(&self) -> Option<String> {
        match (self.duration_min, self.duration_max, &self.duration_unit) {
            (Some(min), Some(max), Some(unit)) => {
                let unit_name = match unit.as_str() {
                    "H" => "hours",
                    "D" => "days",
                    "W" => "weeks",
                    _ => unit.as_str(),
                };
                Some(format!("{}-{} {}", min, max, unit_name))
            }
            _ => None,
        }
    }
}
/// Product Review parsed from Kind 31555 event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProductReview {
    pub d_tag: String,
    pub event_id: String,
    pub reviewer_pubkey: String,
    pub created_at: u64,
    pub product_coordinate: String,
    pub thumb_rating: f64,
    pub content: String,
    pub value_rating: Option<f64>,
    pub quality_rating: Option<f64>,
    pub delivery_rating: Option<f64>,
    pub communication_rating: Option<f64>,
    pub custom_ratings: Vec<(String, f64)>,
}
impl ProductReview {
    /// Calculate total score per market-spec formula
    /// Total = (Thumb × 0.5) + (0.5 × (Σ(Category Ratings) ÷ Number of Categories))
    pub fn total_score(&self) -> f64 {
        let mut category_sum = 0.0;
        let mut category_count = 0;
        if let Some(v) = self.value_rating {
            category_sum += v;
            category_count += 1;
        }
        if let Some(v) = self.quality_rating {
            category_sum += v;
            category_count += 1;
        }
        if let Some(v) = self.delivery_rating {
            category_sum += v;
            category_count += 1;
        }
        if let Some(v) = self.communication_rating {
            category_sum += v;
            category_count += 1;
        }
        for (_, v) in &self.custom_ratings {
            category_sum += v;
            category_count += 1;
        }
        if category_count == 0 {
            self.thumb_rating
        } else {
            (self.thumb_rating * 0.5) + (0.5 * (category_sum / category_count as f64))
        }
    }
    /// Convert 0-1 score to 5-star rating
    pub fn as_stars(&self) -> f64 {
        self.total_score() * 5.0
    }
}
/// Order item in an order
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OrderItem {
    pub product_coordinate: String,
    pub quantity: u32,
}
/// Shopping cart item
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CartItem {
    pub product: Product,
    pub quantity: u32,
    pub selected_shipping: Option<String>,
    /// Optional Event Market roster coordinate (`30409:<org>:<d>`) when added from an Event Market.
    #[serde(default)]
    pub event_market_coord: Option<String>,
    /// Optional NIP-52 occurrence coordinate (`31922/31923:<org>:<d>`) for Event Market pickup.
    #[serde(default)]
    pub event_occurrence_coord: Option<String>,
    /// Optional fulfillment mode override (`"pickup"`, `"shipping"`, `"digital"`).
    #[serde(default)]
    pub fulfillment_mode: Option<String>,
}
impl CartItem {
    /// Calculate line total in original currency
    pub fn line_total(&self) -> f64 {
        self.product.price.amount * self.quantity as f64
    }
}
/// One structured payment option attached to a Kind-16 Type-2 Payment Request
/// via `["payment", medium, reference, detail?]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderPaymentOption {
    pub medium: String,
    pub reference: String,
    #[serde(default)]
    pub detail: Option<String>,
}

/// Shop Order
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShopOrder {
    pub order_id: String,
    pub buyer_pubkey: String,
    pub merchant_pubkey: String,
    pub items: Vec<OrderItem>,
    pub amount_sats: u64,
    /// Settlement currency minor unit (`None` / `"sat"` for Bitcoin, `"grains"` for Scruple, `"bch-sat"` for Bitcoin Cash).
    #[serde(default)]
    pub currency: Option<String>,
    /// Order total in Scruple grains when `currency == Some("grains")`.
    #[serde(default)]
    pub amount_grains: Option<u64>,
    /// Order total in Bitcoin Cash satoshis when `currency == Some("bch-sat")` (never reuses `amount_sats`).
    #[serde(default)]
    pub amount_bch_sats: Option<u64>,
    pub status: OrderStatus,
    pub shipping_status: Option<ShippingStatus>,
    pub shipping_option: Option<String>,
    pub shipping_address: Option<String>,
    pub tracking_number: Option<String>,
    pub carrier: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    pub paid_at: Option<u64>,
    pub shipped_at: Option<u64>,
    pub delivered_at: Option<u64>,
    pub note: Option<String>,
    pub download_url: Option<String>,
    pub license_key: Option<String>,
    /// Payment rail/method used (e.g. "lightning", "cashu", "scruple_ecash", "scruple_onchain", "pay_later", "payto").
    #[serde(default)]
    pub payment_method: Option<String>,
    /// Payment proof (Lightning preimage, Cashu token, `scashA...` token, txid, etc.).
    #[serde(default)]
    pub payment_proof: Option<String>,
    /// Pending payment request sent by merchant (Kind-16 Type-2 BOLT11 / Cashu / Scruple / PayTo).
    #[serde(default)]
    pub payment_request: Option<String>,
    /// All structured payment options received in a Kind-16 Type-2 Payment Request.
    #[serde(default)]
    pub payment_options: Vec<OrderPaymentOption>,
    /// Optional Event Market roster coordinate (`30409:<org>:<d>`).
    #[serde(default)]
    pub event_market_coord: Option<String>,
    /// Optional NIP-52 occurrence coordinate (`31922/31923:<org>:<d>`).
    #[serde(default)]
    pub event_occurrence_coord: Option<String>,
    /// Fulfillment mode (`"shipping"`, `"digital"`, `"pickup"`).
    #[serde(default)]
    pub fulfillment_mode: Option<String>,
    /// Inline encrypted Kind-16 Type-5 order chat messages.
    #[serde(default)]
    pub chat_messages: Vec<OrderChatEntry>,
    /// Chronological order timeline events.
    #[serde(default)]
    pub timeline: Vec<OrderTimelineEntry>,
    /// Cancellation event ID if this order was causally reopened (`["reopens", id]`).
    #[serde(default)]
    pub reopened_from: Option<String>,
    /// Human-readable Event Market pickup claim code (`XXXX-XXXX-XXXX`).
    #[serde(default)]
    pub pickup_claim_code: Option<String>,
    /// SHA-256 Event Market pickup receipt commitment for QR verification.
    #[serde(default)]
    pub pickup_receipt_commitment: Option<String>,
    /// SHA-256 content hash for digital delivery verification.
    #[serde(default)]
    pub digital_content_hash: Option<String>,
    /// Itemized shipping cost in minor units of `shipping_currency`.
    #[serde(default)]
    pub shipping_cost_minor: Option<u64>,
    /// Currency of `shipping_cost_minor` (e.g. `"USD"`, `"SATS"`, `"BCH"`, `"XSL"`).
    #[serde(default)]
    pub shipping_currency: Option<String>,
    /// Frozen shipping quote JSON snapshot captured at checkout.
    #[serde(default)]
    pub shipping_quote_json: Option<String>,
    /// Timestamp when the merchant explicitly verified/confirmed payment.
    #[serde(default)]
    pub payment_verified_at: Option<u64>,
    /// True if buyer requested a refund / dispute resolution.
    #[serde(default)]
    pub refund_requested: bool,
    /// True if seller-side authoritative catalog/shipping/FX price verification could not
    /// complete when the order arrived (blocks automatic payment confirmation fail-closed).
    #[serde(default)]
    pub price_unverified: bool,
}

impl ShopOrder {
    /// Immutable fulfillment flow derived from this order's snapshot.
    pub fn flow_kind(&self) -> OrderFlowKind {
        match self.fulfillment_mode.as_deref().map(str::trim) {
            Some("pickup") => OrderFlowKind::EventPickup,
            Some("digital") => OrderFlowKind::Digital,
            Some("shipping") => OrderFlowKind::Shipping,
            _ if self.event_market_coord.is_some() => OrderFlowKind::EventPickup,
            _ if self.shipping_address.is_some() || self.shipping_option.is_some() => {
                OrderFlowKind::Shipping
            }
            _ if self.download_url.is_some() || self.license_key.is_some() => {
                OrderFlowKind::Digital
            }
            _ => OrderFlowKind::Unknown,
        }
    }

    /// Build triage classification input for Seller Studio queues.
    pub fn triage_input(&self) -> nostrblue_protocol::nip99_commerce::SellerOrderTriageInput {
        nostrblue_protocol::nip99_commerce::SellerOrderTriageInput {
            status: self.status.as_str().to_string(),
            has_buyer_payment_evidence: self
                .payment_proof
                .as_deref()
                .is_some_and(|p| !p.trim().is_empty())
                || self.paid_at.is_some(),
            is_merchant_paid_confirmed: self.payment_verified_at.is_some()
                || matches!(self.status, OrderStatus::Confirmed | OrderStatus::Processing)
                    && self.paid_at.is_some(),
            refund_requested: self.refund_requested,
            has_tracking_or_shipped: self.shipped_at.is_some()
                || matches!(
                    self.shipping_status,
                    Some(ShippingStatus::Shipped | ShippingStatus::Delivered)
                ),
        }
    }

    /// Classify this order into its Seller Studio triage queue.
    pub fn seller_queue(&self) -> SellerOrderQueue {
        nostrblue_protocol::nip99_commerce::classify_seller_order_queue(&self.triage_input())
    }

    /// Priority rank (lower = higher urgency) for Seller Studio queue ordering.
    pub fn seller_priority_rank(&self) -> u8 {
        nostrblue_protocol::nip99_commerce::seller_order_priority_rank(&self.triage_input())
    }
    /// Returns `true` when this order is denominated in Scruple (`grains` / `XSL`).
    pub fn is_scruple(&self) -> bool {
        self.amount_grains.is_some()
            || self.currency.as_deref().is_some_and(|c| {
                c.eq_ignore_ascii_case("grains")
                    || c.eq_ignore_ascii_case("grain")
                    || c.eq_ignore_ascii_case("xsl")
            })
    }

    /// Returns `true` when this order is denominated in Bitcoin Cash (`bch-sat` / `BCH`).
    pub fn is_bch(&self) -> bool {
        self.amount_bch_sats.is_some()
            || self.currency.as_deref().is_some_and(|c| {
                c.eq_ignore_ascii_case("bch-sat")
                    || c.eq_ignore_ascii_case("bch_sat")
                    || c.eq_ignore_ascii_case("bch")
            })
    }

    /// Format the order total in its native settlement asset.
    pub fn display_total(&self) -> String {
        if self.is_scruple() {
            let grains = self.amount_grains.unwrap_or(0);
            nostrblue_protocol::scruple_tips::format_scruple_auto(grains)
        } else if self.is_bch() {
            let bch_sats = self.amount_bch_sats.unwrap_or(0);
            nostrblue_protocol::bch_tips::format_bch_auto(bch_sats)
        } else {
            format!(
                "⚡{} sats",
                crate::utils::format::format_sats_with_separator(self.amount_sats)
            )
        }
    }

    /// Extract a canonical Bitcoin Cash CashAddr from `payment_options` or `payment_request`.
    pub fn bch_onchain_option(&self) -> Option<String> {
        for opt in &self.payment_options {
            let m = opt.medium.to_ascii_lowercase();
            let r = opt.reference.trim();
            if m == "bch" && r.eq_ignore_ascii_case("onchain") {
                if let Some(ref addr) = opt.detail
                    && let Ok(canon) = nostrblue_protocol::bch_tips::normalize_cashaddr(addr.trim())
                {
                    return Some(canon);
                }
            } else if matches!(m.as_str(), "bch" | "bch_onchain" | "bitcoincash")
                && let Ok(canon) = nostrblue_protocol::bch_tips::normalize_cashaddr(r)
            {
                return Some(canon);
            }
        }
        self.payment_request.as_deref().and_then(|req| {
            let head = req.trim().split('?').next().unwrap_or(req.trim()).trim();
            nostrblue_protocol::bch_tips::normalize_cashaddr(head).ok()
        })
    }

    /// Extract a Scruple L1 address from `payment_options` or `payment_request`.
    pub fn scruple_l1_option(&self) -> Option<String> {
        for opt in &self.payment_options {
            let m = opt.medium.to_ascii_lowercase();
            let r = opt.reference.trim();
            if m == "scruple" && r.eq_ignore_ascii_case("onchain") {
                if let Some(ref addr) = opt.detail
                    && nostrblue_protocol::scruple_tips::is_valid_scruple_l1_address(addr.trim())
                {
                    return Some(addr.trim().to_string());
                }
            } else if (m == "scruple" || m == "scruple_onchain")
                && nostrblue_protocol::scruple_tips::is_valid_scruple_l1_address(r)
            {
                return Some(r.to_string());
            }
        }
        self.payment_request.as_deref().and_then(|req| {
            let stripped = req
                .trim()
                .strip_prefix("scruple:")
                .or_else(|| req.trim().strip_prefix("SCRUPLE:"))
                .unwrap_or(req.trim());
            let addr = stripped.split('?').next().unwrap_or(stripped).trim();
            nostrblue_protocol::scruple_tips::is_valid_scruple_l1_address(addr)
                .then(|| addr.to_string())
        })
    }

    /// Extract a Scruple eCash `(federation_id_hex, sqisign_pubkey_hex)` option from `payment_options`.
    pub fn scruple_ecash_option(&self) -> Option<(String, String)> {
        for opt in &self.payment_options {
            let m = opt.medium.to_ascii_lowercase();
            let candidate = if m == "scruple" && opt.reference.eq_ignore_ascii_case("ecash") {
                opt.detail.as_deref()
            } else if m == "scruple_ecash" {
                Some(opt.reference.as_str())
            } else {
                None
            };
            if let Some(raw) = candidate
                && let Some((fed_id, lock_pk)) = raw.trim().split_once(':')
            {
                let fed = fed_id.trim().to_ascii_lowercase();
                let pk = lock_pk.trim().to_ascii_lowercase();
                if !fed.is_empty() && !pk.is_empty() {
                    return Some((fed, pk));
                }
            }
        }
        None
    }
}
/// Parse a Kind 30402 event into a Product
pub fn parse_product(event: &Event) -> Result<Product, String> {
    if event.kind.as_u16() != KIND_PRODUCT {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_PRODUCT,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let title = tag_value(event, "title").ok_or("Missing required 'title' tag")?;
    let strict_price = nostrblue_protocol::nip99_commerce::parse_signed_product_price_strict(event);
    let price_evidence_malformed = strict_price.is_err();
    let price = match strict_price {
        Ok(sp) => match sp.frequency {
            Some(freq) => ProductPrice::with_frequency(sp.amount, &sp.currency, &freq),
            None => ProductPrice::new(sp.amount, &sp.currency),
        },
        Err(_) => parse_price_tag(event).ok_or("Missing or invalid 'price' tag")?,
    };
    let coordinate = format!("{}:{}:{}", KIND_PRODUCT, pubkey, d_tag);
    let naddr = build_naddr(KIND_PRODUCT, &pubkey, &d_tag).unwrap_or_default();
    let (product_type, format) = parse_type_tag(event);
    let visibility = tag_value(event, "visibility")
        .and_then(|s| ProductVisibility::from_str(&s))
        .unwrap_or_default();
    let stock = tag_value(event, "stock").and_then(|s| s.parse().ok());
    let summary = tag_value(event, "summary");
    let images = nostrblue_protocol::nip99_commerce::parse_product_media_tags(event)
        .into_iter()
        .map(|img| ProductImage {
            url: img.url,
            dimensions: img.dimensions,
            sort_order: img.sort_order,
            alt: img.alt,
            blurhash: img.blurhash,
            mime: img.mime,
        })
        .collect();
    let specs = parse_spec_tags(event);
    let categories = tag_values(event, "t");
    // Structured shipping option refs (preserving optional element-2 extra_cost)
    // plus lenient fallback to legacy flat `shipping` region tags.
    let shipping_option_refs =
        nostrblue_protocol::nip99_commerce::parse_product_shipping_option_refs(event);
    let shipping_adjustments_res =
        nostrblue_protocol::nip99_commerce::parse_product_shipping_adjustments(event);
    let shipping_adjustments_malformed = shipping_adjustments_res.is_err();
    let shipping_adjustments = shipping_adjustments_res.ok().flatten();
    let mut shipping_options: Vec<String> = shipping_option_refs
        .iter()
        .map(|r| r.coordinate.clone())
        .collect();
    for raw in tag_values(event, "shipping_option") {
        if !shipping_options.contains(&raw) {
            shipping_options.push(raw);
        }
    }
    for region in tag_values(event, "shipping") {
        if !shipping_options.contains(&region) {
            shipping_options.push(region);
        }
    }
    let published_at = tag_value(event, "published_at").and_then(|s| s.parse().ok());
    let collections = tag_values(event, "a")
        .into_iter()
        .filter(|a| a.starts_with("30405:"))
        .collect();
    let parent_product = tag_values(event, "a")
        .into_iter()
        .find(|a| a.starts_with("30402:"));
    let location = tag_value(event, "location");
    let geohash = tag_value(event, "g");
    let weight = parse_weight_tag(event, "weight");
    let dimensions = parse_dim_tag(event);
    let condition = tag_value(event, "condition");
    let download_url = tag_value(event, "download");
    let license_key = tag_value(event, "license");
    let content_hash = parse_hash_tag(event, "sha256");
    let file_size = tag_value(event, "size").and_then(|s| s.parse().ok());
    // `type` is the product classification tag (market-spec); MIME lives in `mime`.
    let file_type = tag_value(event, "mime");
    let content_warning = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("content-warning"))
        .map(|t| t.as_slice().get(1).cloned().unwrap_or_default());
    Ok(Product {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        published_at,
        title,
        price,
        description: Some(event.content.clone()).filter(|s| !s.is_empty()),
        summary,
        product_type,
        format,
        visibility,
        stock,
        images,
        specs,
        categories,
        shipping_options,
        shipping_option_refs,
        shipping_adjustments,
        shipping_adjustments_malformed,
        price_evidence_malformed,
        collections,
        parent_product,
        location,
        geohash,
        weight,
        dimensions,
        condition,
        download_url,
        license_key,
        content_hash,
        file_size,
        file_type,
        status: tag_value(event, "status"),
        content_warning,
    })
}
/// Parse a Kind 30405 event into a ProductCollection
pub fn parse_collection(event: &Event) -> Result<ProductCollection, String> {
    if event.kind.as_u16() != KIND_COLLECTION {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_COLLECTION,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let title = tag_value(event, "title").ok_or("Missing required 'title' tag")?;
    let products = tag_values(event, "a")
        .into_iter()
        .filter(|a| a.starts_with("30402:"))
        .collect();
    let coordinate = format!("{}:{}:{}", KIND_COLLECTION, pubkey, d_tag);
    let naddr = build_naddr(KIND_COLLECTION, &pubkey, &d_tag).unwrap_or_default();
    Ok(ProductCollection {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        title,
        products,
        description: Some(event.content.clone()).filter(|s| !s.is_empty()),
        summary: tag_value(event, "summary"),
        image: tag_value(event, "image"),
        location: tag_value(event, "location"),
        geohash: tag_value(event, "g"),
        shipping_options: tag_values(event, "shipping_option"),
    })
}
/// Parse a Kind 30406 event into a ShippingOption (accepting both flat zone
/// options with top-level `price` and weight-banded policy tables without `price`).
pub fn parse_shipping(event: &Event) -> Result<ShippingOption, String> {
    if event.kind.as_u16() != KIND_SHIPPING {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_SHIPPING,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let title = tag_value(event, "title").ok_or("Missing required 'title' tag")?;
    let policy_table =
        nostrblue_protocol::nip99_commerce::parse_shipping_policy_table(event)?;

    let (base_price, currency, countries, service) = if let Some(ref table) = policy_table {
        let mut c = tag_list(event, "country");
        if c.is_empty() {
            c = table.advertised_countries();
        }
        let svc = tag_value(event, "service")
            .and_then(|s| ShippingService::from_str(&s))
            .unwrap_or(ShippingService::Standard);
        (0.0, table.currency.clone(), c, svc)
    } else {
        let (bp, cur) =
            parse_shipping_price_tag(event).ok_or("Missing or invalid 'price' tag")?;
        let c = tag_list(event, "country");
        if c.is_empty() {
            return Err("Missing required 'country' tag".to_string());
        }
        let svc = tag_value(event, "service")
            .and_then(|s| ShippingService::from_str(&s))
            .ok_or("Missing or invalid 'service' tag")?;
        (bp, cur, c, svc)
    };
    let coordinate = format!("{}:{}:{}", KIND_SHIPPING, pubkey, d_tag);
    let naddr = build_naddr(KIND_SHIPPING, &pubkey, &d_tag).unwrap_or_default();
    let (duration_min, duration_max, duration_unit) = parse_duration_tag(event);
    Ok(ShippingOption {
        d_tag,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        title,
        base_price,
        currency,
        countries,
        service,
        description: Some(event.content.clone()).filter(|s| !s.is_empty()),
        carrier: tag_value(event, "carrier"),
        regions: tag_list(event, "region"),
        duration_min,
        duration_max,
        duration_unit,
        location: tag_value(event, "location"),
        geohash: tag_value(event, "g"),
        weight_min: parse_weight_tag(event, "weight-min"),
        weight_max: parse_weight_tag(event, "weight-max"),
        dim_min: parse_dim_tag_named(event, "dim-min"),
        dim_max: parse_dim_tag_named(event, "dim-max"),
        price_per_weight: parse_price_unit_tag(event, "price-weight"),
        price_per_volume: parse_price_unit_tag(event, "price-volume"),
        price_per_distance: parse_price_unit_tag(event, "price-distance"),
        policy_table,
    })
}
/// Parse a Kind 31555 event into a ProductReview
pub fn parse_review(event: &Event) -> Result<ProductReview, String> {
    if event.kind.as_u16() != KIND_REVIEW {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_REVIEW,
            event.kind.as_u16()
        ));
    }
    let d_tag = tag_value(event, "d").ok_or("Missing required 'd' tag")?;
    let product_coordinate = if let Some(stripped) = d_tag.strip_prefix("a:") {
        stripped.to_string()
    } else {
        d_tag.clone()
    };
    let thumb_rating = parse_rating_tag(event, "thumb").ok_or("Missing required 'thumb' rating")?;
    let value_rating = parse_rating_tag(event, "value");
    let quality_rating = parse_rating_tag(event, "quality");
    let delivery_rating = parse_rating_tag(event, "delivery");
    let communication_rating = parse_rating_tag(event, "communication");
    let custom_ratings = parse_custom_ratings(event);
    Ok(ProductReview {
        d_tag,
        event_id: event.id.to_hex(),
        reviewer_pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
        product_coordinate,
        thumb_rating,
        content: event.content.clone(),
        value_rating,
        quality_rating,
        delivery_rating,
        communication_rating,
        custom_ratings,
    })
}
/// Parse price tag: ["price", amount, currency, frequency?]
fn parse_price_tag(event: &Event) -> Option<ProductPrice> {
    let tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("price"))?;
    let slice = tag.as_slice();
    let amount = slice.get(1)?.parse::<f64>().ok()?;
    let currency = slice.get(2)?;
    let frequency = slice.get(3).filter(|s| !s.is_empty());
    Some(match frequency {
        Some(freq) => ProductPrice::with_frequency(amount, currency, freq),
        None => ProductPrice::new(amount, currency),
    })
}
/// Parse shipping price tag: ["price", base_cost, currency]
fn parse_shipping_price_tag(event: &Event) -> Option<(f64, String)> {
    let tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("price"))?;
    let slice = tag.as_slice();
    let base_price = slice.get(1)?.parse::<f64>().ok()?;
    let currency = slice.get(2)?.to_string();
    Some((base_price, currency))
}
/// Parse type tag: ["type", type, format] (market-spec) with a lenient fallback to a
/// legacy standalone `["format", "digital"|"physical"]` tag emitted by older builds.
fn parse_type_tag(event: &Event) -> (ProductType, ProductFormat) {
    let type_tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("type"));
    match type_tag {
        Some(t) => {
            let slice = t.as_slice();
            let product_type = slice
                .get(1)
                .and_then(|s| ProductType::from_str(s))
                .unwrap_or_default();
            let format = slice
                .get(2)
                .and_then(|s| ProductFormat::from_str(s))
                .unwrap_or_default();
            (product_type, format)
        }
        None => {
            // Legacy fallback: standalone `format` tag (pre-spec nostr.blue builds).
            let format = event
                .tags
                .iter()
                .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("format"))
                .and_then(|t| t.as_slice().get(1))
                .and_then(|s| ProductFormat::from_str(s))
                .unwrap_or_default();
            (ProductType::default(), format)
        }
    }
}
/// Parse spec tags: ["spec", key, value]
fn parse_spec_tags(event: &Event) -> Vec<ProductSpec> {
    event
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("spec"))
        .filter_map(|t| {
            let slice = t.as_slice();
            let key = slice.get(1)?.to_string();
            let value = slice.get(2)?.to_string();
            Some(ProductSpec { key, value })
        })
        .collect()
}
/// Parse weight tag: ["weight", value, unit]
fn parse_weight_tag(event: &Event, tag_name: &str) -> Option<(f64, String)> {
    let tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some(tag_name))?;
    let slice = tag.as_slice();
    let value = slice.get(1)?.parse::<f64>().ok()?;
    let unit = slice.get(2)?.to_string();
    Some((value, unit))
}
/// Parse dim tag: ["dim", l×w×h, unit]
fn parse_dim_tag(event: &Event) -> Option<(String, String)> {
    parse_dim_tag_named(event, "dim")
}
fn parse_dim_tag_named(event: &Event, tag_name: &str) -> Option<(String, String)> {
    let tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some(tag_name))?;
    let slice = tag.as_slice();
    let dims = slice.get(1)?.to_string();
    let unit = slice.get(2)?.to_string();
    Some((dims, unit))
}
/// Parse hash tag: ["hash", algorithm, value] -> returns value if algorithm matches
fn parse_hash_tag(event: &Event, algorithm: &str) -> Option<String> {
    event
        .tags
        .iter()
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some("hash")
                && slice.get(1).map(|s| s.as_str()) == Some(algorithm)
        })
        .and_then(|t| t.as_slice().get(2).map(|s| s.to_string()))
}
/// Parse duration tag: ["duration", min, max, unit]
fn parse_duration_tag(event: &Event) -> (Option<u32>, Option<u32>, Option<String>) {
    let tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("duration"));
    match tag {
        Some(t) => {
            let slice = t.as_slice();
            let min = slice.get(1).and_then(|s| s.parse().ok());
            let max = slice.get(2).and_then(|s| s.parse().ok());
            let unit = slice.get(3).map(|s| s.to_string());
            (min, max, unit)
        }
        None => (None, None, None),
    }
}
/// Parse price-per-unit tag: ["price-weight", price, unit]
fn parse_price_unit_tag(event: &Event, tag_name: &str) -> Option<(f64, String)> {
    let tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some(tag_name))?;
    let slice = tag.as_slice();
    let price = slice.get(1)?.parse::<f64>().ok()?;
    let unit = slice.get(2)?.to_string();
    Some((price, unit))
}
/// Parse rating tag with specific category: ["rating", score, category]
fn parse_rating_tag(event: &Event, category: &str) -> Option<f64> {
    nostrblue_protocol::places::normalized_rating(event, category)
}
/// Parse custom rating tags (not thumb, value, quality, delivery, communication)
fn parse_custom_ratings(event: &Event) -> Vec<(String, f64)> {
    let standard_categories = ["thumb", "value", "quality", "delivery", "communication"];
    event
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("rating"))
        .filter_map(|t| {
            let slice = t.as_slice();
            let score = slice.get(1)?.parse::<f64>().ok()?;
            let category = slice.get(2)?.to_string();
            if standard_categories.contains(&category.as_str()) {
                None
            } else {
                Some((category, score))
            }
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_product_type_from_str() {
        assert_eq!(ProductType::from_str("simple"), Some(ProductType::Simple));
        assert_eq!(
            ProductType::from_str("variable"),
            Some(ProductType::Variable)
        );
        assert_eq!(
            ProductType::from_str("variation"),
            Some(ProductType::Variation)
        );
    }
    #[test]
    fn test_product_format_from_str() {
        assert_eq!(
            ProductFormat::from_str("digital"),
            Some(ProductFormat::Digital)
        );
        assert_eq!(
            ProductFormat::from_str("physical"),
            Some(ProductFormat::Physical)
        );
    }
    #[test]
    fn test_product_price_display() {
        let price = ProductPrice::new(100.0, "USD");
        assert_eq!(price.display(), "$100.00 USD");
        let sats_price = ProductPrice::new(10000.0, "sats");
        assert_eq!(sats_price.display(), "10,000 sats");
        let btc_price = ProductPrice::new(0.001, "BTC");
        assert_eq!(btc_price.display(), "0.001 BTC");
    }
    #[test]
    fn test_order_status_from_str() {
        assert_eq!(OrderStatus::from_str("pending"), Some(OrderStatus::Pending));
        assert_eq!(
            OrderStatus::from_str("confirmed"),
            Some(OrderStatus::Confirmed)
        );
        assert_eq!(
            OrderStatus::from_str("cancelled"),
            Some(OrderStatus::Cancelled)
        );
        assert_eq!(
            OrderStatus::from_str("canceled"),
            Some(OrderStatus::Cancelled)
        );
    }
    #[test]
    fn test_review_total_score() {
        let review = ProductReview {
            d_tag: "a:30402:test:product".to_string(),
            event_id: "test".to_string(),
            reviewer_pubkey: "test".to_string(),
            created_at: 0,
            product_coordinate: "30402:test:product".to_string(),
            thumb_rating: 1.0,
            content: "Great product!".to_string(),
            value_rating: Some(0.8),
            quality_rating: Some(1.0),
            delivery_rating: Some(0.6),
            communication_rating: Some(0.9),
            custom_ratings: vec![],
        };
        assert!((review.total_score() - 0.9125).abs() < 0.001);
    }
    #[test]
    fn test_shipping_service_from_str() {
        assert_eq!(
            ShippingService::from_str("standard"),
            Some(ShippingService::Standard),
        );
        assert_eq!(
            ShippingService::from_str("express"),
            Some(ShippingService::Express)
        );
        assert_eq!(
            ShippingService::from_str("pickup"),
            Some(ShippingService::Pickup)
        );
    }

    /// Helper: sign a kind-30402 event with the given tags using ephemeral keys.
    fn build_product_event(tags: Vec<Tag>, content: &str) -> Event {
        let keys = Keys::generate();
        EventBuilder::new(Kind::Custom(KIND_PRODUCT), content)
            .tags(tags)
            .finalize(&keys)
            .expect("sign")
    }

    /// B1 fix: a spec-compliant `["type","simple","physical"]` tag must parse as Physical
    /// (previously own products always misparsed as Digital because the builder emitted a
    /// standalone `format` tag the parser never read).
    #[test]
    fn test_parse_spec_compliant_product() {
        let tags = vec![
            Tag::identifier("vintage-camera"),
            Tag::custom("title", vec!["Vintage Camera".to_string()]),
            Tag::custom("price",
                vec!["250".to_string(), "USD".to_string()],
            ),
            Tag::custom("type",
                vec!["simple".to_string(), "physical".to_string()],
            ),
            Tag::custom("published_at",
                vec!["1700000000".to_string()],
            ),
            Tag::custom("summary",
                vec!["A nice camera".to_string()],
            ),
            Tag::custom("image",
                vec!["https://example.com/cam.jpg".to_string()],
            ),
            Tag::hashtag("electronics"),
            Tag::custom("stock", vec!["3".to_string()]),
            Tag::custom("shipping_option",
                vec!["30406:merchant:usps".to_string()],
            ),
            Tag::custom("condition",
                vec!["used".to_string()],
            ),
        ];
        let event = build_product_event(tags, "A nice camera");
        let product = parse_product(&event).expect("parse product");
        assert_eq!(product.title, "Vintage Camera");
        assert_eq!(product.d_tag, "vintage-camera");
        assert_eq!(product.price.amount, 250.0);
        assert_eq!(product.price.currency, "USD");
        assert_eq!(product.product_type, ProductType::Simple);
        assert_eq!(product.format, ProductFormat::Physical);
        assert_eq!(product.published_at, Some(1_700_000_000));
        assert_eq!(product.stock, Some(3));
        assert_eq!(
            product.shipping_options,
            vec!["30406:merchant:usps".to_string()]
        );
        assert_eq!(product.categories, vec!["electronics".to_string()]);
        assert_eq!(product.condition.as_deref(), Some("used"));
        assert_eq!(product.images.len(), 1);
        // `type` must no longer be misread as MIME (file_type should be None).
        assert!(product.file_type.is_none());
    }

    /// B1 lenient: a legacy standalone `["format","physical"]` tag (emitted by older
    /// nostr.blue builds) is still honored so existing listings render correctly.
    #[test]
    fn test_parse_legacy_standalone_format_tag() {
        let tags = vec![
            Tag::identifier("digi-thing"),
            Tag::custom("title",
                vec!["Physical Thing".to_string()],
            ),
            Tag::custom("price",
                vec!["1000".to_string(), "sats".to_string()],
            ),
            Tag::custom("format",
                vec!["physical".to_string()],
            ),
        ];
        let event = build_product_event(tags, "");
        let product = parse_product(&event).expect("parse product");
        assert_eq!(product.format, ProductFormat::Physical);
        assert_eq!(product.product_type, ProductType::Simple);
    }

    /// B2 lenient: legacy flat `["shipping","Worldwide"]` tags are still read
    /// (display-only) alongside spec `shipping_option` coordinates.
    #[test]
    fn test_parse_lenient_flat_shipping() {
        let tags = vec![
            Tag::identifier("p"),
            Tag::custom("title", vec!["P".to_string()]),
            Tag::custom("price",
                vec!["10".to_string(), "USD".to_string()],
            ),
            Tag::custom("shipping",
                vec!["Worldwide".to_string()],
            ),
        ];
        let event = build_product_event(tags, "");
        let product = parse_product(&event).expect("parse product");
        assert!(product.shipping_options.contains(&"Worldwide".to_string()));
    }

    /// B3/B4 fix: a spec-compliant kind-31555 review (`d = "a:30402:..."`, 0..=1 ratings)
    /// parses with the correct product coordinate and sane aggregate score.
    #[test]
    fn test_parse_spec_compliant_review() {
        let keys = Keys::generate();
        let coord = "30402:abcmerchant:widget".to_string();
        let tags = vec![
            Tag::identifier(format!("a:{}", coord)),
            Tag::custom("rating",
                vec!["1.0".to_string(), "thumb".to_string()],
            ),
            Tag::custom("rating",
                vec!["0.8".to_string(), "value".to_string()],
            ),
            Tag::custom("rating",
                vec!["0.9".to_string(), "quality".to_string()],
            ),
        ];
        let event = EventBuilder::new(Kind::Custom(KIND_REVIEW), "Great!")
            .tags(tags)
            .finalize(&keys)
            .expect("sign");
        let review = parse_review(&event).expect("parse review");
        assert_eq!(review.product_coordinate, coord);
        assert_eq!(review.thumb_rating, 1.0);
        assert_eq!(review.value_rating, Some(0.8));
        assert_eq!(review.quality_rating, Some(0.9));
        // (1.0 * 0.5) + (0.5 * ((0.8 + 0.9) / 2)) = 0.5 + 0.425 = 0.925
        assert!((review.total_score() - 0.925).abs() < 0.001);
    }
}
