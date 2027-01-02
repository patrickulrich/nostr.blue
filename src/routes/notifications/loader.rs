use nostrblue_protocol::CompactSortExt;
use super::NotificationType;
use crate::error::NostrBlueError;
use crate::stores::{auth_store, nostr_client, notifications as notif_store};
use nostr_sdk::prelude::{Event as NostrEvent, Filter, Kind, Timestamp};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Zap amount in whole sats from a verified zap receipt (kind 9735) addressed
/// to `my_pubkey`. The bolt11 invoice is the only source of the amount, and
/// fails closed when `my_pubkey` is `None`.
pub(super) fn extract_zap_amount(
    event: &NostrEvent,
    my_pubkey: Option<&nostr::key::PublicKey>,
) -> Option<u64> {
    let recipient = my_pubkey?;
    crate::services::aggregation::extract_zap_amount_for_recipient(event, recipient)
}

/// Extract verified satoshis from a NIP-61 Nutzap event (`kind 9321`).
///
/// Fails closed (returns `None` = 0 counted sats) unless the user's `kind 10019`
/// nutzap info is loaded, the event's `"u"` mint URL matches one of the user's
/// trusted mints, AND the event has a verified/redeemed record in `PENDING_NUTZAPS`
/// (never trusting raw unverified `"proof"` JSON from arbitrary relays/mints).
#[cfg(feature = "cashu")]
pub(super) fn extract_nutzap_amount(event: &NostrEvent) -> Option<u64> {
    use crate::stores::cashu::{MY_NUTZAP_INFO, PENDING_NUTZAPS};
    use crate::stores::cashu::nutzap::NutzapStatus;
    use dioxus::prelude::ReadableExt;

    let info = MY_NUTZAP_INFO.peek().clone()?;
    let mint_url = event
        .tags
        .iter()
        .find(|t| t.kind() == "u")
        .and_then(|t| t.content())
        .map(|u| u.trim().trim_end_matches('/').to_ascii_lowercase())?;
    let mint_trusted = info.mints.iter().any(|m| {
        m.url
            .trim()
            .trim_end_matches('/')
            .eq_ignore_ascii_case(&mint_url)
    });
    if !mint_trusted {
        return None;
    }

    let event_id_hex = event.id.to_hex();
    let pending = PENDING_NUTZAPS.peek();
    let rec = pending
        .iter()
        .find(|p| p.event_id.eq_ignore_ascii_case(&event_id_hex))?;
    if !matches!(rec.status, NutzapStatus::Redeemed) {
        return None;
    }
    (rec.amount > 0).then_some(rec.amount)
}

/// Helper to get timestamp from notification.
pub(super) fn get_timestamp(notification: &NotificationType) -> u64 {
    get_event(notification).created_at.as_secs()
}

/// Helper to get event ID from notification.
pub(super) fn get_event_id(notification: &NotificationType) -> nostr::event::EventId {
    get_event(notification).id
}

/// Underlying Nostr event of a classified notification.
pub(super) fn get_event(notification: &NotificationType) -> &NostrEvent {
    match notification {
        NotificationType::Mention(e)
        | NotificationType::Reply(e)
        | NotificationType::Reaction(e)
        | NotificationType::Repost(e)
        | NotificationType::Quote(e)
        | NotificationType::Zap(e)
        | NotificationType::Bolt12Zap(e)
        | NotificationType::OnchainZap(e)
        | NotificationType::BadgeAward(e)
        | NotificationType::Highlight(e)
        | NotificationType::WikiMergeRequest(e)
        | NotificationType::AttestationRequest(e)
        | NotificationType::EventInvite(e)
        | NotificationType::EventRsvp(e)
        | NotificationType::EventUpdate(e) => e,
        #[cfg(feature = "cashu")]
        NotificationType::Nutzap(e) => e,
        #[cfg(feature = "scruple")]
        NotificationType::ScrupleTip(e) => e,
        #[cfg(feature = "bch")]
        NotificationType::BchTip(e) => e,
    }
}

/// Best-effort hex pubkey of the human actor behind a notification (accounting
/// for NIP-57 zap request senders while returning `None` for anonymous/private zaps).
pub(super) fn extract_actor_pubkey(notification: &NotificationType) -> Option<String> {
    use crate::utils::nips::dip03;
    match notification {
        NotificationType::Zap(e) => dip03::parse_description_event(e).and_then(|req| {
            matches!(dip03::classify_anon(&req), dip03::AnonKind::None)
                .then(|| req.pubkey.to_hex())
        }),
        NotificationType::Bolt12Zap(e) => nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(e)
            .ok()
            .filter(|v| v.offer_crypto_bound)
            .and_then(|v| v.payer_pubkey),
        NotificationType::OnchainZap(e) => Some(e.pubkey.to_hex()),
        #[cfg(feature = "bch")]
        NotificationType::BchTip(e) => Some(e.pubkey.to_hex()),
        other => Some(get_event(other).pubkey.to_hex()),
    }
}

/// Classify a candidate Bitcoin Cash tip event (`kind:9323` or legacy `kind:9735` `#bch-tip`).
///
/// Mirrors the NIP-57 Lightning zap notification pattern: retains the candidate event in
/// `notifications`, triggers async CashAddr discovery + Fulcrum verification, and gates
/// visibility strictly fail-closed inside `processed_feed` (which reacts to
/// `VERIFIED_BCH_TIPS_VERSION`).
fn classify_bch_tip_notification(
    event: &NostrEvent,
    my_pubkey: &str,
) -> Option<NotificationType> {
    #[cfg(feature = "bch")]
    {
        let parsed = nostrblue_protocol::bch_tips::parse_bch_tip_event(event).ok()?;
        if !parsed.recipient_pubkey.eq_ignore_ascii_case(my_pubkey) {
            return None;
        }
        // Skip self-tips.
        if event.pubkey.to_hex().eq_ignore_ascii_case(my_pubkey) {
            return None;
        }
        let mut addrs = crate::stores::bch::all_own_receive_addresses();
        if let Some(info) = crate::stores::bch::peek_recipient_info(my_pubkey) {
            for a in info.addresses {
                if !addrs.iter().any(|e| e.eq_ignore_ascii_case(&a)) {
                    addrs.push(a);
                }
            }
        }
        if addrs.is_empty() {
            crate::stores::bch::park_tip_events_awaiting_address(
                my_pubkey,
                std::slice::from_ref(event),
            );
            crate::stores::bch::queue_bch_address_request(my_pubkey.to_string());
        } else if crate::stores::bch::get_verified_bch_tip(
            &parsed.txid,
            my_pubkey,
            parsed.target_event_id.as_deref(),
        )
        .is_none()
        {
            crate::stores::bch::enqueue_bch_tip_verification(&[(event.clone(), addrs)]);
        }
        Some(NotificationType::BchTip(event.clone()))
    }
    #[cfg(not(feature = "bch"))]
    {
        let _ = (event, my_pubkey);
        None
    }
}

/// Classify a raw Nostr event into a typed [`NotificationType`] for `my_pubkey`.
pub(super) fn classify_notification(
    event: &NostrEvent,
    my_pubkey: &str,
) -> Option<NotificationType> {
    // Skip self-notifications (except zap receipts whose signer is the LNURL provider).
    if event.kind != Kind::ZapReceipt && event.pubkey.to_hex().eq_ignore_ascii_case(my_pubkey) {
        return None;
    }

    match event.kind {
        Kind::TextNote => {
            let has_quote = event.tags.iter().any(|tag| {
                matches!(
                    nostr::nips::nip18::Nip18Tag::try_from(tag),
                    Ok(nostr::nips::nip18::Nip18Tag::Quote { .. })
                )
            });
            if has_quote {
                return Some(NotificationType::Quote(event.clone()));
            }
            let is_reply = crate::utils::event::is_thread_reply(event);
            if is_reply {
                Some(NotificationType::Reply(event.clone()))
            } else {
                Some(NotificationType::Mention(event.clone()))
            }
        }
        Kind::Comment | Kind::Custom(1244) => Some(NotificationType::Reply(event.clone())),
        Kind::Custom(20)
        | Kind::Custom(21)
        | Kind::Custom(22)
        | Kind::Custom(1068)
        | Kind::Custom(1222)
        | Kind::LongFormTextNote => Some(NotificationType::Mention(event.clone())),
        Kind::Reaction => Some(NotificationType::Reaction(event.clone())),
        Kind::Repost | Kind::GenericRepost => Some(NotificationType::Repost(event.clone())),
        Kind::ZapReceipt => {
            // Legacy BCH tips reuse kind:9735 with `["t", "bch-tip"]` and NO `bolt11`.
            // Never let them fall through as Lightning `NotificationType::Zap`!
            if nostrblue_protocol::bch_tips::is_legacy_bch_tip_event(event) {
                return classify_bch_tip_notification(event, my_pubkey);
            }
            // Skip self-zaps where the zap request sender is the viewer.
            if let Some(req) = crate::utils::nips::dip03::parse_description_event(event)
                && matches!(
                    crate::utils::nips::dip03::classify_anon(&req),
                    crate::utils::nips::dip03::AnonKind::None
                )
                && req.pubkey.to_hex().eq_ignore_ascii_case(my_pubkey)
            {
                return None;
            }
            Some(NotificationType::Zap(event.clone()))
        }
        Kind::Custom(k) if k == nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP => {
            let verified = nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(event).ok()?;
            if !verified.offer_crypto_bound
                || !verified.recipient_pubkey.eq_ignore_ascii_case(my_pubkey)
            {
                return None;
            }
            if verified
                .payer_pubkey
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(my_pubkey))
            {
                return None;
            }
            // Mirror NIP-57 / BCH tip loading: retain the verified candidate and kick off
            // async `kind:10058` offer resolution when not yet bound; visibility stays
            // strictly fail-closed in `processed_feed`, `summary`, `grouping`, and `cards`.
            if crate::stores::bolt12_store::check_recipient_offer_binding(
                my_pubkey,
                &verified.offer,
            ) != crate::stores::bolt12_store::Bolt12OfferBinding::Bound
                && crate::stores::bolt12_store::fresh_cached_bolt12_offers(my_pubkey).is_none()
            {
                crate::stores::bolt12_store::request_bolt12_offers_resolution(my_pubkey);
            }
            Some(NotificationType::Bolt12Zap(event.clone()))
        }
        Kind::Custom(k) if k == nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP => {
            let parsed = nostrblue_protocol::nips::nip_bc::parse_onchain_zap_event(event).ok()?;
            if !parsed.recipient_pubkey.eq_ignore_ascii_case(my_pubkey) {
                return None;
            }
            Some(NotificationType::OnchainZap(event.clone()))
        }
        #[cfg(feature = "cashu")]
        Kind::Custom(9321) => Some(NotificationType::Nutzap(event.clone())),
        Kind::Custom(k) if k == nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP => {
            // Fail closed matching NIP-57: suppress Scruple tip notifications unless
            // `feature = "scruple"` is enabled, the signed-in user's `kind:10022` config
            // is primed, the event matches it, and strictly verified note commitments sum > 0.
            #[cfg(feature = "scruple")]
            {
                let Some(cfg) = crate::stores::scruple::peek_tip_config(my_pubkey) else {
                    crate::stores::scruple::queue_tip_config_request(my_pubkey.to_string());
                    return None;
                };
                let (verified_grains, has_unverified) =
                    verified_scruple_tip_grains(event, &cfg);
                if has_unverified {
                    crate::stores::scruple::enqueue_mode2_tip_verification(&[(
                        event.clone(),
                        cfg,
                    )]);
                }
                if verified_grains > 0 {
                    Some(NotificationType::ScrupleTip(event.clone()))
                } else {
                    None
                }
            }
            #[cfg(not(feature = "scruple"))]
            {
                None
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::bch_tips::KIND_BCH_TIP => {
            classify_bch_tip_notification(event, my_pubkey)
        }
        Kind::BadgeAward => {
            if crate::utils::nip58::badge_award_is_authentic(event) {
                Some(NotificationType::BadgeAward(event.clone()))
            } else {
                None
            }
        }
        Kind::Custom(9802) => Some(NotificationType::Highlight(event.clone())),
        Kind::Custom(818) => Some(NotificationType::WikiMergeRequest(event.clone())),
        Kind::Custom(k) if k == nostrblue_protocol::attestations::KIND_ATTESTATION_REQUEST => {
            Some(NotificationType::AttestationRequest(event.clone()))
        }
        Kind::Custom(k)
            if k == nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT
                || k == nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT =>
        {
            if let Ok(cal) = crate::utils::nip52::parse_calendar_event(event) {
                if cal.is_cancelled()
                    || crate::stores::calendar_store::get_my_rsvp(&cal.coordinate).is_some()
                {
                    Some(NotificationType::EventUpdate(event.clone()))
                } else {
                    Some(NotificationType::EventInvite(event.clone()))
                }
            } else {
                None
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::nip52::KIND_CALENDAR_RSVP => {
            Some(NotificationType::EventRsvp(event.clone()))
        }
        _ => None,
    }
}

/// Sum strictly those notes inside a `kind:9322` Scruple Tip event whose commitment `cm` has
/// passed federation verification (`P0-8`). Returns `(verified_grains, has_unverified_notes)`
/// so a multi-note token bundling 1 real 1-grain note + 1 forged 1-XSL note NEVER inflates
/// notification display amounts.
#[cfg(feature = "scruple")]
pub(super) fn verified_scruple_tip_grains(
    event: &NostrEvent,
    cfg: &nostrblue_protocol::scruple_tips::ScrupleTipConfig,
) -> (u64, bool) {
    let tally = nostrblue_protocol::scruple_tips::collect_verified_tips(
        std::slice::from_ref(event),
        cfg,
    );
    if tally.tip_count == 0 {
        return (0, false);
    }
    let Ok(parsed) = nostrblue_protocol::scruple_tips::parse_tip_event(event) else {
        return (0, false);
    };
    let mut verified_grains = 0u64;
    let mut has_unverified = false;
    let mut seen_cms = HashSet::<[u8; 32]>::new();
    for note in &parsed.token.notes {
        let Ok(cm) = note.commitment(&parsed.token.fed_id) else {
            continue;
        };
        if !seen_cms.insert(cm) {
            continue;
        }
        if crate::stores::scruple::is_tip_commitment_verified(&cm) {
            verified_grains = verified_grains.saturating_add(note.amount);
        } else {
            has_unverified = true;
        }
    }
    (verified_grains, has_unverified)
}

/// Page size for one notifications query. Every READ relay answers the same
/// `limit`-bounded page, so the initial load costs one bounded, newest-first
/// index scan per relay regardless of account age.
const NOTIFICATIONS_PAGE_LIMIT: usize = 100;

/// Build the notifications query filter for the signed-in user.
///
/// Both the initial load and pagination are bounded by count, not time: the
/// `#p` scope plus a relay-side `limit` makes each page a bounded, newest-first
/// scan per relay.
pub(super) fn build_notifications_filter(
    pubkey: nostr::key::PublicKey,
    until: Option<u64>,
) -> Filter {
    let mut filter = Filter::new()
        .kinds(notif_store::notification_subscription_kinds())
        .pubkey(pubkey)
        .limit(NOTIFICATIONS_PAGE_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    filter
}

/// Instant 0ms local SDK database hydration for frame-0 SWR painting before
/// network relay streaming completes.
pub(super) async fn load_cached_notifications() -> Vec<NotificationType> {
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        return Vec::new();
    };
    let Ok(pubkey) = nostr::key::PublicKey::parse(&pubkey_str) else {
        return Vec::new();
    };
    let filter = build_notifications_filter(pubkey, None).limit(200);
    let Ok(events) = nostr_client::query_db(filter).await else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(events.len());
    for ev in events {
        if seen.insert(ev.id)
            && let Some(n) = classify_notification(&ev, &pubkey_str)
        {
            out.push(n);
        }
    }
    out.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
    out
}

/// Summary of one streamed notifications page, consumed by the initial-load,
/// refresh, and load-more handlers to advance the pager cursor and decide
/// whether another page remains.
#[derive(Clone, Debug, Default)]
pub(super) struct NotificationsPage {
    pub(super) raw_count: usize,
    pub(super) classified_count: usize,
    oldest_per_relay: HashMap<nostr::types::url::RelayUrl, u64>,
}

impl NotificationsPage {
    /// Gap-free backward cursor: the NEWEST of the per-relay page boundaries.
    pub(super) fn cursor(&self) -> Option<u64> {
        self.oldest_per_relay.values().copied().max()
    }

    /// Whether another page should be fetched. Never `true` without a cursor.
    pub(super) fn has_more(&self) -> bool {
        self.raw_count >= NOTIFICATIONS_PAGE_LIMIT && self.cursor().is_some()
    }
}

/// Stream notifications with progressive loading.
pub(super) async fn stream_notifications<F>(
    until: Option<u64>,
    mut on_notification: F,
) -> Result<NotificationsPage, NostrBlueError>
where
    F: FnMut(NotificationType),
{
    let pubkey_str = auth_store::get_pubkey().ok_or(NostrBlueError::NotAuthenticated)?;
    log::info!(
        "Streaming notifications for {} (until: {:?})",
        pubkey_str,
        until
    );
    let pubkey = nostr::key::PublicKey::parse(&pubkey_str)
        .map_err(|e| NostrBlueError::Other(format!("Invalid pubkey: {}", e)))?;

    let filter = build_notifications_filter(pubkey, until);

    let pubkey_for_classify = pubkey_str.clone();
    let mut page = NotificationsPage::default();

    let stream_result = nostr_client::stream_events_immediate_with_origin(
        filter,
        Duration::from_secs(10),
        |url, event| {
            let ts = event.created_at.as_secs();
            let entry = page.oldest_per_relay.entry(url.clone()).or_insert(u64::MAX);
            *entry = (*entry).min(ts);
            if let Some(notif) = classify_notification(&event, &pubkey_for_classify) {
                on_notification(notif);
                page.classified_count += 1;
            }
            page.raw_count += 1;
        },
    )
    .await;

    if let Err(e) = stream_result {
        log::error!("Failed to stream notifications: {:?}", e);
        return Err(e);
    }

    log::info!(
        "Streamed {} notifications ({} raw events, cursor: {:?})",
        page.classified_count,
        page.raw_count,
        page.cursor()
    );
    Ok(page)
}

/// Batch prefetch author metadata for notification authors (including zap request senders).
pub(super) async fn prefetch_notification_authors(notifications: &[NotificationType]) {
    use crate::utils::profile_prefetch;
    if notifications.is_empty() {
        return;
    }
    let mut seen = HashSet::new();
    let mut pubkeys = Vec::new();
    for notif in notifications {
        if let Some(pk_hex) = extract_actor_pubkey(notif)
            && let Ok(pk) = nostr::key::PublicKey::from_hex(&pk_hex)
            && seen.insert(pk)
        {
            pubkeys.push(pk);
        }
    }
    profile_prefetch::prefetch_pubkeys(pubkeys).await;
}

/// Batch prefetch referenced target posts (`e` / `q` tags) and calendar events so
/// cards never trigger per-card N+1 REQs.
pub(super) async fn prefetch_notification_posts(notifications: &[NotificationType]) {
    if notifications.is_empty() {
        return;
    }
    let mut event_ids: Vec<nostr::event::EventId> = Vec::new();
    let mut seen: HashSet<nostr::event::EventId> = HashSet::new();
    let mut calendar_coords: Vec<String> = Vec::new();
    let mut seen_coords: HashSet<String> = HashSet::new();
    for notif in notifications {
        if let NotificationType::EventRsvp(e) = notif {
            if let Ok(rsvp) = crate::utils::nip52::parse_calendar_rsvp(e)
                && !rsvp.event_coordinate.is_empty()
                && seen_coords.insert(rsvp.event_coordinate.clone())
            {
                calendar_coords.push(rsvp.event_coordinate);
            }
            continue;
        }
        let event = match notif {
            NotificationType::Reaction(e)
            | NotificationType::Repost(e)
            | NotificationType::Quote(e)
            | NotificationType::Zap(e)
            | NotificationType::Bolt12Zap(e)
            | NotificationType::OnchainZap(e)
            | NotificationType::Reply(e)
            | NotificationType::Highlight(e) => e,
            #[cfg(feature = "cashu")]
            NotificationType::Nutzap(e) => e,
            #[cfg(feature = "scruple")]
            NotificationType::ScrupleTip(e) => e,
            #[cfg(feature = "bch")]
            NotificationType::BchTip(e) => e,
            _ => continue,
        };
        for tag in event.tags.iter() {
            let referenced_id = match tag.kind() {
                "e" | "E" | "q" => tag
                    .content()
                    .and_then(|c| nostr::event::EventId::from_hex(c).ok()),
                _ => None,
            };
            if let Some(event_id) = referenced_id
                && seen.insert(event_id)
            {
                event_ids.push(event_id);
            }
        }
    }
    if !calendar_coords.is_empty() {
        let _ = crate::stores::calendar_store::fetch_events_by_coordinates_batch(&calendar_coords)
            .await;
    }
    if event_ids.is_empty() {
        return;
    }
    for chunk in event_ids.chunks(100) {
        let filter = Filter::new().ids(chunk.iter().copied()).limit(chunk.len());
        match nostr_client::fetch_events_aggregated(filter, Duration::from_secs(15)).await {
            Ok(events) => {
                log::info!(
                    "Pre-fetched {} referenced posts for notifications",
                    events.len()
                );
                crate::stores::notification_event_cache::cache_referenced_events(events);
            }
            Err(e) => {
                log::warn!("Failed to prefetch notification posts: {}", e);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    fn test_relay(url: &str) -> nostr::types::url::RelayUrl {
        nostr::types::url::RelayUrl::parse(url).expect("valid relay url")
    }

    #[test]
    fn notifications_filter_initial_load_is_count_bounded_not_time_bounded() {
        let pubkey = nostr::key::Keys::generate().public_key();
        let filter = build_notifications_filter(pubkey, None);

        assert_eq!(filter.limit, Some(NOTIFICATIONS_PAGE_LIMIT));
        assert_eq!(filter.until, None);
        assert_eq!(filter.since, None, "initial load must not pin a lookback window");
        let json = serde_json::to_string(&filter).expect("filter serializes");
        assert!(json.contains("\"#p\""), "#p scope missing: {json}");
        assert!(json.contains(&pubkey.to_hex()), "pubkey missing: {json}");
        // Expanded kinds: NIP-22 comment (1111), GenericRepost (16), BadgeAward (8), Highlight (9802)
        let kinds = filter.kinds.expect("kinds");
        assert!(kinds.contains(&Kind::Comment));
        assert!(kinds.contains(&Kind::GenericRepost));
        assert!(kinds.contains(&Kind::BadgeAward));
        assert!(kinds.contains(&Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP)));
        assert!(kinds.contains(&Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP)));
        assert!(kinds.contains(&Kind::Custom(9802)));
        assert!(kinds.contains(&Kind::Custom(818)));
    }

    #[test]
    fn notifications_filter_pagination_is_unbounded() {
        let pubkey = nostr::key::Keys::generate().public_key();
        let filter = build_notifications_filter(pubkey, Some(1_234_567));
        assert_eq!(filter.until, Some(Timestamp::from(1_234_567)));
        assert_eq!(filter.since, None);
    }

    #[test]
    fn classifies_comments_generic_reposts_highlights_and_wiki_merge_requests() {
        let me = Keys::generate().public_key().to_hex();
        let other = Keys::generate();

        let comment = EventBuilder::new(Kind::Comment, "Great article!")
            .finalize(&other)
            .unwrap();
        assert!(matches!(
            classify_notification(&comment, &me),
            Some(NotificationType::Reply(_))
        ));

        let grepost = EventBuilder::new(Kind::GenericRepost, "")
            .finalize(&other)
            .unwrap();
        assert!(matches!(
            classify_notification(&grepost, &me),
            Some(NotificationType::Repost(_))
        ));

        let highlight = EventBuilder::new(Kind::Custom(9802), "Selected quote")
            .finalize(&other)
            .unwrap();
        assert!(matches!(
            classify_notification(&highlight, &me),
            Some(NotificationType::Highlight(_))
        ));

        let merge_req = EventBuilder::new(Kind::Custom(818), "Fix typo")
            .tag(Tag::hashtag("wiki"))
            .finalize(&other)
            .unwrap();
        assert!(matches!(
            classify_notification(&merge_req, &me),
            Some(NotificationType::WikiMergeRequest(_))
        ));

        // Forged kind:9736 BOLT12 zap fails closed in classify_notification.
        let forged_b12 = EventBuilder::new(
            Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP),
            "fake",
        )
        .tag(Tag::custom("p", [me.clone()]))
        .finalize(&other)
        .unwrap();
        assert!(classify_notification(&forged_b12, &me).is_none());

        // Structurally valid kind:8333 for `me` classifies as OnchainZap (display gated on Esplora Confirmed).
        let txid = "7".repeat(64);
        let valid_onchain = nostrblue_protocol::nips::nip_bc::build_onchain_zap_event_builder(
            &nostrblue_protocol::nips::nip_bc::OnchainZapParams {
                txid: &txid,
                recipient_pubkey: &me,
                amount_sats: 21_000,
                target_event_id: None,
                target_relay_hint: None,
                target_coordinate: None,
                block_height: None,
                spv_block_hash: None,
                spv_proof_hex: None,
                comment: "onchain!",
            },
        )
        .unwrap()
        .finalize(&other)
        .unwrap();
        assert!(matches!(
            classify_notification(&valid_onchain, &me),
            Some(NotificationType::OnchainZap(_))
        ));
    }

    #[test]
    fn notifications_page_cursor_takes_newest_per_relay_boundary() {
        let mut page = NotificationsPage::default();
        page.oldest_per_relay
            .insert(test_relay("wss://dense.example"), 1_000);
        page.oldest_per_relay
            .insert(test_relay("wss://sparse.example"), 10);
        assert_eq!(page.cursor(), Some(1_000));
    }

    #[test]
    fn notifications_page_empty_and_short_and_full_semantics() {
        let empty = NotificationsPage::default();
        assert_eq!(empty.cursor(), None);
        assert!(!empty.has_more());

        let no_cursor = NotificationsPage {
            raw_count: NOTIFICATIONS_PAGE_LIMIT,
            ..Default::default()
        };
        assert!(!no_cursor.has_more());

        let mut full = NotificationsPage {
            raw_count: NOTIFICATIONS_PAGE_LIMIT,
            classified_count: 0,
            ..Default::default()
        };
        full.oldest_per_relay
            .insert(test_relay("wss://a.example"), 500);
        assert!(full.has_more());

        let mut short = NotificationsPage {
            raw_count: NOTIFICATIONS_PAGE_LIMIT - 1,
            classified_count: NOTIFICATIONS_PAGE_LIMIT - 1,
            ..Default::default()
        };
        short
            .oldest_per_relay
            .insert(test_relay("wss://a.example"), 500);
        assert!(!short.has_more());
    }

    #[cfg(feature = "scruple")]
    #[test]
    fn notification_sums_only_verified_commitments_in_multinote_tip() {
        use nostrblue_protocol::scruple_tips::{
            build_tip_tags, ScrupleMintEntry, ScrupleTipConfig, ScrupleTipTagParams,
            KIND_SCRUPLE_TIP,
        };

        let sender = Keys::generate();
        let recipient = Keys::generate();
        let recipient_hex = recipient.public_key().to_hex();
        let fed = [0x77u8; 32];
        let fed_hex = hex::encode(fed);
        let receiver_pk_bytes = [0x88u8; 83];
        let receiver_pk_hex = hex::encode(receiver_pk_bytes);

        // Encode a 2-note P2PK token: Note 1 = 100 grains (verified), Note 2 = 100_000_000 grains (forged/unverified).
        let lock_desc = nostrblue_protocol::scruple_types::encode_p2pk_lock_bytes(
            &receiver_pk_bytes,
            0,
            &[0u8; 83],
        );

        let raw_token = nostrblue_protocol::scruple_types::encode_scash_token_v1(
            fed,
            "https://mint.example.com",
            "",
            &[
                nostrblue_protocol::scruple_types::CompactNoteInput {
                    tree_id: 0,
                    leaf_index: 10,
                    amount: 100,
                    secret: [0x11u8; 32],
                    lock_desc: Some(lock_desc.clone()),
                },
                nostrblue_protocol::scruple_types::CompactNoteInput {
                    tree_id: 0,
                    leaf_index: 11,
                    amount: 100_000_000,
                    secret: [0x22u8; 32],
                    lock_desc: Some(lock_desc),
                },
            ],
        )
        .unwrap();

        let decoded = nostrblue_protocol::scruple_tips::decode_scash_token_offline(&raw_token).unwrap();
        let real_cm = decoded.notes[0].commitment(&fed).unwrap();
        // Verify ONLY the 100-grain note; leave the 1-XSL note unverified!
        crate::stores::scruple::signals::record_verified_tip_commitments(&[real_cm]);

        let tags = build_tip_tags(&ScrupleTipTagParams {
            scash_token: &raw_token,
            salt_hex: None,
            recipient_pubkey: &recipient_hex,
            fed_id: &fed_hex,
            gateway_url: Some("https://mint.example.com"),
            amount_grains: 100_000_100,
            target_event_id: None,
            target_relay_hint: None,
            target_coordinate: None,
            target_kind: None,
        })
        .unwrap();
        let event = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), "spoofed")
            .tags(tags)
            .finalize(&sender)
            .unwrap();

        let cfg = ScrupleTipConfig {
            nostr_pubkey: recipient_hex,
            active_sqisign_pk: receiver_pk_hex,
            prev_sqisign_pks: vec![],
            mints: vec![ScrupleMintEntry {
                fed_id: fed_hex,
                gateway_url: "https://mint.example.com".into(),
            }],
            relays: vec![],
            created_at: 1_750_000_000,
            event_id: "00".repeat(32),
        };

        let (verified_grains, has_unverified) = verified_scruple_tip_grains(&event, &cfg);
        assert_eq!(
            verified_grains, 100,
            "notification MUST sum strictly verified commitments (100), never forged 100_000_000"
        );
        assert!(has_unverified);
    }
}
