use crate::platform::http::{
    http_client, read_response_json_bounded, send_with_timeout, validate_outbound_url,
};
use crate::services::lnurl;
use crate::services::payments::rails::lightning_dispatch::{self, InstantLightningOutcome};
use crate::stores::nwc_store;
use crate::utils::audio::blip10::{build_blip10_json, build_custom_records, BoostMetadata};
use crate::utils::bolt11::{validate_invoice, InvoiceExpectation};
use crate::utils::podcast::{ValueBlock, ValueRecipient};
use nwc::prelude::KeysendTLVRecord;

/// Hard ceiling on LNURL-pay callback JSON responses (256 KiB).
const MAX_V4V_CALLBACK_JSON_BYTES: usize = 256 * 1024;
/// Maximum number of V4V recipients processed in a single boost or stream tick
/// (bounds outbound NWC/LNURL fan-out from untrusted RSS `<podcast:value>` tags).
pub const MAX_V4V_RECIPIENTS: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct RecipientSplit {
    pub recipient: ValueRecipient,
    pub amount_sats: u64,
    pub percentage: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RecipientPaymentStatus {
    Pending,
    Paying,
    Success,
    Uncertain(String),
    Failed(String),
    Skipped(String),
}

/// Strict 3-state outcome per recipient so ambiguous timeouts are NEVER
/// blindly retried or double-charged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecipientPaymentOutcome {
    Paid,
    Uncertain(String),
    Failed(String),
}

#[derive(Clone, Debug, Default)]
pub struct BoostContext {
    pub podcast_name: Option<String>,
    pub episode_name: Option<String>,
    pub feed_guid: Option<String>,
    pub episode_guid: Option<String>,
    pub feed_url: Option<String>,
    pub feed_id: Option<u64>,
    pub sender_name: Option<String>,
    pub message: Option<String>,
    pub action: Option<String>,
    pub timestamp_secs: Option<u64>,
}

/// Build a fully populated Podcasting 2.0 [`BoostContext`] from the active
/// [`crate::stores::music_player::MusicTrack`] and signed-in user profile.
pub fn build_boost_context(
    track: &crate::stores::music_player::MusicTrack,
    action: &str,
    comment: Option<&str>,
    timestamp_secs: Option<u64>,
) -> BoostContext {
    use crate::stores::nostr_music::TrackSource;

    let (podcast_name, feed_url, episode_guid, feed_id) = match &track.source {
        TrackSource::RssPodcast {
            feed_url,
            podcast_id,
            episode_guid,
            podcast_title,
        } => (
            (!podcast_title.trim().is_empty())
                .then(|| podcast_title.trim().to_string())
                .or_else(|| (!track.artist.trim().is_empty()).then(|| track.artist.trim().to_string())),
            (!feed_url.trim().is_empty()).then(|| feed_url.trim().to_string()),
            (!episode_guid.trim().is_empty()).then(|| episode_guid.trim().to_string()),
            *podcast_id,
        ),
        TrackSource::RssMusic {
            feed_id,
            feed_url,
            episode_id,
            album_title,
            ..
        } => (
            (!album_title.trim().is_empty())
                .then(|| album_title.trim().to_string())
                .or_else(|| (!track.artist.trim().is_empty()).then(|| track.artist.trim().to_string())),
            (!feed_url.trim().is_empty()).then(|| feed_url.trim().to_string()),
            (*episode_id > 0).then(|| episode_id.to_string()),
            (*feed_id > 0).then_some(*feed_id),
        ),
        _ => (
            (!track.artist.trim().is_empty()).then(|| track.artist.trim().to_string()),
            None,
            None,
            None,
        ),
    };

    let feed_guid = lookup_cached_feed_guid(feed_id, feed_url.as_deref());
    let sender_name = lookup_current_sender_name();

    BoostContext {
        podcast_name,
        episode_name: (!track.title.trim().is_empty()).then(|| track.title.trim().to_string()),
        feed_guid,
        episode_guid,
        feed_url,
        feed_id,
        sender_name,
        message: comment
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        action: Some(action.to_string()),
        timestamp_secs,
    }
}

fn lookup_cached_feed_guid(feed_id: Option<u64>, feed_url: Option<&str>) -> Option<String> {
    #[cfg(feature = "podcasts")]
    {
        use dioxus::signals::ReadableExt;
        if dioxus::core::Runtime::try_current().is_some() {
            let norm_url = feed_url.map(|u| u.trim().trim_end_matches('/'));
            let subs = crate::stores::audio::podcast_subscription::PODCAST_SUBS.peek();
            for sub in &subs.subscriptions {
                let id_match = feed_id.is_some() && sub.podcast_id == feed_id;
                let url_match = norm_url.is_some_and(|u| {
                    sub.feed_url
                        .as_deref()
                        .map(|s| s.trim().trim_end_matches('/'))
                        .is_some_and(|su| su.eq_ignore_ascii_case(u))
                });
                if (id_match || url_match)
                    && let Some(guid) = sub
                        .podcast_guid
                        .as_deref()
                        .map(str::trim)
                        .filter(|g| !g.is_empty())
                {
                    return Some(guid.to_string());
                }
            }
        }
    }
    #[cfg(not(feature = "podcasts"))]
    let _ = (feed_id, feed_url);
    None
}

fn lookup_current_sender_name() -> Option<String> {
    dioxus::core::Runtime::try_current()?;
    let pk = crate::stores::auth_store::get_pubkey()?;
    let profile = crate::stores::profiles::get_cached_profile(&pk)?;
    profile
        .display_name
        .as_deref()
        .or(profile.name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn distribute_proportional(
    indices_and_splits: &[(usize, u32)],
    budget_sats: u64,
    total_sats: u64,
    out_amounts: &mut [u64],
    out_percentages: &mut [u32],
) {
    let total_split: u64 = indices_and_splits
        .iter()
        .try_fold(0u64, |acc, &(_, s)| acc.checked_add(s as u64))
        .unwrap_or(0);
    if total_split == 0 || budget_sats == 0 {
        return;
    }
    let mut remaining_sats = budget_sats;
    let mut remaining_split = total_split;
    let len = indices_and_splits.len();
    for (pos, &(orig_idx, split_val)) in indices_and_splits.iter().enumerate() {
        let amount = if pos == len - 1 {
            remaining_sats
        } else {
            ((remaining_sats as f64) * (split_val as f64) / (remaining_split as f64))
                .round()
                .min(remaining_sats as f64) as u64
        };
        remaining_sats = remaining_sats.saturating_sub(amount);
        remaining_split = remaining_split.saturating_sub(split_val as u64);
        out_amounts[orig_idx] = amount;
        out_percentages[orig_idx] = if total_sats > 0 {
            ((amount as f64 / total_sats as f64) * 100.0).round() as u32
        } else {
            0
        };
    }
}

/// Calculate Podcasting 2.0 V4V splits.
///
/// Follows the Podcasting 2.0 `<podcast:value>` specification:
/// - A single recipient always receives 100% of `total_sats`, even if its
///   `split` is `0`.
/// - When multiple recipients are present, `fee == Some(true)` recipients are
///   deducted off the top as percentages of `total_sats` (capped at 100%,
///   scaled proportionally if fee splits sum to ≥ 100% or if there are no
///   non-fee recipients), and the remaining budget is split proportionally
///   across non-fee recipients by their `split` shares.
pub fn calculate_splits(value_block: &ValueBlock, total_sats: u64) -> Vec<RecipientSplit> {
    if value_block.recipients.is_empty() || total_sats == 0 {
        return Vec::new();
    }
    let recipients = &value_block.recipients[..value_block.recipients.len().min(MAX_V4V_RECIPIENTS)];
    if recipients.len() == 1 {
        return vec![RecipientSplit {
            recipient: recipients[0].clone(),
            amount_sats: total_sats,
            percentage: 100,
        }];
    }

    let n = recipients.len();
    let mut amounts = vec![0u64; n];
    let mut percentages = vec![0u32; n];

    let mut fee_entries: Vec<(usize, u32)> = Vec::new();
    let mut normal_entries: Vec<(usize, u32)> = Vec::new();
    for (idx, recipient) in recipients.iter().enumerate() {
        if recipient.fee == Some(true) {
            fee_entries.push((idx, recipient.split));
        } else {
            normal_entries.push((idx, recipient.split));
        }
    }

    let fee_split_sum: u64 = fee_entries
        .iter()
        .try_fold(0u64, |acc, &(_, s)| acc.checked_add(s as u64))
        .unwrap_or(u64::MAX);
    let normal_split_sum: u64 = normal_entries
        .iter()
        .try_fold(0u64, |acc, &(_, s)| acc.checked_add(s as u64))
        .unwrap_or(0);

    if fee_split_sum == 0 && normal_split_sum == 0 {
        return Vec::new();
    }

    if normal_entries.is_empty() || normal_split_sum == 0 {
        // Only fee recipients have non-zero shares: divide entire total among them.
        distribute_proportional(
            &fee_entries,
            total_sats,
            total_sats,
            &mut amounts,
            &mut percentages,
        );
    } else if fee_split_sum >= 100 {
        // Fees consume 100% of the transaction: scale proportionally among fee recipients.
        distribute_proportional(
            &fee_entries,
            total_sats,
            total_sats,
            &mut amounts,
            &mut percentages,
        );
    } else {
        // Deduct fee percentages off the top of `total_sats`, then split the
        // remaining sats proportionally among non-fee recipients.
        let mut remaining_sats = total_sats;
        for &(orig_idx, split_val) in &fee_entries {
            if split_val == 0 || remaining_sats == 0 {
                continue;
            }
            let fee_amount = ((total_sats as f64) * (split_val as f64) / 100.0)
                .round()
                .min(remaining_sats as f64) as u64;
            remaining_sats = remaining_sats.saturating_sub(fee_amount);
            amounts[orig_idx] = fee_amount;
            percentages[orig_idx] = split_val;
        }
        distribute_proportional(
            &normal_entries,
            remaining_sats,
            total_sats,
            &mut amounts,
            &mut percentages,
        );
    }

    recipients
        .iter()
        .enumerate()
        .map(|(idx, recipient)| RecipientSplit {
            recipient: recipient.clone(),
            amount_sats: amounts[idx],
            percentage: percentages[idx],
        })
        .collect()
}

fn build_boost_metadata(
    split: &RecipientSplit,
    total_sats: u64,
    ctx: &BoostContext,
) -> BoostMetadata {
    let action: &'static str = match ctx.action.as_deref() {
        Some("stream") => "stream",
        _ => "boost",
    };
    BoostMetadata {
        action,
        value_msat_total: total_sats.saturating_mul(1000),
        value_msat: split.amount_sats.saturating_mul(1000),
        app_name: Some("nostr.blue".to_string()),
        app_version: None,
        sender_name: ctx.sender_name.clone(),
        message: ctx.message.clone(),
        podcast: ctx.podcast_name.clone(),
        episode: ctx.episode_name.clone(),
        guid: ctx.feed_guid.clone(),
        episode_guid: ctx.episode_guid.clone(),
        url: ctx.feed_url.clone(),
        feed_id: ctx.feed_id,
        ts: ctx.timestamp_secs,
        time: ctx.timestamp_secs.map(|s| {
            let h = s / 3600;
            let m = (s % 3600) / 60;
            let sec = s % 60;
            format!("{h:02}:{m:02}:{sec:02}")
        }),
        recipient_name: split.recipient.name.clone(),
    }
}

/// Build the LNURL-pay callback URL with `amount` and an optional URL-encoded
/// `comment` truncated to the recipient server's `commentAllowed` limit.
fn append_lnurl_query_params(
    callback_url: &mut reqwest::Url,
    amount_msats: u64,
    comment: Option<&str>,
    comment_allowed: Option<u64>,
) {
    let mut pairs = callback_url.query_pairs_mut();
    pairs.append_pair("amount", &amount_msats.to_string());
    if let Some(msg) = comment.map(str::trim).filter(|s| !s.is_empty())
        && let Some(max_chars) = comment_allowed.filter(|&m| m > 0)
    {
        let truncated: String = msg.chars().take(max_chars as usize).collect();
        if !truncated.is_empty() {
            pairs.append_pair("comment", &truncated);
        }
    }
}

async fn resolve_lnurl_invoice(
    address: &str,
    amount_sats: u64,
    comment: Option<&str>,
) -> Result<String, String> {
    // Use standard LNURL-pay resolution (`fetch_lnurl_pay_info_simple`) rather
    // than NIP-57 `get_lnurl_pay_info`, since Podcasting 2.0 `type="lnaddress"`
    // endpoints do not require `allowsNostr: true`.
    let lnurl_endpoint = lnurl::lud16_to_url(address)
        .map_err(|e| format!("Invalid Lightning Address '{}': {}", address, e))?;
    let info = lnurl::fetch_lnurl_pay_info_simple(&lnurl_endpoint)
        .await
        .map_err(|e| format!("LNURL resolution failed for {}: {:?}", address, e))?;
    let amount_msats = amount_sats
        .checked_mul(1000)
        .ok_or_else(|| format!("Amount {} sats overflows msats for {}", amount_sats, address))?;
    if amount_msats < info.min_sendable || amount_msats > info.max_sendable {
        return Err(format!(
            "Amount {} out of range for {} (min {} max {})",
            amount_sats, address, info.min_sendable / 1000, info.max_sendable / 1000
        ));
    }
    // The callback comes from remote LNURL metadata: require HTTPS (or
    // http://*.onion only when a native Tor/SOCKS5 proxy is configured),
    // forbid embedded credentials, and reject private/local hosts (SSRF).
    let mut callback_url = validate_outbound_url(&info.callback, true)
        .map_err(|e| format!("Unsafe LNURL callback for {}: {}", address, e))?;
    append_lnurl_query_params(&mut callback_url, amount_msats, comment, info.comment_allowed);
    let client = http_client()
        .map_err(|e| format!("HTTP client init failed for {}: {}", address, e))?;
    let response = send_with_timeout(
        client.get(callback_url.as_str()),
        &format!("fetch V4V invoice for {address}"),
    )
    .await?;
    if !response.status().is_success() {
        return Err(format!(
            "Invoice request returned HTTP {} for {}",
            response.status(),
            address
        ));
    }
    let invoice_response: serde_json::Value =
        read_response_json_bounded(response, MAX_V4V_CALLBACK_JSON_BYTES)
            .await
            .map_err(|e| format!("Invalid invoice response for {}: {}", address, e))?;
    if let Some(error) = invoice_response.get("status").and_then(|v| v.as_str())
        && error.to_uppercase() == "ERROR"
    {
        let reason = invoice_response
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown error");
        return Err(format!("Invoice error for {}: {}", address, reason));
    }
    let pr = invoice_response
        .get("pr")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("No invoice in response for {}", address))?;
    let expectation = InvoiceExpectation::for_sats(amount_sats)?;
    validate_invoice(pr, expectation)
        .map_err(|e| format!("Invalid bolt11 invoice for {}: {}", address, e))?;
    Ok(pr.to_string())
}

/// Pay one V4V split recipient with strict 3-state verification (`Paid`,
/// `Uncertain`, `Failed`) using `pay_invoice_verified` or `pay_keysend_verified`.
pub async fn pay_recipient_via_nwc_verified(
    split: &RecipientSplit,
    total_sats: u64,
    ctx: &BoostContext,
) -> RecipientPaymentOutcome {
    let meta = build_boost_metadata(split, total_sats, ctx);
    let recipient_kind = split.recipient.recipient_type.trim().to_ascii_lowercase();
    let is_lnaddress = recipient_kind == "lnaddress" || split.recipient.address.contains('@');
    if is_lnaddress {
        let invoice = match resolve_lnurl_invoice(
            &split.recipient.address,
            split.amount_sats,
            ctx.message.as_deref(),
        )
        .await
        {
            Ok(inv) => inv,
            Err(e) => return RecipientPaymentOutcome::Failed(e),
        };
        // Route `lnaddress` splits through the user's ranked BTC Lightning rails
        // (Spark, NWC, CLINK Debit, Cashu -> Lightning; skip interactive WebLN popups on V4V splits).
        return match lightning_dispatch::pay_bolt11_by_priority(&invoice, split.amount_sats, false)
            .await
        {
            InstantLightningOutcome::Paid { rail_label, .. } => {
                log::info!(
                    "V4V payment sent via {rail_label}: {} sats to {} (lnaddress)",
                    split.amount_sats,
                    split.recipient.address
                );
                RecipientPaymentOutcome::Paid
            }
            InstantLightningOutcome::Ambiguous { reason, .. } => {
                RecipientPaymentOutcome::Uncertain(format!(
                    "Payment to {} unconfirmed: {}",
                    split.recipient.address, reason
                ))
            }
            InstantLightningOutcome::NoReadyRail => RecipientPaymentOutcome::Failed(
                "No instant Lightning wallet ready (configure Spark, NWC, CLINK Debit, or Cashu in Payments Settings)"
                    .to_string(),
            ),
            InstantLightningOutcome::AllFailed(errs) => {
                let detail = errs
                    .into_iter()
                    .map(|(r, e)| format!("{r}: {e}"))
                    .collect::<Vec<_>>()
                    .join("; ");
                RecipientPaymentOutcome::Failed(detail)
            }
        };
    }
    match recipient_kind.as_str() {
        "node" => {
            if !nwc_store::is_connected() {
                return RecipientPaymentOutcome::Failed(
                    "Node keysend splits require an NWC wallet connection (Spark & Cashu support Lightning Address splits)"
                        .to_string(),
                );
            }
            let node_pubkey = split.recipient.address.trim();
            if node_pubkey.len() != 66
                || (!node_pubkey.starts_with("02") && !node_pubkey.starts_with("03"))
                || !node_pubkey.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return RecipientPaymentOutcome::Failed(format!(
                    "Invalid Lightning node public key for keysend: expected 66-char compressed hex pubkey, got '{}'",
                    node_pubkey
                ));
            }
            let blip_json = build_blip10_json(&meta);
            let custom_records = build_custom_records(
                &blip_json,
                split.recipient.custom_key.as_deref(),
                split.recipient.custom_value.as_deref(),
            );
            // NIP-47 `pay_keysend` requires hex-encoded TLV record values.
            let tlv_records: Vec<KeysendTLVRecord> = custom_records
                .into_iter()
                .map(|r| KeysendTLVRecord {
                    tlv_type: r.tlv_type,
                    value: hex::encode(r.value.as_bytes()),
                })
                .collect();
            let Some(amount_msats) = split.amount_sats.checked_mul(1000) else {
                return RecipientPaymentOutcome::Failed(format!(
                    "V4V keysend amount {} sats overflows msats for {}",
                    split.amount_sats, node_pubkey
                ));
            };
            match nwc_store::pay_keysend_verified(
                node_pubkey.to_string(),
                amount_msats,
                tlv_records,
            )
            .await
            {
                nwc_store::NwcPayOutcome::Paid { .. } => {
                    log::info!(
                        "V4V keysend sent: {} sats to {} (node)",
                        split.amount_sats,
                        node_pubkey
                    );
                    RecipientPaymentOutcome::Paid
                }
                nwc_store::NwcPayOutcome::Ambiguous(msg) => {
                    RecipientPaymentOutcome::Uncertain(msg)
                }
                nwc_store::NwcPayOutcome::Failed(e) => RecipientPaymentOutcome::Failed(e),
            }
        }
        _ => RecipientPaymentOutcome::Failed(format!(
            "Unknown recipient type: {}",
            split.recipient.recipient_type
        )),
    }
}

/// Publish a public NIP-73 Kind-1 boostagram note when the user opts in after
/// a confirmed V4V boost, aborting if the account session changed since boost
/// initiation.
pub async fn publish_nip73_boostagram(
    track: &crate::stores::music_player::MusicTrack,
    amount_sats: u64,
    comment: &str,
    session_gen: u64,
) -> Result<String, String> {
    use nostr_sdk::prelude::{EventBuilder, Kind, Tag};

    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed before publishing boostagram".to_string());
    }
    if !crate::stores::nostr_client::has_signer() {
        return Err("Sign in to publish a boostagram note".to_string());
    }
    let mut tags: Vec<Tag> = vec![
        Tag::hashtag("boostagram"),
        Tag::custom("amount", [format!("{}", amount_sats.saturating_mul(1000))]),
    ];
    match &track.source {
        crate::stores::nostr_music::TrackSource::RssPodcast {
            episode_guid,
            feed_url,
            ..
        } => {
            if !episode_guid.is_empty() {
                tags.push(Tag::custom("i", [format!("podcast:item:guid:{episode_guid}")]));
                tags.push(Tag::custom("k", ["podcast:item:guid"]));
            }
            if !feed_url.is_empty() {
                tags.push(Tag::custom("r", [feed_url.clone()]));
            }
        }
        crate::stores::nostr_music::TrackSource::RssMusic {
            episode_id,
            feed_url,
            ..
        } => {
            tags.push(Tag::custom("i", [format!("podcast:item:{episode_id}")]));
            tags.push(Tag::custom("k", ["podcast:item"]));
            if !feed_url.is_empty() {
                tags.push(Tag::custom("r", [feed_url.clone()]));
            }
        }
        _ => {}
    }

    let body = if comment.trim().is_empty() {
        format!(
            "Boosted {} sats to \"{}\" by {} #boostagram",
            amount_sats, track.title, track.artist
        )
    } else {
        format!(
            "{}\n\n— Boosted {} sats to \"{}\" by {} #boostagram",
            comment.trim(),
            amount_sats,
            track.title,
            track.artist
        )
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed before publishing boostagram".to_string());
    }
    let builder = EventBuilder::new(Kind::TextNote, body).tags(tags);
    let ev = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("boostagram".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to publish boostagram: {e}"))?;
    Ok(ev.id.to_hex())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn recipient(name: &str, split: u32, fee: Option<bool>) -> ValueRecipient {
        ValueRecipient {
            name: Some(name.to_string()),
            recipient_type: "node".to_string(),
            address: format!("02{name}"),
            split,
            custom_key: None,
            custom_value: None,
            fee,
        }
    }

    #[test]
    fn single_recipient_receives_100_percent_even_with_zero_split() {
        let block = ValueBlock {
            recipients: vec![recipient("Host", 0, None)],
            ..Default::default()
        };
        let splits = calculate_splits(&block, 500);
        assert_eq!(splits.len(), 1);
        assert_eq!(splits[0].amount_sats, 500);
        assert_eq!(splits[0].percentage, 100);
    }

    #[test]
    fn fee_recipients_are_deducted_off_the_top_before_normal_splits() {
        let block = ValueBlock {
            recipients: vec![
                recipient("Host", 50, None),
                recipient("Co-Host", 50, None),
                recipient("AppFee", 1, Some(true)),
            ],
            ..Default::default()
        };
        let splits = calculate_splits(&block, 1_000);
        assert_eq!(splits.len(), 3);
        assert_eq!(splits[0].amount_sats, 495);
        assert_eq!(splits[1].amount_sats, 495);
        assert_eq!(splits[2].amount_sats, 10);
        assert_eq!(splits[2].percentage, 1);
        let sum: u64 = splits.iter().map(|s| s.amount_sats).sum();
        assert_eq!(sum, 1_000);
    }

    #[test]
    fn excessive_fee_splits_cap_at_total_sats() {
        let block = ValueBlock {
            recipients: vec![
                recipient("Host", 100, None),
                recipient("FeeA", 60, Some(true)),
                recipient("FeeB", 60, Some(true)),
            ],
            ..Default::default()
        };
        let splits = calculate_splits(&block, 1_000);
        assert_eq!(splits[0].amount_sats, 0);
        assert_eq!(splits[1].amount_sats + splits[2].amount_sats, 1_000);
    }

    #[test]
    fn lnurl_query_params_encode_and_truncate_comment() {
        let mut url = reqwest::Url::parse("https://wallet.example/cb?foo=bar").unwrap();
        append_lnurl_query_params(&mut url, 21_000, Some("Great episode! & more"), Some(14));
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(pairs.get("foo").map(String::as_str), Some("bar"));
        assert_eq!(pairs.get("amount").map(String::as_str), Some("21000"));
        assert_eq!(pairs.get("comment").map(String::as_str), Some("Great episode!"));
        // Ensure raw query URL-encoded the space/exclamation cleanly.
        assert!(url.as_str().contains("comment=Great+episode%21") || url.as_str().contains("comment=Great%20episode%21"));

        // commentAllowed = 0 or None omits comment.
        let mut url_no_comment = reqwest::Url::parse("https://wallet.example/cb").unwrap();
        append_lnurl_query_params(&mut url_no_comment, 10_000, Some("hello"), Some(0));
        assert!(!url_no_comment.as_str().contains("comment="));
    }

    #[test]
    fn build_boost_context_populates_podcast_metadata() {
        let track = crate::stores::music_player::MusicTrack {
            id: "rss-1".to_string(),
            title: "Episode 42".to_string(),
            artist: "Host".to_string(),
            album: None,
            media_url: "https://cdn.example/ep42.mp3".to_string(),
            album_art_url: None,
            artist_art_url: None,
            duration: Some(1800),
            artist_id: None,
            album_id: None,
            artist_npub: None,
            source: crate::stores::nostr_music::TrackSource::RssPodcast {
                feed_url: "https://show.example/rss.xml".to_string(),
                podcast_id: Some(9876),
                episode_guid: "ep-guid-42".to_string(),
                podcast_title: "The Value Show".to_string(),
            },
            msat_total: None,
            created_at: None,
            is_podcast: true,
            is_live_stream: false,
            value_block: None,
            chapters_url: None,
            transcripts: Vec::new(),
            description: None,
            alternate_enclosures: Vec::new(),
        };
        let ctx = build_boost_context(&track, "boost", Some("Love it!"), Some(125));
        assert_eq!(ctx.podcast_name.as_deref(), Some("The Value Show"));
        assert_eq!(ctx.episode_name.as_deref(), Some("Episode 42"));
        assert_eq!(ctx.feed_url.as_deref(), Some("https://show.example/rss.xml"));
        assert_eq!(ctx.episode_guid.as_deref(), Some("ep-guid-42"));
        assert_eq!(ctx.feed_id, Some(9876));
        assert_eq!(ctx.message.as_deref(), Some("Love it!"));
        assert_eq!(ctx.timestamp_secs, Some(125));
    }

    #[test]
    fn publish_nip73_boostagram_rejects_stale_session_before_signing() {
        let track = crate::stores::music_player::MusicTrack {
            id: "rss-stale".to_string(),
            title: "Episode".to_string(),
            artist: "Host".to_string(),
            album: None,
            media_url: "https://cdn.example/ep.mp3".to_string(),
            album_art_url: None,
            artist_art_url: None,
            duration: Some(60),
            artist_id: None,
            album_id: None,
            artist_npub: None,
            source: crate::stores::nostr_music::TrackSource::RssPodcast {
                feed_url: "https://show.example/rss.xml".to_string(),
                podcast_id: None,
                episode_guid: "guid-1".to_string(),
                podcast_title: "Show".to_string(),
            },
            msat_total: None,
            created_at: None,
            is_podcast: true,
            is_live_stream: false,
            value_block: None,
            chapters_url: None,
            transcripts: Vec::new(),
            description: None,
            alternate_enclosures: Vec::new(),
        };
        let stale_gen = crate::stores::auth_store::session_generation().wrapping_sub(1);
        let err = futures::executor::block_on(publish_nip73_boostagram(
            &track, 100, "hi", stale_gen,
        ))
        .expect_err("stale session must abort before signing");
        assert!(err.contains("session changed"), "unexpected error: {err}");
    }
}
