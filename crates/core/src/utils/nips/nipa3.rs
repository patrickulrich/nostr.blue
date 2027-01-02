//! NIP-A3 payment targets: `payto` tags on replaceable kind 10133 events.
//!
//! Wire format (NIP-A3): each target is a `["payto", "<type>", "<address>"]`
//! tag. Types are lowercase; this module canonicalizes common ticker aliases
//! (e.g. `btc` → `bitcoin`, `lnurl` → `lightning`, `cashapp` → `cashme`)
//! so events published by different producers render consistently.
//!
//! Rendering policy: prefer a native scheme when one is broadly deployed
//! (`bitcoin:`, `monero:`, …), use the payment page for custodial handles
//! (`https://cash.app/$…`), and fall back to the RFC-8905 `payto://<type>/<address>`
//! URI for unknown types. Silent-payment codes (BIP-352) have no registered
//! scheme and are shared by copying / QR of the raw code.
//!
//! Parsing is permissive: unknown types are kept and rendered generically
//! (the NIP's own example renders an unrecognized type), and every declared
//! target is kept — deduplication only removes exact duplicates.
use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client;
use nostr_sdk::prelude::*;
use std::str::FromStr;
use std::time::Duration;

/// Replaceable kind declaring a user's payment targets (NIP-A3).
pub const KIND_PAYMENT_TARGETS: u16 = 10133;

const PAYTO_TAG: &str = "payto";
const ALT_TEXT: &str = "Declares payment addresses (NIP-A3 payto targets)";

/// A single parsed `payto` target.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PayToTarget {
    /// Canonical lowercase payment type (e.g. `bitcoin`, `cashme`) or a
    /// trimmed lowercase unknown type.
    pub payto_type: String,
    /// The address / handle / lightning address.
    pub address: String,
}

/// How a target is consumed by the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderKind {
    /// Lightning-family: routes through the existing zap / LNURL flow.
    NativeLightning,
    /// On-chain bitcoin: `bitcoin:` URI with QR + copy.
    NativeBitcoin,
    /// Everything else: QR + copy + native-scheme or payment-page handoff.
    Generic,
}

/// Static metadata for a canonical NIP-A3 payment type.
pub struct PayToMethodDef {
    pub type_key: &'static str,
    pub label: &'static str,
    pub ticker: &'static str,
    pub render: RenderKind,
    pub placeholder: &'static str,
}

impl PayToMethodDef {
    /// Preferred clickable URI for an address of this type, if any.
    ///
    /// Strictly validates `address` before interpolating into any payment URI so
    /// untrusted Kind 10133 events cannot smuggle query parameters (`?`/`#`/`&`),
    /// path traversals, control characters, or invalid addresses into external
    /// wallet handlers.
    pub fn uri(&self, address: &str) -> Option<String> {
        let addr = address.trim();
        if addr.is_empty() || addr.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return None;
        }
        if !self.validate(addr) {
            return None;
        }
        match self.type_key {
            "bitcoin" => Some(format!("bitcoin:{addr}")),
            "lightning" => Some(format!("lightning:{addr}")),
            "monero" => Some(format!("monero:{addr}")),
            "ethereum" => Some(format!("ethereum:{addr}")),
            "litecoin" => Some(format!("litecoin:{addr}")),
            "zcash" => Some(format!("zcash:{addr}")),
            "nano" => Some(format!("nano:{addr}")),
            "solana" => Some(format!("solana:{addr}")),
            "scruple" => Some(format!("scruple:{}", addr.to_ascii_lowercase())),
            "bitcoincash" => nostrblue_protocol::bch_tips::normalize_cashaddr(addr).ok(),
            "cashme" => {
                let handle = strip_handle(addr);
                Some(format!("https://cash.app/${handle}"))
            }
            "venmo" => {
                let handle = strip_handle(addr);
                Some(format!("https://venmo.com/{handle}"))
            }
            "paypal" => {
                let handle = strip_handle(addr);
                Some(format!("https://paypal.me/{handle}"))
            }
            "revolut" => {
                let handle = strip_handle(addr);
                Some(format!("https://revolut.me/{handle}"))
            }
            // Silent-payment codes (BIP-352) and DNS human-readable names (BIP-353)
            // have no registered single-address URI scheme (`bitcoin:<user@domain>`
            // is invalid BIP-21); they are consumed by copying/scanning or DNS lookup.
            "bip352" | "bip353" => None,
            _ => None,
        }
    }

    /// Soft validation for the editor. Unknown/custom types accept any
    /// non-empty value.
    pub fn validate(&self, address: &str) -> bool {
        let addr = address.trim();
        if addr.is_empty() {
            return false;
        }
        match self.type_key {
            "bitcoin" => is_bitcoin_address(addr),
            "lightning" => is_lightning_authority(addr),
            "monero" => is_monero_address(addr),
            "ethereum" => is_evm_address(addr),
            "litecoin" => is_litecoin_address(addr),
            "zcash" => is_zcash_address(addr),
            "nano" => is_nano_address(addr),
            "solana" => is_solana_address(addr),
            "scruple" => nostrblue_protocol::scruple_tips::is_valid_scruple_l1_address(addr),
            "bitcoincash" => nostrblue_protocol::bch_tips::is_valid_cashaddr(addr),
            "cashme" | "venmo" | "paypal" | "revolut" => is_payment_handle(addr),
            "bip352" => is_silent_payment_code(addr),
            "bip353" => is_handle_domain(addr),
            _ => true,
        }
    }
}

/// Canonical payment types from the NIP-A3 "commonly used" table.
pub const PAYMENT_METHODS: &[PayToMethodDef] = &[
    PayToMethodDef { type_key: "bitcoin", label: "Bitcoin", ticker: "BTC", render: RenderKind::NativeBitcoin, placeholder: "bc1… or sp1…" },
    PayToMethodDef { type_key: "lightning", label: "Lightning", ticker: "LBTC", render: RenderKind::NativeLightning, placeholder: "you@walletofsatoshi.com" },
    PayToMethodDef { type_key: "monero", label: "Monero", ticker: "XMR", render: RenderKind::Generic, placeholder: "4… (Monero address)" },
    PayToMethodDef { type_key: "ethereum", label: "Ethereum", ticker: "ETH", render: RenderKind::Generic, placeholder: "0x… (Ethereum address)" },
    PayToMethodDef { type_key: "litecoin", label: "Litecoin", ticker: "LTC", render: RenderKind::Generic, placeholder: "ltc1… / L… (Litecoin address)" },
    PayToMethodDef { type_key: "zcash", label: "Zcash", ticker: "ZEC", render: RenderKind::Generic, placeholder: "zs1… / u1… (Zcash address)" },
    PayToMethodDef { type_key: "nano", label: "Nano", ticker: "XNO", render: RenderKind::Generic, placeholder: "nano_… (Nano address)" },
    PayToMethodDef { type_key: "solana", label: "Solana", ticker: "SOL", render: RenderKind::Generic, placeholder: "Base58 Solana address" },
    PayToMethodDef { type_key: "scruple", label: "Scruple", ticker: "XSL", render: RenderKind::Generic, placeholder: "xsl1p… (Scruple L1 address)" },
    PayToMethodDef { type_key: "bitcoincash", label: "Bitcoin Cash", ticker: "BCH", render: RenderKind::Generic, placeholder: "bitcoincash:q…" },
    PayToMethodDef { type_key: "cashme", label: "Cash App", ticker: "Cash App", render: RenderKind::Generic, placeholder: "$cashtag" },
    PayToMethodDef { type_key: "venmo", label: "Venmo", ticker: "Venmo", render: RenderKind::Generic, placeholder: "@username" },
    PayToMethodDef { type_key: "paypal", label: "PayPal", ticker: "PayPal", render: RenderKind::Generic, placeholder: "PayPal.me username" },
    PayToMethodDef { type_key: "revolut", label: "Revolut", ticker: "Revolut", render: RenderKind::Generic, placeholder: "@revtag" },
    PayToMethodDef { type_key: "bip352", label: "Silent Payments", ticker: "BIP-352", render: RenderKind::Generic, placeholder: "sp1… (silent payment code)" },
    PayToMethodDef { type_key: "bip353", label: "Bitcoin DNS", ticker: "BIP-353", render: RenderKind::Generic, placeholder: "you@domain.tld" },
];

/// Map common ticker aliases and alternate spellings to canonical types.
fn canonical_alias(type_str: &str) -> Option<&'static str> {
    match type_str {
        "btc" | "onchain" => Some("bitcoin"),
        "ln" | "lnurl" => Some("lightning"),
        "eth" => Some("ethereum"),
        "xmr" => Some("monero"),
        "ltc" => Some("litecoin"),
        "zec" => Some("zcash"),
        "xno" | "xrb" => Some("nano"),
        "sol" => Some("solana"),
        "xsl" => Some("scruple"),
        "bch" => Some("bitcoincash"),
        "cashapp" => Some("cashme"),
        "sp" | "silentpayments" => Some("bip352"),
        "bip353" | "dns" => Some("bip353"),
        _ => None,
    }
}

/// Resolve a canonical method definition for a type string (canonical or alias).
pub fn method_for(type_str: &str) -> Option<&'static PayToMethodDef> {
    PAYMENT_METHODS
        .iter()
        .find(|m| m.type_key == type_str)
        .or_else(|| canonical_alias(type_str).and_then(|c| PAYMENT_METHODS.iter().find(|m| m.type_key == c)))
}

/// Normalize a raw type: trim, lowercase, canonicalize aliases.
pub fn normalize_type(raw: &str) -> String {
    let trimmed = raw.trim().to_lowercase();
    canonical_alias(&trimmed).unwrap_or(&trimmed).to_string()
}

/// Parse the `payto` tags of a kind 10133 event into targets.
///
/// Permissive: keeps unknown types (rendered generically) and every declared
/// target; deduplicates exact `(canonical type, address)` pairs. Output is
/// ordered by the canonical registry first, then unknown types in first-seen
/// order, for stable rendering.
pub fn parse_payto_targets(event: &Event) -> Vec<PayToTarget> {
    if event.kind.as_u16() != KIND_PAYMENT_TARGETS {
        return Vec::new();
    }
    let mut canonical: Vec<PayToTarget> = Vec::new();
    let mut unknown: Vec<PayToTarget> = Vec::new();
    for tag in event.tags.iter() {
        let values = tag.as_slice();
        if values.first().map(|s| s.as_str()) != Some(PAYTO_TAG) {
            continue;
        }
        let (Some(raw_type), Some(raw_address)) = (values.get(1), values.get(2)) else {
            continue;
        };
        let payto_type = normalize_type(raw_type);
        let address = raw_address.trim().to_string();
        if payto_type.is_empty() || address.is_empty() {
            continue;
        }
        let target = PayToTarget { payto_type, address };
        let bucket = if method_for(&target.payto_type).is_some() {
            &mut canonical
        } else {
            &mut unknown
        };
        if !bucket.contains(&target) {
            bucket.push(target);
        }
    }
    canonical.sort_compact_by_key(|t| {
        PAYMENT_METHODS
            .iter()
            .position(|m| m.type_key == t.payto_type)
            .unwrap_or(usize::MAX)
    });
    canonical.extend(unknown);
    canonical
}

/// RFC-8905 fallback URI for unknown types, hardened for hostile events:
/// the type must be a lowercase token (`^[a-z0-9][a-z0-9-]*$`), the address
/// is percent-encoded (raw interpolation would hand spaces, `?`/`#`/`/`
/// metacharacters and control bytes to OS URI handlers), and oversized
/// inputs are rejected. `None` makes the chip copy/QR-only.
fn fallback_payto_uri(payto_type: &str, address: &str) -> Option<String> {
    const MAX_TYPE_BYTES: usize = 32;
    const MAX_ADDRESS_BYTES: usize = 512;
    if payto_type.is_empty() || payto_type.len() > MAX_TYPE_BYTES {
        return None;
    }
    let first_alnum = payto_type
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let charset_ok = payto_type
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !first_alnum || !charset_ok || payto_type.ends_with('-') {
        return None;
    }
    let addr = address.trim();
    if addr.is_empty()
        || addr.len() > MAX_ADDRESS_BYTES
        || addr.chars().any(|c| c.is_control())
    {
        return None;
    }
    Some(format!(
        "payto://{payto_type}/{}",
        urlencoding::encode(addr)
    ))
}

/// Preferred clickable URI for a target, honoring the per-type policy.
/// `None` for types without a usable scheme (QR / copy show the raw address).
pub fn uri_for(target: &PayToTarget) -> Option<String> {
    if let Some(method) = method_for(&target.payto_type) {
        return method.uri(&target.address);
    }
    // RFC-8905 fallback for unknown types (validated + percent-encoded).
    fallback_payto_uri(&target.payto_type, &target.address)
}

/// Display label: canonical label, or the type capitalized.
pub fn label_for(target: &PayToTarget) -> String {
    method_for(&target.payto_type)
        .map(|m| m.label.to_string())
        .unwrap_or_else(|| {
            let mut chars = target.payto_type.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Pay".to_string(),
            }
        })
}

/// Render kind for a target (generic for unknown types).
pub fn render_kind_for(target: &PayToTarget) -> RenderKind {
    method_for(&target.payto_type)
        .map(|m| m.render)
        .unwrap_or(RenderKind::Generic)
}

/// Short display form: handles and short values shown as-is, long addresses
/// truncated to `first8…last4`. Truncation snaps to char boundaries — the
/// address comes from untrusted kind-10133 events and byte-slicing
/// multibyte content would panic the render path.
pub fn short_address(address: &str) -> String {
    if address.contains('@') || address.contains('/') || address.len() <= 18 {
        return address.to_string();
    }
    let prefix_len = address
        .char_indices()
        .take_while(|(i, _)| *i < 8)
        .map(|(i, c)| i + c.len_utf8())
        .last()
        .unwrap_or(0);
    let mut suffix_start = address.len().saturating_sub(4);
    while suffix_start < address.len() && !address.is_char_boundary(suffix_start) {
        suffix_start += 1;
    }
    format!("{}…{}", &address[..prefix_len], &address[suffix_start..])
}

/// Build a kind 10133 event builder from targets, preserving any unrelated
/// tags and content from a previous version (read-modify-write).
pub fn build_payto_event(targets: &[PayToTarget], previous: Option<&Event>) -> EventBuilder {
    let mut tags: Vec<Tag> = previous
        .map(|prev| {
            prev.tags
                .iter()
                .filter(|tag| {
                    let name = tag.as_slice().first().map(|s| s.as_str()).unwrap_or("");
                    name != PAYTO_TAG && name != "alt"
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    for target in targets {
        tags.push(Tag::custom(PAYTO_TAG,
            vec![target.payto_type.clone(), target.address.clone()],
        ));
    }
    tags.push(Tag::custom("alt",
        vec![ALT_TEXT.to_string()],
    ));
    let content = previous.map(|prev| prev.content.as_str()).unwrap_or("");
    EventBuilder::new(Kind::Custom(KIND_PAYMENT_TARGETS), content).tags(tags)
}

/// Merge a single `(payto_type, address)` target into an existing target list,
/// normalizing ticker aliases (`xsl` -> `scruple`, `bch` -> `bitcoincash`),
/// replacing any prior entry of the same canonical type, and preserving every
/// other payment target untouched.
pub fn merge_payment_target(
    mut targets: Vec<PayToTarget>,
    payto_type: &str,
    address: &str,
) -> Vec<PayToTarget> {
    let canonical_type = normalize_type(payto_type);
    let clean_addr = address.trim().to_string();
    if canonical_type.is_empty() || clean_addr.is_empty() {
        return targets;
    }
    targets.retain(|t| normalize_type(&t.payto_type) != canonical_type);
    targets.push(PayToTarget {
        payto_type: canonical_type,
        address: clean_addr,
    });
    targets
}

/// Publish the signed-in user's payment targets (kind 10133) through the
/// publish queue and advertise to DISCOVERY indexers. The replaceable kind
/// coalesces with any queued version. Returns the event id.
pub async fn publish_payment_targets(targets: Vec<PayToTarget>) -> Result<String, String> {
    let (prev, _) = fetch_own_payment_targets_event_with_status().await;
    publish_payment_targets_with_prev(targets, prev.as_ref()).await
}

async fn publish_payment_targets_with_prev(
    targets: Vec<PayToTarget>,
    prev: Option<&Event>,
) -> Result<String, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !nostr_client::has_signer() {
        return Err("No signer available".to_string());
    }

    let builder = build_payto_event(&targets, prev);

    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other(
            "payment_targets".to_string(),
        ),
    )
    .await
    .map_err(|e| format!("Failed to sign payment targets: {e}"))?;
    let event_id = event.id.to_hex();

    // Best-effort advertisement to DISCOVERY indexers so cross-relay senders
    // find updated NIP-A3 targets immediately.
    if let Err(e) = crate::stores::relay::nip65::publish_event_to_indexers(&client, &event).await {
        log::debug!("NIP-A3 kind:10133 indexer advertise warning: {e}");
    }

    Ok(event_id)
}

/// Safe read-modify-write upsert of a single NIP-A3 `payto` target (`kind:10133`)
/// for the signed-in user.
///
/// Queries local DB, DISCOVERY indexers, outbox relays, and the in-memory target
/// cache before modifying; aborts safely when relays are unreachable and no
/// baseline exists so unrelated payment targets can never be wiped.
pub async fn upsert_payment_target(
    payto_type: &str,
    address: &str,
) -> Result<Vec<PayToTarget>, String> {
    nostr_client::get_client().ok_or("Client not initialized")?;
    if !nostr_client::has_signer() {
        return Err("Sign in with a signer to publish payment targets".to_string());
    }
    let pk_hex = crate::stores::auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or("Not authenticated")?;

    let canonical_type = normalize_type(payto_type);
    let clean_addr = address.trim().to_string();
    if canonical_type.is_empty() || clean_addr.is_empty() {
        return Err("Payment target type and address must not be empty".to_string());
    }

    let (existing_ev, remote_ok) = fetch_own_payment_targets_event_with_status().await;
    let cached_targets = crate::stores::payto_targets_cache::peek_targets(&pk_hex);
    if existing_ev.is_none() && cached_targets.is_none() && !remote_ok {
        return Err(
            "Unable to fetch existing NIP-A3 payment targets from relays; aborting to avoid overwriting other payment addresses."
                .to_string(),
        );
    }

    let base_targets: Vec<PayToTarget> = existing_ev
        .as_ref()
        .map(parse_payto_targets)
        .or(cached_targets)
        .unwrap_or_default();
    let merged = merge_payment_target(base_targets, &canonical_type, &clean_addr);
    publish_payment_targets_with_prev(merged.clone(), existing_ev.as_ref()).await?;
    crate::stores::payto_targets_cache::store_targets(pk_hex, merged.clone()).await;
    Ok(merged)
}

/// Fetch the signed-in user's newest verified kind 10133 event across local DB,
/// DISCOVERY indexers, and connected outbox relays, alongside whether at least
/// one remote query succeeded.
async fn fetch_own_payment_targets_event_with_status() -> (Option<Event>, bool) {
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return (None, false);
    };
    let Ok(pubkey) = PublicKey::parse(&pubkey_hex) else {
        return (None, false);
    };
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PAYMENT_TARGETS))
        .author(pubkey)
        .limit(1);

    let mut candidates = Vec::new();
    let mut remote_ok = false;

    if let Some(client) = nostr_client::get_client() {
        if let Ok(local) = client.database().query(filter.clone()).await {
            candidates.extend(local);
        }
        if let Ok(idx) = crate::stores::relay::nip65::fetch_events_from_indexers(
            &client,
            filter.clone(),
            Duration::from_secs(4),
        )
        .await
        {
            remote_ok = true;
            candidates.extend(idx);
        }
    }
    if let Ok(remote) = nostr_client::fetch(
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Discovery,
    )
    .await
    {
        remote_ok = true;
        candidates.extend(remote);
    }

    let newest = candidates
        .into_iter()
        .filter(|e| e.verify().is_ok())
        .max_by_key(|e| e.created_at);
    (newest, remote_ok)
}

// ---------------------------------------------------------------------------
// Address validators (shape checks for the editor)
// ---------------------------------------------------------------------------

fn strip_handle(address: &str) -> &str {
    let trimmed = address.trim();
    trimmed.trim_start_matches(['$', '@'])
}

fn is_bitcoin_address(address: &str) -> bool {
    // Mainnet on-chain address (base58, bech32, bech32m).
    if let Ok(unchecked) = bitcoin::Address::from_str(address)
        && unchecked
            .require_network(bitcoin::Network::Bitcoin)
            .is_ok()
        {
            return true;
        }
    // BIP-352 silent payment codes are also valid bitcoin targets.
    is_silent_payment_code(address)
}

fn is_silent_payment_code(address: &str) -> bool {
    let value = address.trim();
    if value.len() > 200 || !value.to_ascii_lowercase().starts_with("sp1") {
        return false;
    }
    // Mainnet BIP-352 only (`sp1...`); strictly reject testnet (`tsp1...`).
    matches!(
        bech32::decode(value).map(|(hrp, _)| hrp.as_str().to_ascii_lowercase()),
        Ok(hrp) if hrp == "sp"
    )
}

fn is_lightning_authority(address: &str) -> bool {
    let value = address.trim();
    let lowered = value.to_ascii_lowercase();
    if lowered.starts_with("lnurl1") && (11..=1024).contains(&value.len()) {
        // Charset check on the data part (the `1` is the bech32 separator).
        return bech32_charset(&lowered["lnurl1".len()..]);
    }
    is_handle_domain(value)
}

fn is_handle_domain(value: &str) -> bool {
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return false;
    }
    let Ok(canonical_domain) = nostrblue_protocol::validation::validate_public_domain(domain)
    else {
        return false;
    };
    let labels: Vec<&str> = canonical_domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    if labels.iter().any(|label| {
        label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }) {
        return false;
    }
    let tld = labels[labels.len() - 1];
    tld.len() >= 2 && (tld.bytes().all(|b| b.is_ascii_lowercase()) || tld.starts_with("xn--"))
}

fn is_monero_address(address: &str) -> bool {
    let value = address.trim();
    let len = value.len();
    (len == 95 || len == 106)
        && value.starts_with(['4', '8'])
        && value.chars().all(|c| c.is_ascii_alphanumeric() && !matches!(c, '0' | 'O' | 'I' | 'l'))
}

fn is_evm_address(address: &str) -> bool {
    let value = address.trim();
    value.len() == 42
        && value.starts_with("0x")
        && value[2..].chars().all(|c| c.is_ascii_hexdigit())
}

fn is_litecoin_address(address: &str) -> bool {
    let value = address.trim();
    (26..=62).contains(&value.len())
        && (value.starts_with('L')
            || value.starts_with('M')
            || value.starts_with("ltc1"))
        && value.chars().all(|c| c.is_ascii_alphanumeric())
}

fn is_zcash_address(address: &str) -> bool {
    let value = address.trim();
    if value.starts_with("t1") || value.starts_with("t3") {
        return (35..=36).contains(&value.len())
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() && !matches!(c, '0' | 'O' | 'I' | 'l'));
    }
    // Reject mixed-case Bech32/Bech32m strings.
    let has_lower = value.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = value.bytes().any(|b| b.is_ascii_uppercase());
    if has_lower && has_upper {
        return false;
    }
    let lowered = value.to_ascii_lowercase();
    if let Some(rest) = lowered.strip_prefix("zs1") {
        return (70..=90).contains(&lowered.len()) && !rest.is_empty() && bech32_charset(rest);
    }
    // ZIP-316 Unified Addresses (`u1...`) can carry multiple receivers (Orchard + Sapling +
    // transparent) and routinely exceed 140 characters (up to ~512 chars).
    if let Some(rest) = lowered.strip_prefix("u1") {
        return (70..=512).contains(&lowered.len()) && !rest.is_empty() && bech32_charset(rest);
    }
    false
}

fn is_nano_address(address: &str) -> bool {
    let value = address.trim();
    let rest = value
        .strip_prefix("nano_")
        .or_else(|| value.strip_prefix("xrb_"))
        .unwrap_or("");
    // Nano alphabet: 13456789abcdefghijkmnopqrstuwxyz (no 0, 2, l, v).
    rest.len() == 60
        && rest.starts_with(['1', '3'])
        && rest
            .chars()
            .all(|c| matches!(c, '1'|'3'|'4'|'5'|'6'|'7'|'8'|'9'|'a'..='k'|'m'..='u'|'w'..='z'))
}

fn is_solana_address(address: &str) -> bool {
    let value = address.trim();
    (43..=44).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() && !matches!(c, '0' | 'O' | 'I' | 'l'))
}

fn is_payment_handle(address: &str) -> bool {
    let handle = strip_handle(address);
    (1..=64).contains(&handle.len())
        && handle != "."
        && handle != ".."
        && !handle.contains("..")
        && handle
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn bech32_charset(value: &str) -> bool {
    value
        .chars()
        .all(|c| matches!(c.to_ascii_lowercase(), 'p' | 'z' | 'r' | 'y' | '9' | 'x' | '8' | 'g' | 'f' | '2' | 't' | 'v' | 'd' | 'w' | '0' | 's' | '3' | 'j' | 'n' | '5' | '4' | 'k' | 'h' | 'c' | 'e' | '6' | 'm' | 'u' | 'a' | '7' | 'l' | 'q'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed_event(tags: Vec<Tag>, content: &str) -> Event {
        let keys = Keys::generate();
        EventBuilder::new(Kind::Custom(KIND_PAYMENT_TARGETS), content)
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    fn payto(type_str: &str, address: &str) -> Tag {
        Tag::custom(PAYTO_TAG,
            vec![type_str.to_string(), address.to_string()],
        )
    }

    #[test]
    fn parses_payto_tags() {
        let event = signed_event(
            vec![
                payto("bitcoin", "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k"),
                payto("monero", "nano_1dctqbmqxfppo9pswbm6kg9d4s4mbraqn8i4m7ob9gnzz91aurmuho48jx3c"),
            ],
            "",
        );
        let targets = parse_payto_targets(&event);
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0].payto_type, "bitcoin");
        assert_eq!(targets[1].payto_type, "monero");
    }

    #[test]
    fn rejects_other_kinds() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::TextNote, "")
            .tags(vec![payto("bitcoin", "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k")])
            .finalize(&keys)
            .unwrap();
        assert!(parse_payto_targets(&event).is_empty());
    }

    #[test]
    fn canonicalizes_aliases() {
        let event = signed_event(
            vec![
                payto("BTC", "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k"),
                payto("lnurl", "someone@walletofsatoshi.com"),
                payto("cashapp", "$someone"),
            ],
            "",
        );
        let targets = parse_payto_targets(&event);
        assert_eq!(targets[0].payto_type, "bitcoin");
        assert_eq!(targets[1].payto_type, "lightning");
        assert_eq!(targets[2].payto_type, "cashme");
    }

    #[test]
    fn keeps_unknown_types_in_fallback_order() {
        let event = signed_event(
            vec![
                payto("unknowntype", "l7tbta5b9xze6ckkfc99uohzxd009b0r"),
                payto("monero", "4AbCdefGhIjKlmNoPqRsTuVwXyZ1234567890123456789012345678901234567890123456789012345678"),
            ],
            "",
        );
        let targets = parse_payto_targets(&event);
        assert_eq!(targets.len(), 2);
        // Canonical types sort first regardless of tag order.
        assert_eq!(targets[0].payto_type, "monero");
        assert_eq!(targets[1].payto_type, "unknowntype");
        assert_eq!(
            uri_for(&targets[1]).unwrap(),
            "payto://unknowntype/l7tbta5b9xze6ckkfc99uohzxd009b0r"
        );
        assert_eq!(label_for(&targets[1]), "Unknowntype");
    }

    #[test]
    fn dedupes_exact_pairs() {
        let event = signed_event(
            vec![
                payto("bitcoin", "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k"),
                payto("btc", "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k"),
                payto("bitcoin", "1BoatSLRHtKNngkdXEeobR76b53LETtpyT"),
            ],
            "",
        );
        let targets = parse_payto_targets(&event);
        // Alias of the same address dedupes; a different address is kept.
        assert_eq!(targets.len(), 2);
    }

    #[test]
    fn skips_empty_entries() {
        let event = signed_event(
            vec![payto("", "something"), payto("bitcoin", ""), payto("  ", "  ")],
            "",
        );
        assert!(parse_payto_targets(&event).is_empty());
    }

    #[test]
    fn uri_policy_matrix() {
        let bitcoin = PayToTarget { payto_type: "bitcoin".into(), address: "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k".into() };
        assert_eq!(uri_for(&bitcoin).unwrap(), "bitcoin:bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k");
        let ln = PayToTarget { payto_type: "lightning".into(), address: "someone@walletofsatoshi.com".into() };
        assert_eq!(uri_for(&ln).unwrap(), "lightning:someone@walletofsatoshi.com");
        let cash = PayToTarget { payto_type: "cashme".into(), address: "$handle".into() };
        assert_eq!(uri_for(&cash).unwrap(), "https://cash.app/$handle");
        let venmo = PayToTarget { payto_type: "venmo".into(), address: "@user".into() };
        assert_eq!(uri_for(&venmo).unwrap(), "https://venmo.com/user");
        let paypal = PayToTarget { payto_type: "paypal".into(), address: "user".into() };
        assert_eq!(uri_for(&paypal).unwrap(), "https://paypal.me/user");
        let sp = PayToTarget { payto_type: "bip352".into(), address: "sp1q0u2nf...".into() };
        assert!(uri_for(&sp).is_none());
    }

    #[test]
    fn validators() {
        assert!(is_bitcoin_address("bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k"));
        assert!(is_bitcoin_address("1BoatSLRHtKNngkdXEeobR76b53LETtpyT"));
        assert!(!is_bitcoin_address("not-an-address"));
        assert!(is_lightning_authority("someone@walletofsatoshi.com"));
        assert!(is_lightning_authority("LNURL1DP68GURN8GHJ7UM9WFMXJCM99E3K7MF0V9CXJ0M385EKVCENXC6R2C35"));
        assert!(!is_lightning_authority("no-domain"));
        assert!(is_evm_address("0x1234567890abcdef1234567890abcdef12345678"));
        assert!(!is_evm_address("0x123"));
        assert!(is_payment_handle("$valid.handle-1"));
        assert!(!is_payment_handle("has space"));
        assert!(is_nano_address("nano_1dctqbmqxfppo9pswbm6kg9d4s4mbraqn8i4m7ob9gnzz91aurmuho48jx3c"));
        assert!(!is_nano_address("nano_wrong"));
    }

    #[test]
    fn short_address_shapes() {
        assert_eq!(short_address("someone@domain.com"), "someone@domain.com");
        let long = "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k";
        assert_eq!(short_address(long), "bc1qxq66…pg9k");
    }

    #[test]
    fn short_address_multibyte_does_not_panic() {
        // Hostile address: >18 bytes, no '@' or '/', byte offsets 8 and
        // len-4 land mid-char (4-byte emoji / 2-byte é). Must truncate on
        // char boundaries instead of panicking.
        let hostile = "a\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{1F600}\u{e9}\u{e9}\u{e9}\u{e9}";
        let short = short_address(hostile);
        assert!(short.starts_with("a\u{1F600}")); // prefix ≤ 8 bytes, boundary-snapped
        assert!(short.contains('…'));
        // Suffix starts at the first boundary ≥ len-4 (len=29: bytes 25..29 = "éé").
        assert!(short.ends_with("\u{e9}\u{e9}"));

        // Pure-emoji address (every offset 1..3 off a boundary).
        let emoji = "\u{1F600}".repeat(10);
        let short = short_address(&emoji);
        assert!(short.contains('…'));

        // Mixed CJK.
        let cjk = "汉字汉字汉字汉字汉字汉字汉字汉字";
        let _ = short_address(cjk);
    }

    #[test]
    fn fallback_uri_percent_encodes_and_validates() {
        // Plain alphanumeric address passes through unchanged (matches the
        // NIP-A3 example rendering).
        let ok = PayToTarget {
            payto_type: "unknowntype".into(),
            address: "l7tbta5b9xze6ckkfc99uohzxd009b0r".into(),
        };
        assert_eq!(
            uri_for(&ok).unwrap(),
            "payto://unknowntype/l7tbta5b9xze6ckkfc99uohzxd009b0r"
        );
        // Metacharacters in the address are percent-encoded (RFC-8905 path
        // segment), never handed raw to an OS URI handler.
        let meta = PayToTarget {
            payto_type: "weird".into(),
            address: "a b?c#d/e".into(),
        };
        assert_eq!(uri_for(&meta).unwrap(), "payto://weird/a%20b%3Fc%23d%2Fe");
        // Non-ASCII addresses are encoded too.
        let unicode = PayToTarget {
            payto_type: "weird".into(),
            address: "привет".into(),
        };
        assert!(uri_for(&unicode)
            .unwrap()
            .starts_with("payto://weird/%D0%BF"));
    }

    #[test]
    fn fallback_uri_rejects_hostile_types_and_oversized() {
        for bad in [
            "has space",
            "With/Slash",
            "u:r",
            "x#y",
            "n\u{c9}w",
            "-leading",
            "",
        ] {
            let t = PayToTarget {
                payto_type: bad.to_string(),
                address: "abc".into(),
            };
            assert!(uri_for(&t).is_none(), "type {bad:?} should be rejected");
        }
        // Oversized address / type are rejected (copy/QR-only).
        let huge_addr = PayToTarget {
            payto_type: "ok".into(),
            address: "x".repeat(600),
        };
        assert!(uri_for(&huge_addr).is_none());
        let huge_type = PayToTarget {
            payto_type: "t".repeat(64),
            address: "abc".into(),
        };
        assert!(uri_for(&huge_type).is_none());
    }

    #[test]
    fn build_round_trip_preserves_content_and_tags() {
        let keys = Keys::generate();
        let prev = EventBuilder::new(Kind::Custom(KIND_PAYMENT_TARGETS), "kept content")
            .tags(vec![
                payto("monero", "4AbCdefGhIjKlmNoPqRsTuVwXyZ1234567890123456789012345678901234567890123456789012345678"),
                Tag::custom("custom", vec!["keep".to_string()]),
            ])
            .finalize(&keys)
            .unwrap();

        let targets = vec![PayToTarget {
            payto_type: "bitcoin".into(),
            address: "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k".into(),
        }];
        let next = build_payto_event(&targets, Some(&prev))
            .finalize(&keys)
            .unwrap();

        assert_eq!(next.content, "kept content");
        let parsed = parse_payto_targets(&next);
        assert_eq!(parsed, targets);
        // Unrelated tag survives; alt tag present.
        assert!(next.tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("custom")));
        assert!(next.tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("alt")));
    }

    #[test]
    fn build_from_scratch_has_alt() {
        let keys = Keys::generate();
        let targets = vec![PayToTarget { payto_type: "lightning".into(), address: "a@b.com".into() }];
        let event = build_payto_event(&targets, None)
            .finalize(&keys)
            .unwrap();
        assert_eq!(event.kind.as_u16(), KIND_PAYMENT_TARGETS);
        assert_eq!(parse_payto_targets(&event), targets);
        assert!(event.tags.iter().any(|t| t.as_slice().first().map(|s| s.as_str()) == Some("alt")));
    }

    #[test]
    fn scruple_alias_uri_and_validation() {
        assert_eq!(normalize_type("XSL"), "scruple");
        let def = method_for("xsl").expect("scruple method exists");
        assert_eq!(def.type_key, "scruple");
        assert_eq!(def.ticker, "XSL");
        let valid_addr = "xsl1pqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq5u53sq";
        assert!(def.validate(valid_addr));
        assert!(!def.validate("not-a-scruple-address"));
        // Reject already-prefixed `scruple:` and testnet/devnet HRPs.
        assert!(!def.validate(&format!("scruple:{valid_addr}")));
        let testnet_addr = bech32::segwit::encode(
            bech32::Hrp::parse("txsl").unwrap(),
            bech32::Fe32::P,
            &[0u8; 32],
        )
        .unwrap();
        let devnet_addr = bech32::segwit::encode(
            bech32::Hrp::parse("dxsl").unwrap(),
            bech32::Fe32::P,
            &[0u8; 32],
        )
        .unwrap();
        assert!(!def.validate(&testnet_addr));
        assert!(!def.validate(&devnet_addr));
        let t = PayToTarget {
            payto_type: "scruple".into(),
            address: valid_addr.into(),
        };
        assert_eq!(
            uri_for(&t).as_deref(),
            Some("scruple:xsl1pqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq5u53sq")
        );
        // Prefixed or testnet targets must NEVER produce a clickable or double-prefixed URI.
        assert!(uri_for(&PayToTarget {
            payto_type: "scruple".into(),
            address: format!("scruple:{valid_addr}"),
        })
        .is_none());
        assert!(uri_for(&PayToTarget {
            payto_type: "scruple".into(),
            address: testnet_addr,
        })
        .is_none());
    }

    #[test]
    fn canonical_uris_reject_smuggling_testnet_and_invalid_bip353_while_supporting_zcash_ua() {
        // BIP-353 must NOT emit invalid `bitcoin:<user@domain>`.
        let bip353_target = PayToTarget {
            payto_type: "bip353".into(),
            address: "satoshi@bitcoin.org".into(),
        };
        assert!(method_for("bip353").unwrap().validate(&bip353_target.address));
        assert!(uri_for(&bip353_target).is_none());

        // Reject query/fragment/path smuggling across canonical schemes.
        for (ty, bad_addr) in [
            ("bitcoin", "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k?amount=999"),
            ("bitcoincash", "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603?amount=99"),
            ("cashme", "$evil/../../redirect"),
            ("venmo", ".."),
            ("lightning", "alice?amount=1@127.0.0.1"),
            ("lightning", "alice@printer.local"),
            ("lightning", "alice@-bad.com"),
            ("lightning", "alice@a..b.com"),
            ("zcash", "t1aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa?evil=1"),
        ] {
            let t = PayToTarget {
                payto_type: ty.into(),
                address: bad_addr.into(),
            };
            assert!(
                uri_for(&t).is_none(),
                "expected smuggling target ({ty}, {bad_addr}) to produce no clickable URI"
            );
        }

        // Reject testnet `tsp1` in Bitcoin & BIP-352 validators.
        let tsp_code = bech32::encode::<bech32::Bech32m>(
            bech32::Hrp::parse("tsp").unwrap(),
            &[0u8; 66],
        )
        .unwrap();
        assert!(!is_silent_payment_code(&tsp_code));
        assert!(!is_bitcoin_address(&tsp_code));

        // Accept mainnet `sp1` silent payment code.
        let sp_code = bech32::encode::<bech32::Bech32m>(
            bech32::Hrp::parse("sp").unwrap(),
            &[0u8; 66],
        )
        .unwrap();
        assert!(is_silent_payment_code(&sp_code));
        assert!(is_bitcoin_address(&sp_code));

        // Zcash `u1` Unified Address (>100 chars, e.g. 213 chars) must be accepted.
        let long_zcash_ua = format!("u1{}", "q".repeat(211));
        assert!(is_zcash_address(&long_zcash_ua));
        let zec_target = PayToTarget {
            payto_type: "zcash".into(),
            address: long_zcash_ua.clone(),
        };
        assert_eq!(
            uri_for(&zec_target).as_deref(),
            Some(format!("zcash:{long_zcash_ua}").as_str())
        );
        // Oversized >512 chars Zcash UA rejected.
        assert!(!is_zcash_address(&format!("u1{}", "q".repeat(520))));
    }

    #[test]
    fn bitcoincash_alias_uri_and_validation() {
        assert_eq!(normalize_type("BCH"), "bitcoincash");
        let def = method_for("bch").expect("bitcoincash method exists");
        assert_eq!(def.type_key, "bitcoincash");
        assert_eq!(def.ticker, "BCH");

        let bare = "qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";
        let full = "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603";
        assert!(def.validate(full));
        assert!(def.validate(bare));
        assert!(!def.validate("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4"));
        assert!(!def.validate("ecash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603"));

        // Single bitcoincash: prefix guaranteed whether stored bare or prefixed.
        let t_full = PayToTarget {
            payto_type: "bitcoincash".into(),
            address: full.into(),
        };
        let t_bare = PayToTarget {
            payto_type: "bitcoincash".into(),
            address: bare.into(),
        };
        assert_eq!(uri_for(&t_full).as_deref(), Some(full));
        assert_eq!(uri_for(&t_bare).as_deref(), Some(full));
    }

    #[test]
    fn merge_payment_target_preserves_other_types_and_replaces_same_type() {
        let initial = vec![
            PayToTarget {
                payto_type: "lightning".into(),
                address: "alice@breez.tips".into(),
            },
            PayToTarget {
                payto_type: "bitcoin".into(),
                address: "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k".into(),
            },
        ];

        // Adding Scruple via ticker alias normalizes to canonical "scruple" and preserves BTC/LN.
        let with_xsl = merge_payment_target(
            initial,
            "XSL",
            "  xsl1pqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq9p4g93  ",
        );
        assert_eq!(with_xsl.len(), 3);
        assert!(with_xsl
            .iter()
            .any(|t| t.payto_type == "lightning" && t.address == "alice@breez.tips"));
        assert!(with_xsl
            .iter()
            .any(|t| t.payto_type == "bitcoin" && t.address == "bc1qxq66e0t8d7ugdecwnmv58e90tpry23nc84pg9k"));
        assert!(with_xsl.iter().any(|t| {
            t.payto_type == "scruple"
                && t.address == "xsl1pqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq9p4g93"
        }));

        // Updating Scruple replaces the existing Scruple target without duplicating.
        let updated = merge_payment_target(with_xsl, "scruple", "xsl1pnewaddress");
        assert_eq!(updated.len(), 3);
        assert_eq!(
            updated
                .iter()
                .filter(|t| t.payto_type == "scruple")
                .count(),
            1
        );
        assert!(updated
            .iter()
            .any(|t| t.payto_type == "scruple" && t.address == "xsl1pnewaddress"));

        // Adding BCH via ticker alias normalizes to "bitcoincash" and keeps all others.
        let with_bch = merge_payment_target(
            updated,
            "bch",
            "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603",
        );
        assert_eq!(with_bch.len(), 4);
        assert!(with_bch.iter().any(|t| {
            t.payto_type == "bitcoincash"
                && t.address == "bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603"
        }));
    }
}
