//! Optional NUT-11 P2PK Timelocked Cashu Escrow Checkout & Expired Reclaim (`3.14e`).
//!
//! Strictly gated behind `#[cfg(feature = "cashu")]` — zero Cashu code or types are
//! compiled into `playstore` builds. Uses `nostrblue_core::lifecycle` wallet ports so
//! `crates/shop` never depends on `cdk`.

use super::*;
use crate::stores::shop_database::CashuEscrowRecord;
use nostrblue_protocol::cashu_types::{
    canonicalize_escrow_mint_url, decode_cashu_token_offline, nut10_request_to_spending_conditions,
    parse_cashu_p2pk_pubkey_hex,
};
use nostrblue_protocol::nip99_commerce::sanitize_public_https_commerce_url;
use nostrblue_protocol::nips::cashu_req::CashuNut10SecretRequest;

/// Default buyer timelock escrow refund window (7 days).
pub const DEFAULT_CASHU_ESCROW_LOCK_DAYS: u64 = 7;
/// Minimum permitted timelock escrow window (1 day).
pub const MIN_CASHU_ESCROW_LOCK_DAYS: u64 = 1;
/// Maximum permitted timelock escrow window (90 days).
pub const MAX_CASHU_ESCROW_LOCK_DAYS: u64 = 90;

const MAX_MINT_INFO_BYTES: usize = 64 * 1024;

/// Parsed NUT-06 `/v1/info` NUT-10 + NUT-11 capability status for a Cashu mint.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MintEscrowCapability {
    pub nut10_supported: bool,
    pub nut11_supported: bool,
    /// True when the mint's `/v1/info` payload explicitly contained a `nuts` table.
    pub metadata_present: bool,
}

impl MintEscrowCapability {
    /// True when the mint advertises both NUT-10 (spending conditions) and NUT-11 (P2PK).
    pub fn supports_timelocked_p2pk(&self) -> bool {
        self.nut10_supported && self.nut11_supported
    }
}

/// Parse a Cashu mint's NUT-06 `GET /v1/info` JSON body to inspect NUT-10 & NUT-11 support.
pub fn parse_mint_nut10_nut11_info(json: &str) -> MintEscrowCapability {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        return MintEscrowCapability::default();
    };
    let Some(nuts) = value.get("nuts").and_then(|v| v.as_object()) else {
        return MintEscrowCapability::default();
    };
    let check_nut = |num: &str| -> bool {
        match nuts.get(num) {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::Object(obj)) => obj
                .get("supported")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            _ => false,
        }
    };
    MintEscrowCapability {
        nut10_supported: check_nut("10"),
        nut11_supported: check_nut("11"),
        metadata_present: true,
    }
}

/// Query `<mint_url>/v1/info` over public HTTPS (SSRF-safe, bounded read) to check
/// NUT-10 + NUT-11 spending-condition support on a mint.
pub async fn check_mint_nut10_nut11_support(mint_url: &str) -> Result<MintEscrowCapability> {
    let canonical = canonicalize_escrow_mint_url(mint_url)?;
    let safe_base = sanitize_public_https_commerce_url(&canonical)
        .ok_or_else(|| "Cashu escrow mint URL must be a public https:// address".to_string())?;
    let info_url = format!("{}/v1/info", safe_base.trim_end_matches('/'));
    let client = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client unavailable for mint capability check: {e}"))?;
    let resp = client
        .get(&info_url)
        .send()
        .await
        .map_err(|e| format!("Failed to reach Cashu mint info endpoint: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Cashu mint info endpoint returned HTTP {}",
            resp.status().as_u16()
        ));
    }
    let bytes = crate::platform::http::read_response_bytes_bounded(resp, MAX_MINT_INFO_BYTES)
        .await
        .map_err(|e| format!("Failed to read Cashu mint info payload: {e}"))?;
    let body = String::from_utf8_lossy(&bytes);
    Ok(parse_mint_nut10_nut11_info(&body))
}

/// Build and validate a NUT-11 P2PK timelocked spending-condition specification locking
/// Cashu proofs to `merchant_p2pk` with buyer `refund` key and Unix `locktime`.
pub fn build_timelocked_cashu_escrow_nut10(
    merchant_p2pk: &str,
    buyer_refund_pk: &str,
    locktime: u64,
    now_ts: u64,
) -> Result<CashuNut10SecretRequest> {
    if locktime <= now_ts {
        return Err("Escrow locktime must be strictly in the future".to_string());
    }
    let merchant_compressed = parse_cashu_p2pk_pubkey_hex(merchant_p2pk)
        .map_err(|e| format!("Invalid merchant Cashu P2PK key: {e}"))?;
    let buyer_compressed = parse_cashu_p2pk_pubkey_hex(buyer_refund_pk)
        .map_err(|e| format!("Invalid buyer refund P2PK key: {e}"))?;

    let req = CashuNut10SecretRequest {
        kind: "P2PK".to_string(),
        data: merchant_compressed,
        tags: Some(vec![
            vec!["locktime".to_string(), locktime.to_string()],
            vec!["refund".to_string(), buyer_compressed],
        ]),
    };
    // Validate against strict NUT-10 / NUT-11 spending-condition constraints upfront.
    let _ = nut10_request_to_spending_conditions(&req)?;
    Ok(req)
}

/// Format remaining seconds until escrow locktime expiry for buyer UI countdowns.
pub fn format_escrow_countdown(seconds_remaining: u64) -> String {
    if seconds_remaining == 0 {
        return "Expired — ready to reclaim".to_string();
    }
    let days = seconds_remaining / 86_400;
    let hours = (seconds_remaining % 86_400) / 3_600;
    let mins = (seconds_remaining % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h remaining")
    } else if hours > 0 {
        format!("{hours}h {mins}m remaining")
    } else {
        format!("{}m remaining", mins.max(1))
    }
}

/// Create a NUT-11 P2PK timelocked Cashu escrow token for `order_id`, gating on mint
/// NUT-10 + NUT-11 capability metadata when available and persisting buyer reclaim
/// metadata in encrypted `ShopDatabase` BEFORE returning the locked token.
pub async fn create_timelocked_cashu_escrow_payment(
    order_id: &str,
    merchant_pubkey: &str,
    merchant_p2pk: Option<&str>,
    mints: Vec<String>,
    amount_sats: u64,
    lock_days: u64,
) -> Result<(String, CashuEscrowRecord)> {
    if amount_sats == 0 {
        return Err("Escrow amount must be greater than 0 sats".to_string());
    }
    let clamped_days = lock_days.clamp(MIN_CASHU_ESCROW_LOCK_DAYS, MAX_CASHU_ESCROW_LOCK_DAYS);
    let my_pubkey = nostr_client::get_cached_pubkey()
        .map(|pk| pk.to_hex().to_ascii_lowercase())
        .map_err(|_| "Sign in to pay with timelocked Cashu escrow".to_string())?;

    // Resolve buyer refund P2PK key (preferring buyer's NIP-61 Cashu P2PK key if published,
    // falling back to buyer's Nostr pubkey which `receive_tokens` also includes in its keyring).
    let buyer_refund_raw = if let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port()
        && let Some(target) = port.fetch_recipient_nutzap_target(my_pubkey.clone()).await
        && let Some(pk) = target.p2pk_pubkey.filter(|s| !s.trim().is_empty())
    {
        pk
    } else {
        my_pubkey.clone()
    };

    let merchant_key_raw = merchant_p2pk
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(merchant_pubkey);

    // Gate on mint NUT-10 + NUT-11 metadata when available: keep mints advertising both
    // NUT-10 & NUT-11 (rejecting mints that explicitly report lack of NUT-10/NUT-11).
    let mut eligible_mints: Vec<String> = Vec::new();
    let mut rejected_mints: Vec<String> = Vec::new();
    for raw_mint in &mints {
        let Ok(clean_mint) = canonicalize_escrow_mint_url(raw_mint) else {
            continue;
        };
        match check_mint_nut10_nut11_support(&clean_mint).await {
            Ok(cap) if cap.metadata_present && !cap.supports_timelocked_p2pk() => {
                rejected_mints.push(clean_mint);
            }
            Ok(_) => eligible_mints.push(clean_mint),
            Err(e) => {
                log::warn!(
                    "Cashu mint /v1/info capability check unavailable for {clean_mint}: {e}"
                );
                // If metadata fetch transiently failed, still permit only if no verified mint exists
                // — wait: reject mints only when metadata explicitly shows unsupported, or warn.
                eligible_mints.push(clean_mint);
            }
        }
    }
    if eligible_mints.is_empty() {
        return Err(if !rejected_mints.is_empty() {
            format!(
                "Merchant's Cashu mint(s) do not support NUT-10/NUT-11 P2PK timelock escrow: {}",
                rejected_mints.join(", ")
            )
        } else {
            "No valid public https:// Cashu mints available for timelocked escrow".to_string()
        });
    }

    let now = now_secs();
    let locktime = now.saturating_add(clamped_days.saturating_mul(86_400));
    let nut10 =
        build_timelocked_cashu_escrow_nut10(merchant_key_raw, &buyer_refund_raw, locktime, now)?;
    let merchant_p2pk_compressed = nut10.data.clone();
    let buyer_refund_compressed = parse_cashu_p2pk_pubkey_hex(&buyer_refund_raw)?;

    let payment = nostrblue_core::lifecycle::pay_blossom_cashu(
        eligible_mints.clone(),
        amount_sats,
        Some(nut10),
    )
    .await?;
    let token = payment.proof;
    let resolved_mint = decode_cashu_token_offline(&token)
        .map(|d| d.mint_url)
        .unwrap_or_else(|_| eligible_mints[0].clone());

    let record = CashuEscrowRecord {
        order_id: order_id.trim().to_string(),
        merchant_pubkey: merchant_pubkey.trim().to_ascii_lowercase(),
        mint_url: resolved_mint,
        amount_sats,
        locktime,
        created_at: now,
        buyer_refund_pubkey: buyer_refund_compressed,
        merchant_p2pk_pubkey: merchant_p2pk_compressed,
        token_or_proof_ref: token.clone(),
        reclaimed: false,
        reclaimed_at: None,
    };

    let db = super::ensure_shop_db_for_current_account().await?;
    db.save_cashu_escrow(&record).await?;
    Ok((token, record))
}

/// Load the buyer's persisted timelocked Cashu escrow record for an order, if any.
pub async fn get_cashu_escrow_for_order(
    order_id: &str,
    merchant_pubkey: &str,
) -> Result<Option<CashuEscrowRecord>> {
    let db = super::ensure_shop_db_for_current_account().await?;
    db.get_cashu_escrow(order_id, merchant_pubkey).await
}

/// Reclaim an expired NUT-11 timelocked Cashu escrow back into the buyer's Cashu wallet
/// once `now_secs() >= locktime`, marking the persisted escrow record as reclaimed.
pub async fn reclaim_expired_cashu_escrow(
    order_id: &str,
    merchant_pubkey: &str,
) -> Result<(u64, CashuEscrowRecord)> {
    let db = super::ensure_shop_db_for_current_account().await?;
    let record = db
        .get_cashu_escrow(order_id, merchant_pubkey)
        .await?
        .ok_or("No Cashu escrow record found for this order")?;
    let now = now_secs();
    if record.reclaimed {
        return Err("This Cashu escrow has already been reclaimed".to_string());
    }
    if !record.can_reclaim_at(now) {
        let remaining = format_escrow_countdown(record.seconds_remaining_at(now));
        return Err(format!(
            "Escrow timelock has not expired yet ({remaining})"
        ));
    }
    let port = nostrblue_core::lifecycle::cashu_ecash_port()
        .ok_or("Cashu wallet is not initialized — open /wallet to unlock before reclaiming")?;
    let received_sats = port.receive_tokens(record.token_or_proof_ref.clone()).await?;
    let updated = db
        .mark_cashu_escrow_reclaimed(order_id, merchant_pubkey, now)
        .await?
        .unwrap_or(CashuEscrowRecord {
            reclaimed: true,
            reclaimed_at: Some(now),
            ..record
        });
    Ok((received_sats, updated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mint_nut10_nut11_info_enforces_both_nuts() {
        let full = r#"{"name":"TestMint","nuts":{"10":{"supported":true},"11":{"supported":true}}}"#;
        let cap_full = parse_mint_nut10_nut11_info(full);
        assert!(cap_full.metadata_present);
        assert!(cap_full.supports_timelocked_p2pk());

        let bool_form = r#"{"nuts":{"10":true,"11":true}}"#;
        assert!(parse_mint_nut10_nut11_info(bool_form).supports_timelocked_p2pk());

        let missing_11 = r#"{"nuts":{"10":{"supported":true}}}"#;
        let cap_no11 = parse_mint_nut10_nut11_info(missing_11);
        assert!(cap_no11.metadata_present);
        assert!(!cap_no11.supports_timelocked_p2pk());

        let disabled_11 = r#"{"nuts":{"10":{"supported":true},"11":{"supported":false}}}"#;
        assert!(!parse_mint_nut10_nut11_info(disabled_11).supports_timelocked_p2pk());

        let malformed = "not-json";
        let cap_bad = parse_mint_nut10_nut11_info(malformed);
        assert!(!cap_bad.metadata_present);
        assert!(!cap_bad.supports_timelocked_p2pk());
    }

    #[test]
    fn build_timelocked_cashu_escrow_nut10_validates_keys_and_future_locktime() {
        let merch_keys = nostr::key::Keys::generate();
        let buyer_keys = nostr::key::Keys::generate();
        let merch_pk = merch_keys.public_key().to_hex();
        let buyer_pk = buyer_keys.public_key().to_hex();
        let now = 1_750_000_000;
        let locktime = now + 7 * 86_400;

        let req = build_timelocked_cashu_escrow_nut10(&merch_pk, &buyer_pk, locktime, now)
            .expect("valid NUT-11 P2PK timelock spec");
        assert_eq!(req.kind, "P2PK");
        assert_eq!(req.data, format!("02{merch_pk}"));
        let tags = req.tags.as_ref().expect("tags present");
        assert_eq!(tags[0], vec!["locktime".to_string(), locktime.to_string()]);
        assert_eq!(
            tags[1],
            vec!["refund".to_string(), format!("02{buyer_pk}")]
        );

        // Non-future locktime MUST fail closed.
        assert!(build_timelocked_cashu_escrow_nut10(&merch_pk, &buyer_pk, now, now).is_err());
        assert!(build_timelocked_cashu_escrow_nut10(&merch_pk, &buyer_pk, now - 1, now).is_err());
        // Malformed pubkeys MUST fail closed.
        assert!(build_timelocked_cashu_escrow_nut10("not-hex", &buyer_pk, locktime, now).is_err());
    }

    #[test]
    fn format_escrow_countdown_formats_remaining_and_expired_windows() {
        assert!(format_escrow_countdown(0).contains("Expired"));
        assert_eq!(format_escrow_countdown(2 * 86_400 + 3 * 3_600), "2d 3h remaining");
        assert_eq!(format_escrow_countdown(5 * 3_600 + 12 * 60), "5h 12m remaining");
        assert_eq!(format_escrow_countdown(30), "1m remaining");
    }
}
