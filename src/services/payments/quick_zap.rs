//! 1-Tap Quick-Zap orchestration, custom satoshi preset sanitization, and
//! `ZapVisibility::NonZap` plain LNURL-pay invoice helpers.
//!
//! Designed to stay strictly within `nostrblue-core` / `nostrblue-protocol`
//! boundaries (delegating Lightning execution through `lightning_dispatch`)
//! so `QuickZapButton` in the main chunk never pulls self-custodial wallet
//! crates across the `wasm-split` boundary and compiles cleanly on `playstore`.

use dioxus::prelude::ReadableExt;
use nostr::prelude::{EventId, PublicKey, RelayUrl, Tag};
use nostrblue_protocol::zap_splits::{LightningSplitTarget, ZapSplit};

use crate::services::payments::lnurl::{self, LnUrlError};
use crate::services::payments::rails::lightning_dispatch::{self, InstantLightningOutcome};
use crate::stores::nostr_client::get_client;
use crate::stores::publish_queue::signing::sign_event_builder_with_signer;
use crate::stores::settings_store::{AppSettingsStoreExt, PaymentPreferences, SETTINGS};
use crate::stores::{payto_targets_cache, profiles, signer};
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};
use crate::utils::nips::dip03::{self, ZapVisibility};
use crate::utils::nips::nipa3;

/// Default satoshi preset chips used when user presets are empty or invalid.
pub const DEFAULT_ZAP_PRESETS: [u64; 5] = [21, 100, 500, 1_000, 5_000];
/// Maximum allowed satoshi preset (0.21 BTC / 21M sats).
pub const MAX_ZAP_PRESET_SATS: u64 = 21_000_000;
/// Maximum number of preset chips rendered in quick-zap & modal grids.
pub const MAX_ZAP_PRESET_COUNT: usize = 12;

const MAX_QUICK_ZAP_RELAYS: usize = 10;

/// Sanitize a list of custom zap preset amounts:
/// - keeps only amounts in `1..=MAX_ZAP_PRESET_SATS`
/// - sorts ascending and deduplicates
/// - caps at [`MAX_ZAP_PRESET_COUNT`]
/// - falls back to [`DEFAULT_ZAP_PRESETS`] if no valid amounts remain
pub fn sanitize_zap_presets(raw: &[u64]) -> Vec<u64> {
    let mut cleaned: Vec<u64> = raw
        .iter()
        .copied()
        .filter(|&amt| (1..=MAX_ZAP_PRESET_SATS).contains(&amt))
        .collect();
    cleaned.sort_unstable();
    cleaned.dedup();
    cleaned.truncate(MAX_ZAP_PRESET_COUNT);
    if cleaned.is_empty() {
        DEFAULT_ZAP_PRESETS.to_vec()
    } else {
        cleaned
    }
}

/// Parse a user-entered comma-separated (or whitespace-separated) satoshi list
/// into a validated, sorted, deduplicated preset vector (`1..=21_000_000`).
pub fn parse_preset_csv(input: &str) -> Result<Vec<u64>, String> {
    let tokens: Vec<&str> = input
        .split([',', ';', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return Err("Enter at least one satoshi amount (1–21,000,000).".to_string());
    }
    let mut parsed = Vec::with_capacity(tokens.len());
    for token in tokens {
        let normalized = token.replace('_', "");
        let val = normalized
            .parse::<u64>()
            .map_err(|_| format!("Invalid satoshi amount '{token}'. Use whole numbers only."))?;
        if val == 0 || val > MAX_ZAP_PRESET_SATS {
            return Err(format!(
                "Amount {val} is out of range (must be between 1 and {MAX_ZAP_PRESET_SATS} sats)."
            ));
        }
        parsed.push(val);
    }
    parsed.sort_unstable();
    parsed.dedup();
    if parsed.len() > MAX_ZAP_PRESET_COUNT {
        return Err(format!(
            "Please configure at most {MAX_ZAP_PRESET_COUNT} preset amounts."
        ));
    }
    Ok(parsed)
}

/// Format preset satoshi amounts as a clean comma-separated string.
pub fn format_presets_csv(presets: &[u64]) -> String {
    sanitize_zap_presets(presets)
        .into_iter()
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Non-reactive snapshot of sanitized user zap presets from `SETTINGS.peek()`.
pub fn current_zap_presets() -> Vec<u64> {
    let raw = SETTINGS.peek().payments.zap_preset_amounts.clone();
    sanitize_zap_presets(&raw)
}

/// Reactive read of sanitized user zap presets (subscribes only to `payments`).
pub fn current_zap_presets_tracked() -> Vec<u64> {
    let store = SETTINGS.resolve();
    let payments_lens = store.payments();
    let payments = payments_lens.read();
    sanitize_zap_presets(&payments.zap_preset_amounts)
}

/// Non-reactive default quick-zap satoshi amount (first sanitized preset).
pub fn default_quick_zap_amount() -> u64 {
    current_zap_presets()
        .first()
        .copied()
        .unwrap_or(DEFAULT_ZAP_PRESETS[0])
}

/// Non-reactive default zap visibility from `SETTINGS.peek().payments`.
pub fn default_zap_visibility() -> ZapVisibility {
    SETTINGS.peek().payments.default_zap_visibility
}

/// Reactive check for whether 1-tap Quick-Zap is currently enabled.
pub fn is_quick_zap_enabled_tracked() -> bool {
    let store = SETTINGS.resolve();
    let payments_lens = store.payments();
    let payments = payments_lens.read();
    payments.enabled && payments.quick_zap_enabled
}

/// Clamp an optional plain LNURL comment to the server's `commentAllowed` limit.
/// Returns `None` when the server does not allow comments (`None` or `Some(0)`)
/// or when the comment is empty/whitespace.
pub fn clamp_lnurl_comment(comment: Option<&str>, comment_allowed: Option<u64>) -> Option<String> {
    let max_chars = comment_allowed.filter(|&n| n > 0)? as usize;
    let trimmed = comment?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let truncated: String = trimmed.chars().take(max_chars).collect();
    (!truncated.is_empty()).then_some(truncated)
}

/// Build the plain LNURL-pay callback URL for `ZapVisibility::NonZap`.
///
/// Guarantees ZERO `nostr` or `lnurl` query parameters are ever attached:
/// only `amount=<msats>` and, when `comment_allowed > Some(0)`, `comment=<text>`.
pub fn build_non_zap_invoice_url(
    callback_url: &str,
    amount_msats: u64,
    comment: Option<&str>,
    comment_allowed: Option<u64>,
) -> Result<url::Url, LnUrlError> {
    if amount_msats == 0 {
        return Err(LnUrlError::InvalidAmount);
    }
    let amount_str = amount_msats.to_string();
    let clamped_comment = clamp_lnurl_comment(comment, comment_allowed);
    let mut params: Vec<(&str, &str)> = vec![("amount", amount_str.as_str())];
    if let Some(ref text) = clamped_comment {
        params.push(("comment", text.as_str()));
    }
    lnurl::build_callback_url(callback_url, &params)
}

/// Fetch and validate a plain LNURL-pay invoice (`ZapVisibility::NonZap`).
///
/// - Does NOT require NIP-57 `allowsNostr: true`
/// - Does NOT create or sign any kind-9734 event
/// - Does NOT send any `nostr=` query parameter
/// - Attaches `&comment=` only when `commentAllowed > 0`
/// - Cryptographically validates the returned BOLT11 against `amount_msats`
pub async fn fetch_non_zap_invoice(
    lud16: Option<&str>,
    lud06: Option<&str>,
    amount_sats: u64,
    comment: Option<&str>,
) -> Result<(String, u64), String> {
    if amount_sats == 0 {
        return Err("Zap amount must be at least 1 sat".to_string());
    }
    let amount_msats = amount_sats
        .checked_mul(1000)
        .ok_or_else(|| "Amount overflow — too many sats".to_string())?;
    let endpoint_url = if let Some(addr) = lud16.map(str::trim).filter(|s| !s.is_empty()) {
        lnurl::lud16_to_url(addr).map_err(|e| format!("Invalid Lightning address: {e}"))?
    } else if let Some(raw) = lud06.map(str::trim).filter(|s| !s.is_empty()) {
        lnurl::decode_lud06(raw).map_err(|e| format!("Invalid LNURL: {e}"))?
    } else {
        return Err("Recipient has no Lightning address".to_string());
    };

    let pay_info = lnurl::fetch_lnurl_pay_info_simple(&endpoint_url)
        .await
        .map_err(|e| format!("Failed to fetch Lightning pay info: {e}"))?;

    if amount_msats < pay_info.min_sendable || amount_msats > pay_info.max_sendable {
        let min_sats = pay_info.min_sendable.div_ceil(1000);
        let max_sats = pay_info.max_sendable / 1000;
        return Err(format!(
            "Amount {amount_sats} sats is outside recipient limits ({min_sats}–{max_sats} sats)"
        ));
    }

    let clamped_comment = clamp_lnurl_comment(comment, pay_info.comment_allowed);
    // Validate callback URL construction with our NonZap builder (zero `nostr=` param).
    let _ = build_non_zap_invoice_url(
        &pay_info.callback,
        amount_msats,
        clamped_comment.as_deref(),
        pay_info.comment_allowed,
    )
    .map_err(|e| format!("Invalid LNURL callback URL: {e}"))?;

    let inv_resp = lnurl::request_simple_invoice(
        &pay_info.callback,
        amount_msats,
        clamped_comment.as_deref(),
    )
    .await
    .map_err(|e| format!("Failed to fetch Lightning invoice: {e}"))?;

    let expectation = InvoiceExpectation::for_msats(amount_msats)?;
    validate_invoice(&inv_resp.pr, expectation)
        .map_err(|e| format!("Refusing to pay invoice: {e}"))?;

    Ok((inv_resp.pr, amount_msats))
}

/// Request payload for a 1-tap Quick-Zap.
#[derive(Clone, Debug)]
pub struct QuickZapRequest {
    pub recipient_pubkey: String,
    pub recipient_name: String,
    pub lud16: Option<String>,
    pub lud06: Option<String>,
    pub event_id: Option<String>,
    pub target_coordinate: Option<String>,
    pub target_kind: Option<u16>,
    pub relay_hints: Option<Vec<String>>,
    pub extra_tags: Vec<Tag>,
    pub zap_splits: Vec<ZapSplit>,
    /// Optional explicit satoshi amount (e.g. from clicking a preset chip).
    /// When `None`, uses the first sanitized preset in `SETTINGS.payments.zap_preset_amounts`.
    pub amount_sats: Option<u64>,
    /// Optional visibility override. When `None`, uses `SETTINGS.payments.default_zap_visibility`.
    pub visibility: Option<ZapVisibility>,
    /// Optional comment/message.
    pub comment: Option<String>,
}

/// Typed outcome returned by [`execute_quick_zap`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuickZapOutcome {
    /// Payment settled over an automated Lightning rail.
    Paid {
        amount_sats: u64,
        via: String,
        visibility: ZapVisibility,
    },
    /// No automated wallet rail is ready or interactive confirmation is required;
    /// callers should gracefully open `ZapModal`.
    OpenModal {
        reason: String,
        suggested_amount: u64,
    },
    /// Payment outcome is uncertain (e.g. transport timeout after broadcast).
    /// Callers MUST NOT auto-retry or open a duplicate manual payment flow.
    Ambiguous { rail_label: String, reason: String },
    /// Definitive failure before settlement.
    Failed(String),
}

/// Pure decision helper determining whether Quick-Zap may auto-pay without
/// opening the interactive modal picker.
///
/// - Requires `prefs.enabled == true` and at least one ready automated rail.
/// - `prefs.quick_zap_enabled == true` is the user's explicit opt-in that
///   cleanly overrides `prefs.ask_before_paying` for 1-tap zaps.
/// - When `prefs.quick_zap_enabled == false`, `prefs.ask_before_paying == true`
///   blocks auto-execution so callers open `ZapModal`.
pub fn can_auto_execute_quick_zap(
    prefs: &PaymentPreferences,
    ready_automated_rails: usize,
) -> Result<(), &'static str> {
    if !prefs.enabled {
        return Err("In-app payments are turned off");
    }
    if !prefs.quick_zap_enabled && prefs.ask_before_paying {
        return Err("Always-ask payment picker is enabled");
    }
    if ready_automated_rails == 0 {
        return Err("No automated Lightning wallet is connected and ready");
    }
    Ok(())
}

/// Whether `zap_splits` requires interactive review in `ZapModal`
/// (multi-recipient splits or single-recipient forwarding to a non-author pubkey).
fn splits_require_modal(splits: &[ZapSplit], author_pubkey: &str) -> bool {
    if splits.len() >= 2 {
        return true;
    }
    splits
        .first()
        .is_some_and(|s| !s.pubkey_hex.eq_ignore_ascii_case(author_pubkey.trim()))
}

async fn collect_quick_zap_relays(relay_hints: Option<&Vec<String>>) -> Vec<RelayUrl> {
    let mut relays = Vec::new();
    for relay in relay_hints
        .into_iter()
        .flat_map(|hints| hints.iter())
        .filter_map(|hint| RelayUrl::parse(hint).ok())
    {
        if !relays.contains(&relay) {
            relays.push(relay);
        }
    }
    if relays.is_empty()
        && let Some(client) = get_client()
    {
        for relay in client.relays().await.into_keys() {
            if !relays.contains(&relay) {
                relays.push(relay);
            }
        }
    }
    relays.truncate(MAX_QUICK_ZAP_RELAYS);
    relays
}

/// Resolve a recipient's Lightning target from explicit props, cached/fetched
/// kind-0 metadata, or NIP-A3 (`kind:10133`) payment targets.
async fn resolve_recipient_lightning(
    recipient_pubkey: &str,
    mut lud16: Option<String>,
    mut lud06: Option<String>,
) -> (Option<String>, Option<String>) {
    lud16 = lud16.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    lud06 = lud06.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if lud16.is_some() || lud06.is_some() {
        return (lud16, lud06);
    }

    if let Some(meta) = profiles::get_profile(recipient_pubkey) {
        lud16 = meta
            .lud16
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        lud06 = meta
            .lud06
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        if lud16.is_some() || lud06.is_some() {
            return (lud16, lud06);
        }
    }

    let targets = match payto_targets_cache::cached_targets(recipient_pubkey) {
        Some(t) => t,
        None => {
            payto_targets_cache::fetch_targets(recipient_pubkey.to_string()).await;
            payto_targets_cache::peek_targets(recipient_pubkey).unwrap_or_default()
        }
    };
    if let Some(lt) = targets
        .iter()
        .filter(|t| nipa3::render_kind_for(t) == nipa3::RenderKind::NativeLightning)
        .find_map(|t| LightningSplitTarget::parse(&t.address))
    {
        return lt.to_lud_pair();
    }

    (None, None)
}

/// Execute a 1-tap Quick-Zap using the user's configured default amount,
/// `default_zap_visibility`, and highest-priority ready automated Lightning rail
/// (Spark / NWC / CLINK Debit / Cashu Lightning / WebLN respecting feature gates).
///
/// Returns [`QuickZapOutcome::OpenModal`] whenever no automated rail is ready,
/// splits need review, or no Lightning endpoint is configured, so the UI
/// gracefully falls back to `ZapModal`.
pub async fn execute_quick_zap(req: QuickZapRequest) -> QuickZapOutcome {
    let prefs = SETTINGS.peek().payments.clone();
    let amount_sats = req
        .amount_sats
        .filter(|&a| (1..=MAX_ZAP_PRESET_SATS).contains(&a))
        .unwrap_or_else(|| {
            sanitize_zap_presets(&prefs.zap_preset_amounts)
                .first()
                .copied()
                .unwrap_or(DEFAULT_ZAP_PRESETS[0])
        });
    let visibility = req.visibility.unwrap_or(prefs.default_zap_visibility);

    // Fail closed when the Wallet Privacy Lock scope is locked: route through
    // `ZapModal` so the user gets the standard `PrivacyLockGate(Wallet)` prompt.
    if crate::stores::privacy_lock::is_scope_locked_sync(
        crate::stores::privacy_lock::LockScope::Wallet,
    ) {
        return QuickZapOutcome::OpenModal {
            reason: "Wallet is locked; unlock Privacy Lock to send zaps".to_string(),
            suggested_amount: amount_sats,
        };
    }

    // Multi-recipient splits or zap forwarding open `ZapModal` so the user can
    // inspect recipients and recover from any partial split leg failure.
    if splits_require_modal(&req.zap_splits, &req.recipient_pubkey) {
        return QuickZapOutcome::OpenModal {
            reason: "Review zap split recipients".to_string(),
            suggested_amount: amount_sats,
        };
    }

    let ready_rails = lightning_dispatch::ordered_ready_instant_rails(amount_sats, true);
    if let Err(reason) = can_auto_execute_quick_zap(&prefs, ready_rails.len()) {
        return QuickZapOutcome::OpenModal {
            reason: reason.to_string(),
            suggested_amount: amount_sats,
        };
    }

    let (lud16, lud06) =
        resolve_recipient_lightning(&req.recipient_pubkey, req.lud16, req.lud06).await;
    if lud16.is_none() && lud06.is_none() {
        return QuickZapOutcome::OpenModal {
            reason: "Recipient has no Lightning address; open modal for alternative payment methods"
                .to_string(),
            suggested_amount: amount_sats,
        };
    }

    let comment = req
        .comment
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // Build / fetch the BOLT11 invoice according to visibility.
    let invoice_pr = match visibility {
        ZapVisibility::NonZap => {
            match fetch_non_zap_invoice(
                lud16.as_deref(),
                lud06.as_deref(),
                amount_sats,
                comment.as_deref(),
            )
            .await
            {
                Ok((pr, _)) => pr,
                Err(err) => return QuickZapOutcome::Failed(err),
            }
        }
        ZapVisibility::Public | ZapVisibility::Anonymous | ZapVisibility::Private => {
            let signer_opt = match visibility {
                ZapVisibility::Public | ZapVisibility::Private => match signer::get_signer() {
                    Some(s) => Some(s),
                    None => {
                        return QuickZapOutcome::OpenModal {
                            reason: "Sign in to send public or private zaps".to_string(),
                            suggested_amount: amount_sats,
                        };
                    }
                },
                ZapVisibility::Anonymous | ZapVisibility::NonZap => None,
            };

            let recipient_pubkey = match PublicKey::parse(&req.recipient_pubkey) {
                Ok(pk) => pk,
                Err(e) => return QuickZapOutcome::Failed(format!("Invalid recipient pubkey: {e}")),
            };
            let event_id = match req.event_id.as_deref() {
                Some(eid_str) => match EventId::parse(eid_str) {
                    Ok(eid) => Some(eid),
                    Err(e) => return QuickZapOutcome::Failed(format!("Invalid event ID: {e}")),
                },
                None => None,
            };
            let target_coordinate = req
                .target_coordinate
                .as_deref()
                .and_then(|c| nostr::nips::nip01::Coordinate::parse(c).ok());
            let effective_kind = req
                .target_kind
                .or_else(|| target_coordinate.as_ref().map(|c| c.kind.as_u16()));

            let relays = collect_quick_zap_relays(req.relay_hints.as_ref()).await;
            if relays.is_empty() {
                return QuickZapOutcome::Failed("No relays available for zap request".to_string());
            }

            let (pay_info, amount_msats) =
                match lnurl::prepare_zap(lud16.as_deref(), lud06.as_deref(), amount_sats).await {
                    Ok(info) => info,
                    Err(e) => return QuickZapOutcome::Failed(format!("Failed to prepare zap: {e}")),
                };

            let mut extra_tags = req.extra_tags;
            if let Some(k) = effective_kind
                && !extra_tags.iter().any(|t| t.kind() == "k")
            {
                extra_tags.push(Tag::custom("k", [k.to_string()]));
            }
            if let Some(lnurl_str) =
                lnurl::encode_lnurl_bech32(lud16.as_deref(), lud06.as_deref())
                && !extra_tags.iter().any(|t| t.kind() == "lnurl")
            {
                extra_tags.push(Tag::custom("lnurl", [lnurl_str]));
            }

            let zap_request = match visibility {
                ZapVisibility::Public => {
                    let Some(s) = signer_opt else {
                        return QuickZapOutcome::OpenModal {
                            reason: "Sign in to send public zaps".to_string(),
                            suggested_amount: amount_sats,
                        };
                    };
                    let builder = lnurl::create_zap_request_unsigned(
                        recipient_pubkey,
                        relays,
                        amount_msats,
                        comment,
                        event_id,
                        target_coordinate,
                        &extra_tags,
                    );
                    match sign_event_builder_with_signer(builder, s).await {
                        Ok(ev) => ev,
                        Err(e) => {
                            return QuickZapOutcome::Failed(format!(
                                "Failed to sign zap request: {e}"
                            ));
                        }
                    }
                }
                ZapVisibility::Anonymous => match dip03::build_anonymous_zap_request(
                    recipient_pubkey,
                    relays,
                    amount_msats,
                    comment,
                    event_id,
                    target_coordinate,
                    &extra_tags,
                ) {
                    Ok(ev) => ev,
                    Err(e) => {
                        return QuickZapOutcome::Failed(format!(
                            "Failed to create anonymous zap: {e}"
                        ));
                    }
                },
                ZapVisibility::Private => match dip03::build_private_zap_request(
                    recipient_pubkey,
                    relays,
                    amount_msats,
                    comment,
                    event_id,
                    target_coordinate,
                    &extra_tags,
                )
                .await
                {
                    Ok(ev) => ev,
                    Err(e) => {
                        return QuickZapOutcome::Failed(format!(
                            "Failed to create private zap: {e}"
                        ));
                    }
                },
                ZapVisibility::NonZap => {
                    return QuickZapOutcome::Failed("Unexpected NonZap branch".to_string());
                }
            };

            let lnurl_param = if lud16.is_some() {
                None
            } else {
                lud06.as_deref()
            };
            let inv = match lnurl::request_zap_invoice(
                &pay_info.callback,
                amount_msats,
                &zap_request,
                lnurl_param,
            )
            .await
            {
                Ok(resp) => resp.pr,
                Err(e) => return QuickZapOutcome::Failed(format!("Failed to get zap invoice: {e}")),
            };
            let req_json = zap_request.as_json();
            if let Err(e) = validate_invoice(&inv, InvoiceExpectation::for_zap(amount_msats, &req_json)) {
                return QuickZapOutcome::Failed(format!("Refusing to pay invoice: {e}"));
            }
            inv
        }
    };

    if crate::stores::privacy_lock::is_scope_locked_sync(
        crate::stores::privacy_lock::LockScope::Wallet,
    ) {
        return QuickZapOutcome::OpenModal {
            reason: "Wallet locked before payment could be sent; unlock Privacy Lock to continue"
                .to_string(),
            suggested_amount: amount_sats,
        };
    }

    match lightning_dispatch::pay_bolt11_by_priority(&invoice_pr, amount_sats, true).await {
        InstantLightningOutcome::Paid { rail_label, .. } => {
            log::info!(
                "Quick-Zap settled: {amount_sats} sats to {} via {rail_label} ({visibility:?})",
                req.recipient_name
            );
            QuickZapOutcome::Paid {
                amount_sats,
                via: rail_label.to_string(),
                visibility,
            }
        }
        InstantLightningOutcome::Ambiguous {
            rail_label, reason, ..
        } => QuickZapOutcome::Ambiguous {
            rail_label: rail_label.to_string(),
            reason,
        },
        InstantLightningOutcome::NoReadyRail => QuickZapOutcome::OpenModal {
            reason: "No automated Lightning wallet is ready".to_string(),
            suggested_amount: amount_sats,
        },
        InstantLightningOutcome::AllFailed(errs) => {
            let reason = if errs.is_empty() {
                "Lightning payment failed".to_string()
            } else {
                errs.into_iter()
                    .map(|(rail, msg)| format!("{rail}: {msg}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            QuickZapOutcome::Failed(reason)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_zap_presets_sorts_dedupes_filters_bounds_and_falls_back() {
        assert_eq!(sanitize_zap_presets(&[]), DEFAULT_ZAP_PRESETS.to_vec());
        assert_eq!(
            sanitize_zap_presets(&[0, MAX_ZAP_PRESET_SATS + 1]),
            DEFAULT_ZAP_PRESETS.to_vec()
        );
        assert_eq!(
            sanitize_zap_presets(&[500, 0, 21, 500, 100, MAX_ZAP_PRESET_SATS + 5, 1_000]),
            vec![21, 100, 500, 1_000]
        );
        // Caps at MAX_ZAP_PRESET_COUNT after deduping
        let many: Vec<u64> = (1..=20).collect();
        assert_eq!(sanitize_zap_presets(&many).len(), MAX_ZAP_PRESET_COUNT);
    }

    #[test]
    fn parse_preset_csv_validates_ranges_and_normalizes() {
        assert_eq!(
            parse_preset_csv("500, 21, 100, 21, 1_000").unwrap(),
            vec![21, 100, 500, 1_000]
        );
        assert!(parse_preset_csv("").is_err());
        assert!(parse_preset_csv("0, 21").is_err());
        assert!(parse_preset_csv("21000001").is_err());
        assert!(parse_preset_csv("21, abc").is_err());
        assert_eq!(
            parse_preset_csv("21000000").unwrap(),
            vec![MAX_ZAP_PRESET_SATS]
        );
    }

    #[test]
    fn non_zap_invoice_url_never_sends_nostr_param_and_respects_comment_allowed() {
        // Without commentAllowed: comment is dropped, ZERO `nostr=` param
        let url_no_comment = build_non_zap_invoice_url(
            "https://lnurl.example/callback?k1=xyz",
            21_000,
            Some("secret DM tip"),
            None,
        )
        .unwrap();
        let pairs: Vec<(String, String)> = url_no_comment
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(pairs.iter().all(|(k, _)| k != "nostr" && k != "lnurl"));
        assert_eq!(
            pairs,
            vec![
                ("k1".to_string(), "xyz".to_string()),
                ("amount".to_string(), "21000".to_string()),
            ]
        );

        // With commentAllowed = 0: comment is still dropped
        let url_zero_comment = build_non_zap_invoice_url(
            "https://lnurl.example/callback",
            42_000,
            Some("hello"),
            Some(0),
        )
        .unwrap();
        let pairs_zero: Vec<(String, String)> = url_zero_comment
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(pairs_zero.iter().all(|(k, _)| k != "nostr" && k != "comment"));
        assert_eq!(pairs_zero, vec![("amount".to_string(), "42000".to_string())]);

        // With commentAllowed = 5: comment truncated to 5 chars, ZERO `nostr=` param
        let url_with_comment = build_non_zap_invoice_url(
            "https://lnurl.example/callback",
            100_000,
            Some("hello world"),
            Some(5),
        )
        .unwrap();
        let pairs_comment: Vec<(String, String)> = url_with_comment
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert!(pairs_comment.iter().all(|(k, _)| k != "nostr" && k != "lnurl"));
        assert_eq!(
            pairs_comment,
            vec![
                ("amount".to_string(), "100000".to_string()),
                ("comment".to_string(), "hello".to_string()),
            ]
        );
    }

    #[test]
    fn quick_zap_auto_execute_respects_enabled_ask_before_paying_and_ready_rails() {
        let mut prefs = PaymentPreferences {
            enabled: true,
            ask_before_paying: true,
            quick_zap_enabled: false,
            ..Default::default()
        };
        // Default: ask_before_paying=true, quick_zap_enabled=false -> opens modal
        assert!(can_auto_execute_quick_zap(&prefs, 1).is_err());

        // Enabling quick_zap_enabled overrides ask_before_paying when a rail is ready
        prefs.quick_zap_enabled = true;
        assert!(can_auto_execute_quick_zap(&prefs, 1).is_ok());

        // Still opens modal when no automated rail is ready
        assert!(can_auto_execute_quick_zap(&prefs, 0).is_err());

        // Disabled master switch always opens modal
        prefs.enabled = false;
        assert!(can_auto_execute_quick_zap(&prefs, 2).is_err());
    }
}
