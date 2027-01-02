//! NIP-69 P2P Order Event Parsing Utilities
//!
//! Handles parsing of peer-to-peer order events:
//! - Kind 38383: P2P Order (addressable)
//!
//! NIP-69 defines a standard for P2P trading orders to create a unified
//! liquidity pool across multiple platforms (Mostro, lnp2pBot, RoboSats, Peach).
use nostr::prelude::*;
use nostrblue_protocol::event::{build_naddr, tag_list, tag_value};
use serde::{Deserialize, Serialize};

fn now_secs() -> u64 {
    Timestamp::now().as_secs()
}
/// P2P order event kind (addressable)
/// Note: Kind::PeerToPeerOrder is also available in nostr-sdk
pub const KIND_P2P_ORDER: u16 = 38383;
/// Order type: buy or sell
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OrderType {
    #[default]
    Buy,
    Sell,
}
impl OrderType {
    pub fn as_str(&self) -> &'static str {
        match self {
            OrderType::Buy => "buy",
            OrderType::Sell => "sell",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "buy" => Some(OrderType::Buy),
            "sell" => Some(OrderType::Sell),
            _ => None,
        }
    }
}
impl std::fmt::Display for OrderType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Order status from NIP-69
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum OrderStatus {
    #[default]
    Pending,
    Canceled,
    #[serde(rename = "in-progress")]
    InProgress,
    Success,
    Expired,
    #[serde(rename = "completed-by-admin")]
    CompletedByAdmin,
    #[serde(other)]
    Unknown,
}
impl OrderStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            OrderStatus::Pending => "pending",
            OrderStatus::Canceled => "canceled",
            OrderStatus::InProgress => "in-progress",
            OrderStatus::Success => "success",
            OrderStatus::Expired => "expired",
            OrderStatus::CompletedByAdmin => "completed-by-admin",
            OrderStatus::Unknown => "unknown",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "pending" => Some(OrderStatus::Pending),
            "canceled" | "cancelled" | "canceled-by-admin" | "cooperatively-canceled" => {
                Some(OrderStatus::Canceled)
            }
            "in-progress" | "in_progress" | "inprogress" => Some(OrderStatus::InProgress),
            "success" | "completed" => Some(OrderStatus::Success),
            "completed-by-admin" => Some(OrderStatus::CompletedByAdmin),
            "expired" => Some(OrderStatus::Expired),
            _ => None,
        }
    }
    /// Check if order is active (can be taken)
    pub fn is_active(&self) -> bool {
        matches!(self, OrderStatus::Pending)
    }
    /// Check if order status is terminal on the public order book.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            OrderStatus::Canceled
                | OrderStatus::Success
                | OrderStatus::Expired
                | OrderStatus::CompletedByAdmin
        )
    }
}
impl std::fmt::Display for OrderStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Network type
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    #[default]
    Mainnet,
    Testnet,
    Signet,
    Regtest,
}
impl Network {
    pub fn as_str(&self) -> &'static str {
        match self {
            Network::Mainnet => "mainnet",
            Network::Testnet => "testnet",
            Network::Signet => "signet",
            Network::Regtest => "regtest",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        let lower = s.to_lowercase();
        let first = lower.split(',').next()?.trim();
        match first {
            "mainnet" | "main" | "bitcoin" => Some(Network::Mainnet),
            "testnet" | "test" | "testnet3" | "testnet4" => Some(Network::Testnet),
            "signet" => Some(Network::Signet),
            "regtest" => Some(Network::Regtest),
            _ => None,
        }
    }
}
impl std::fmt::Display for Network {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Layer for the trade
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    #[default]
    Lightning,
    Onchain,
    Liquid,
    Cashu,
}
impl Layer {
    pub fn as_str(&self) -> &'static str {
        match self {
            Layer::Lightning => "lightning",
            Layer::Onchain => "onchain",
            Layer::Liquid => "liquid",
            Layer::Cashu => "cashu",
        }
    }
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "lightning" | "ln" => Some(Layer::Lightning),
            "onchain" | "on-chain" | "mainchain" => Some(Layer::Onchain),
            "liquid" | "lbtc" => Some(Layer::Liquid),
            "cashu" | "ecash" => Some(Layer::Cashu),
            _ => None,
        }
    }
}
impl std::fmt::Display for Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}
/// Fiat amount - can be fixed or a range
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FiatAmount {
    Fixed(f64),
    Range { min: f64, max: f64 },
}
/// Format a numeric fiat/XSL amount without discarding meaningful fractional digits (`L1`):
/// whole numbers render cleanly (`100`), while fractional values preserve up to 4
/// significant decimal places with trailing zeros stripped (`12.5`, `0.0025`).
fn format_fiat_number(amt: f64) -> String {
    if !amt.is_finite() {
        return "0".to_string();
    }
    if (amt - amt.round()).abs() < 1e-6 {
        return format!("{:.0}", amt.round());
    }
    let formatted = format!("{amt:.4}");
    formatted
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

impl FiatAmount {
    /// Display the fiat amount with currency
    pub fn display(&self, currency: &str) -> String {
        match self {
            FiatAmount::Fixed(amt) => format!("{} {}", format_fiat_number(*amt), currency),
            FiatAmount::Range { min, max } => {
                format!(
                    "{}-{} {}",
                    format_fiat_number(*min),
                    format_fiat_number(*max),
                    currency
                )
            }
        }
    }
    /// Check if this fiat amount overlaps with a filter range
    #[allow(dead_code)]
    pub fn overlaps(&self, filter_amount: f64, threshold: f64) -> bool {
        let filter_min = filter_amount * (1.0 - threshold);
        let filter_max = filter_amount * (1.0 + threshold);
        let (self_min, self_max) = match self {
            FiatAmount::Fixed(amt) => (*amt, *amt),
            FiatAmount::Range { min, max } => (*min, *max),
        };
        filter_min.max(self_min) <= filter_max.min(self_max)
    }
}
impl Default for FiatAmount {
    fn default() -> Self {
        FiatAmount::Fixed(0.0)
    }
}
/// Maker rating structure (parsed from JSON in rating tag)
///
/// The Mostro daemon publishes rating on kind 38383 order events as:
/// `["rating",{"total_reviews":N,"total_rating":F,"days":D}]`
///
/// The mostro-core library publishes rating on kind 38384 events as
/// individual tags, or as a flat JSON object. We handle all formats.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rating {
    pub total_reviews: u32,
    pub total_rating: f64,
    #[serde(default)]
    pub last_rating: u32,
    #[serde(default)]
    pub max_rate: u32,
    #[serde(default)]
    pub min_rate: u32,
    #[serde(default)]
    pub days: u64,
    /// Unix timestamp of user's first completed trade (if provided by daemon).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
}
impl Rating {
    /// Return the average rating.
    ///
    /// The daemon's `total_rating` field is already a weighted average
    /// (not a cumulative sum), so we return it directly.
    pub fn average(&self) -> f64 {
        if self.total_reviews == 0 {
            0.0
        } else {
            self.total_rating
        }
    }

    /// Parse rating from a JSON string.
    ///
    /// Handles three formats:
    /// 1. Daemon order-event format: `["rating",{"total_reviews":N,"total_rating":F,"days":D}]`
    /// 2. Flat object format: `{"total_reviews":N,"total_rating":F,...}`
    /// 3. Empty object `"{}"` → returns None
    pub fn from_json(json_str: &str) -> Option<Self> {
        if json_str == "{}" || json_str.is_empty() {
            return None;
        }
        let val: serde_json::Value = serde_json::from_str(json_str).ok()?;
        match val {
            serde_json::Value::Array(arr) if arr.len() >= 2 => {
                let inner = arr.get(1)?;
                serde_json::from_value(inner.clone()).ok()
            }
            serde_json::Value::Object(_) => serde_json::from_value(val).ok(),
            _ => None,
        }
    }
}
/// P2P Order parsed from a Kind 38383 event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct P2POrder {
    /// Unique order ID (d-tag)
    pub order_id: String,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// NIP-19 naddr for this order
    pub naddr: String,
    /// Coordinate string: "38383:pubkey:d-tag"
    pub coordinate: String,
    /// Created timestamp
    pub created_at: u64,
    /// Order type: buy or sell
    pub order_type: OrderType,
    /// Fiat currency (ISO 4217 code)
    pub currency: String,
    /// Order status
    pub status: OrderStatus,
    /// Bitcoin amount in satoshis (0 = market rate)
    pub amount_sats: u64,
    /// Fiat amount (fixed or range)
    pub fiat_amount: FiatAmount,
    /// Premium percentage (e.g., 5.0 for +5%)
    pub premium: Option<f64>,
    /// Payment methods accepted
    pub payment_methods: Vec<String>,
    /// Network: mainnet, testnet, signet
    pub network: Network,
    /// Layer: lightning, onchain, liquid
    pub layer: Layer,
    /// Platform that created the order (y tag)
    pub platform: Option<String>,
    /// Source URL for the order
    pub source: Option<String>,
    /// Maker's display name
    pub maker_name: Option<String>,
    /// Maker's rating
    pub rating: Option<Rating>,
    /// Geohash for F2F trades
    pub geohash: Option<String>,
    /// Bond percentage (e.g., 3 for 3%)
    pub bond: Option<f64>,
    /// When the pending order expires (status should change to expired)
    pub expires_at: Option<u64>,
    /// When the relay should delete the event (NIP-40)
    pub expiration: Option<u64>,
    /// Optional `published_at` tag (unix timestamp) from NIP-69 / `mostro 0.20.5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<u64>,
    /// Optional `cashu_mint_url` tag when order uses Cashu 2-of-3 escrow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cashu_mint_url: Option<String>,
    /// Optional daemon instance name from `y` tag's third element (`["y", "mostro", "<name>"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_name: Option<String>,
}
impl P2POrder {
    /// Deterministic check for whether order has expired at `now_secs`.
    pub fn is_expired_at(&self, now: u64) -> bool {
        if let Some(expires_at) = self.expires_at {
            now >= expires_at
        } else {
            self.status == OrderStatus::Expired
        }
    }
    /// Check if order has expired based on expires_at timestamp
    pub fn is_expired(&self) -> bool {
        self.is_expired_at(now_secs())
    }
    /// Deterministic check for whether order is active and takeable at `now_secs`.
    pub fn is_active_at(&self, now: u64) -> bool {
        !self.is_expired_at(now) && self.status.is_active()
    }
    /// Check if order is still active and can be taken
    pub fn is_active(&self) -> bool {
        self.is_active_at(now_secs())
    }
    /// Deterministic remaining seconds until expiration at `now_secs`.
    pub fn time_remaining_at(&self, now: u64) -> Option<u64> {
        let expires = self.expires_at?;
        if expires > now {
            Some(expires - now)
        } else {
            None
        }
    }
    /// Get time remaining until expiration (in seconds).
    /// Returns `None` once expired so callers display `"Expired"` instead of `"Expires in 0s"`.
    pub fn time_remaining(&self) -> Option<u64> {
        self.time_remaining_at(now_secs())
    }
    /// Calculate satoshis at current rate (for premium-based orders).
    /// Matches `mostro/src/util.rs:83-90`: `sats = (fiat / price) * 1e8 * (1 - premium / 100)`.
    pub fn calc_sats_at_rate(&self, exchange_rate: f64) -> u64 {
        if self.amount_sats > 0 {
            return self.amount_sats;
        }
        if exchange_rate <= 0.0 || !exchange_rate.is_finite() {
            return 0;
        }
        let fiat = match &self.fiat_amount {
            FiatAmount::Fixed(amt) => *amt,
            FiatAmount::Range { max, .. } => *max,
        };
        let premium = self.premium.unwrap_or(0.0);
        let mut sats = (fiat / exchange_rate) * 100_000_000.0;
        if premium != 0.0 {
            sats -= (premium / 100.0) * sats;
        }
        if sats.is_finite() && sats > 0.0 {
            sats.round() as u64
        } else {
            0
        }
    }
}
/// Parse a Kind 38383 event into a P2POrder
pub fn parse_p2p_order(event: &Event) -> Result<P2POrder, String> {
    if event.kind.as_u16() != KIND_P2P_ORDER {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_P2P_ORDER,
            event.kind.as_u16()
        ));
    }
    // Validate NIP-69 order tags: `z` must be "order", and `y` must name a
    // non-empty platform (e.g. "mostro", "robosats", "lnp2pbot", "peach").
    let y_tag = event.tags.iter().find(|t| {
        t.kind() == "y"
            && t.as_slice()
                .get(1)
                .is_some_and(|s| !s.trim().is_empty())
    });
    let has_z = event.tags.iter().any(|t| {
        t.kind() == "z"
            && t.as_slice().get(1).map(|s| s.as_str()) == Some("order")
    });
    let Some(y_tag) = y_tag else {
        return Err("Missing required platform tag: y".to_string());
    };
    if !has_z {
        return Err("Missing required tag: z=order".to_string());
    }
    let platform = y_tag.as_slice().get(1).cloned();
    let instance_name = y_tag
        .as_slice()
        .get(2)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let pubkey = event.pubkey.to_hex();
    let order_id = tag_value(event, "d").ok_or("Missing required 'd' tag (order ID)")?;
    let coordinate = format!("{}:{}:{}", KIND_P2P_ORDER, pubkey, order_id);
    let naddr = build_naddr(KIND_P2P_ORDER, &pubkey, &order_id).unwrap_or_default();
    let order_type = tag_value(event, "k")
        .and_then(|s| OrderType::from_str(&s))
        .ok_or("Missing or invalid 'k' tag (order type: buy/sell)")?;
    let currency = tag_value(event, "f").ok_or("Missing required 'f' tag (currency)")?;
    // Never default unrecognized status strings to `Pending`: an unknown or
    // future daemon status must not appear as an active takeable order.
    let status = match tag_value(event, "s") {
        Some(raw) => OrderStatus::from_str(&raw).unwrap_or(OrderStatus::Unknown),
        None => OrderStatus::Unknown,
    };
    let amount_sats = tag_value(event, "amt")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let fiat_amount =
        parse_fiat_amount(event).ok_or("Missing or invalid 'fa' tag (fiat amount)")?;
    let premium = tag_value(event, "premium")
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite());
    let payment_methods = tag_list(event, "pm");
    let network = tag_value(event, "network")
        .and_then(|s| Network::from_str(&s))
        .unwrap_or(Network::Mainnet);
    let layer = tag_value(event, "layer")
        .and_then(|s| Layer::from_str(&s))
        .unwrap_or(Layer::Lightning);
    let source = tag_value(event, "source");
    let maker_name = tag_value(event, "name");
    let rating = tag_value(event, "rating").and_then(|s| Rating::from_json(&s));
    let geohash = tag_value(event, "g");
    let bond = tag_value(event, "bond")
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0);
    let expires_at = tag_value(event, "expires_at").and_then(|s| s.parse::<u64>().ok());
    let expiration = tag_value(event, "expiration").and_then(|s| s.parse::<u64>().ok());
    let published_at = tag_value(event, "published_at").and_then(|s| s.parse::<u64>().ok());
    let cashu_mint_url = tag_value(event, "cashu_mint_url")
        .and_then(|u| nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(&u).ok());
    Ok(P2POrder {
        order_id,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
        order_type,
        currency,
        status,
        amount_sats,
        fiat_amount,
        premium,
        payment_methods,
        network,
        layer,
        platform,
        source,
        maker_name,
        rating,
        geohash,
        bond,
        expires_at,
        expiration,
        published_at,
        cashu_mint_url,
        instance_name,
    })
}
/// Parse fiat amount from fa tag (can be single value or range)
fn parse_fiat_amount(event: &Event) -> Option<FiatAmount> {
    let fa_tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("fa"))?;
    let slice = fa_tag.as_slice();
    if slice.len() >= 3 {
        let min = slice.get(1)?.parse::<f64>().ok()?;
        let max = slice.get(2)?.parse::<f64>().ok()?;
        if !min.is_finite() || !max.is_finite() || min <= 0.0 || max <= 0.0 || min > max {
            return None;
        }
        Some(FiatAmount::Range { min, max })
    } else if slice.len() >= 2 {
        let amount = slice.get(1)?.parse::<f64>().ok()?;
        if !amount.is_finite() || amount <= 0.0 {
            return None;
        }
        Some(FiatAmount::Fixed(amount))
    } else {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_order_type_from_str() {
        assert_eq!(OrderType::from_str("buy"), Some(OrderType::Buy));
        assert_eq!(OrderType::from_str("SELL"), Some(OrderType::Sell));
        assert_eq!(OrderType::from_str("invalid"), None);
    }
    #[test]
    fn test_order_status_from_str() {
        assert_eq!(OrderStatus::from_str("pending"), Some(OrderStatus::Pending));
        assert_eq!(
            OrderStatus::from_str("in-progress"),
            Some(OrderStatus::InProgress)
        );
        assert_eq!(
            OrderStatus::from_str("cancelled"),
            Some(OrderStatus::Canceled)
        );
    }
    #[test]
    fn test_fiat_amount_display() {
        let fixed = FiatAmount::Fixed(100.0);
        assert_eq!(fixed.display("USD"), "100 USD");
        let fractional = FiatAmount::Fixed(12.50);
        assert_eq!(fractional.display("XSL"), "12.5 XSL");
        let small_xsl = FiatAmount::Fixed(0.0025);
        assert_eq!(small_xsl.display("XSL"), "0.0025 XSL");
        let range = FiatAmount::Range {
            min: 50.0,
            max: 200.0,
        };
        assert_eq!(range.display("EUR"), "50-200 EUR");
        let frac_range = FiatAmount::Range {
            min: 1.25,
            max: 5.5,
        };
        assert_eq!(frac_range.display("XSL"), "1.25-5.5 XSL");
    }
    #[test]
    fn test_fiat_amount_overlaps() {
        let fixed = FiatAmount::Fixed(100.0);
        assert!(fixed.overlaps(100.0, 0.1));
        assert!(fixed.overlaps(95.0, 0.1));
        assert!(!fixed.overlaps(50.0, 0.1));
        let range = FiatAmount::Range {
            min: 50.0,
            max: 150.0,
        };
        assert!(range.overlaps(100.0, 0.1));
        assert!(range.overlaps(45.0, 0.2));
        assert!(!range.overlaps(200.0, 0.1));
    }
    #[test]
    fn test_rating_average() {
        let rating = Rating {
            total_reviews: 10,
            total_rating: 4.5,
            last_rating: 5,
            max_rate: 5,
            min_rate: 1,
            days: 30,
            since: None,
        };
        assert!((rating.average() - 4.5).abs() < f64::EPSILON);
    }
    #[test]
    fn test_rating_from_json_daemon_array_format() {
        let json = r#"["rating",{"total_reviews":42,"total_rating":3.8,"days":15}]"#;
        let rating = Rating::from_json(json).expect("should parse daemon array format");
        assert_eq!(rating.total_reviews, 42);
        assert!((rating.total_rating - 3.8).abs() < f64::EPSILON);
        assert_eq!(rating.days, 15);
        assert_eq!(rating.last_rating, 0);
        assert_eq!(rating.max_rate, 0);
        assert_eq!(rating.min_rate, 0);
    }
    #[test]
    fn test_rating_from_json_flat_object_format() {
        let json = r#"{"total_reviews":10,"total_rating":4.5,"last_rating":5,"max_rate":5,"min_rate":1,"days":30}"#;
        let rating = Rating::from_json(json).expect("should parse flat object format");
        assert_eq!(rating.total_reviews, 10);
        assert_eq!(rating.last_rating, 5);
        assert_eq!(rating.max_rate, 5);
        assert_eq!(rating.min_rate, 1);
        assert_eq!(rating.days, 30);
    }
    #[test]
    fn test_rating_from_json_empty_object_returns_none() {
        assert_eq!(Rating::from_json("{}"), None);
        assert_eq!(Rating::from_json(""), None);
    }
    #[test]
    fn test_layer_from_str() {
        assert_eq!(Layer::from_str("lightning"), Some(Layer::Lightning));
        assert_eq!(Layer::from_str("ln"), Some(Layer::Lightning));
        assert_eq!(Layer::from_str("onchain"), Some(Layer::Onchain));
        assert_eq!(Layer::from_str("liquid"), Some(Layer::Liquid));
    }
    #[test]
    fn test_network_from_str() {
        assert_eq!(Network::from_str("mainnet"), Some(Network::Mainnet));
        assert_eq!(Network::from_str("testnet"), Some(Network::Testnet));
        assert_eq!(Network::from_str("signet"), Some(Network::Signet));
        assert_eq!(Network::from_str("regtest"), Some(Network::Regtest));
    }

    #[test]
    fn test_order_status_completed_by_admin_and_unknown_never_pending() {
        assert_eq!(
            OrderStatus::from_str("completed-by-admin"),
            Some(OrderStatus::CompletedByAdmin)
        );
        assert!(OrderStatus::CompletedByAdmin.is_terminal());
        assert_eq!(
            OrderStatus::from_str("brand-new-daemon-status"),
            None
        );
        assert_ne!(
            OrderStatus::from_str("brand-new-daemon-status"),
            Some(OrderStatus::Pending)
        );
        assert!(!OrderStatus::Unknown.is_terminal());
    }

    #[test]
    fn test_time_remaining_returns_none_when_expired() {
        let order = P2POrder {
            event_id: String::new(),
            pubkey: String::new(),
            naddr: String::new(),
            coordinate: String::new(),
            order_id: "ord-1".to_string(),
            order_type: OrderType::Sell,
            currency: "USD".to_string(),
            status: OrderStatus::Pending,
            amount_sats: 100_000,
            fiat_amount: FiatAmount::Fixed(100.0),
            payment_methods: vec!["Wise".to_string()],
            premium: Some(1.0),
            source: None,
            network: Network::Mainnet,
            layer: Layer::Lightning,
            maker_name: None,
            geohash: None,
            bond: None,
            expires_at: Some(1), // Long expired unix timestamp
            expiration: None,
            platform: Some("mostro".to_string()),
            instance_name: None,
            cashu_mint_url: None,
            published_at: None,
            rating: None,
            created_at: 1,
        };
        assert_eq!(order.time_remaining(), None);
    }

    #[test]
    fn test_parse_p2p_order_accepts_non_mostro_platforms() {
        use nostr::prelude::*;
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(38383), "")
            .tags([
                Tag::identifier("robosats-ord-1"),
                Tag::parse(["k", "sell"]).unwrap(),
                Tag::parse(["f", "EUR"]).unwrap(),
                Tag::parse(["s", "pending"]).unwrap(),
                Tag::parse(["z", "order"]).unwrap(),
                Tag::parse(["y", "robosats"]).unwrap(),
                Tag::parse(["fa", "100"]).unwrap(),
                Tag::parse(["pm", "SEPA"]).unwrap(),
                Tag::parse(["amt", "0"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_p2p_order(&event).expect("non-mostro y platform must be accepted");
        assert_eq!(parsed.platform.as_deref(), Some("robosats"));
        assert_eq!(parsed.status, OrderStatus::Pending);

        // Unknown wire status parses as OrderStatus::Unknown (never Pending).
        let unknown_status_event = EventBuilder::new(Kind::Custom(38383), "")
            .tags([
                Tag::identifier("robosats-ord-2"),
                Tag::parse(["k", "sell"]).unwrap(),
                Tag::parse(["f", "EUR"]).unwrap(),
                Tag::parse(["s", "future-status"]).unwrap(),
                Tag::parse(["z", "order"]).unwrap(),
                Tag::parse(["y", "robosats"]).unwrap(),
                Tag::parse(["fa", "100"]).unwrap(),
                Tag::parse(["pm", "SEPA"]).unwrap(),
                Tag::parse(["amt", "0"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed_unknown = parse_p2p_order(&unknown_status_event).unwrap();
        assert_eq!(parsed_unknown.status, OrderStatus::Unknown);
    }

    #[test]
    fn test_parse_p2p_order_rejects_nan_infinity_and_reversed_ranges() {
        use nostr::prelude::*;
        let keys = Keys::generate();
        let make = |fa: Vec<&str>, extra: Option<(&str, &str)>| {
            let mut b = EventBuilder::new(Kind::Custom(38383), "").tags([
                Tag::identifier("bad-ord"),
                Tag::parse(["k", "sell"]).unwrap(),
                Tag::parse(["f", "USD"]).unwrap(),
                Tag::parse(["s", "pending"]).unwrap(),
                Tag::parse(["z", "order"]).unwrap(),
                Tag::parse(["y", "mostro"]).unwrap(),
                Tag::parse(fa).unwrap(),
                Tag::parse(["pm", "Strike"]).unwrap(),
                Tag::parse(["amt", "0"]).unwrap(),
            ]);
            if let Some((k, v)) = extra {
                b = b.tag(Tag::parse([k, v]).unwrap());
            }
            b.finalize(&keys).unwrap()
        };

        assert!(parse_p2p_order(&make(vec!["fa", "NaN"], None)).is_err());
        assert!(parse_p2p_order(&make(vec!["fa", "inf"], None)).is_err());
        assert!(parse_p2p_order(&make(vec!["fa", "-50"], None)).is_err());
        assert!(parse_p2p_order(&make(vec!["fa", "200", "100"], None)).is_err());

        // Non-finite premium / bond tags are dropped rather than poisoning sorts with NaN (`C8`).
        let with_nan_prem = parse_p2p_order(&make(vec!["fa", "100"], Some(("premium", "NaN"))))
            .expect("order with NaN premium tag parses with premium=None");
        assert_eq!(with_nan_prem.premium, None);

        let with_inf_bond = parse_p2p_order(&make(vec!["fa", "100"], Some(("bond", "inf"))))
            .expect("order with inf bond tag parses with bond=None");
        assert_eq!(with_inf_bond.bond, None);

        // Untrusted cashu_mint_url tags are canonicalized and SSRF/non-public URLs are dropped.
        let good_mint = parse_p2p_order(&make(
            vec!["fa", "100"],
            Some(("cashu_mint_url", "HTTPS://Mint.Example.com:443/")),
        ))
        .unwrap();
        assert_eq!(
            good_mint.cashu_mint_url.as_deref(),
            Some("https://mint.example.com")
        );
        for bad_mint in [
            "http://127.0.0.1:3338",
            "https://169.254.169.254/latest",
            "https://10.0.0.1/",
            "http://mint.example.com",
        ] {
            let parsed = parse_p2p_order(&make(
                vec!["fa", "100"],
                Some(("cashu_mint_url", bad_mint)),
            ))
            .unwrap();
            assert_eq!(
                parsed.cashu_mint_url, None,
                "untrusted mint {bad_mint} must be dropped"
            );
        }
    }
}
