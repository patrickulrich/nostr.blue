use super::NotificationType;
use crate::error::NostrBlueError;
use crate::stores::{auth_store, nostr_client};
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
/// Helper to get timestamp from notification
pub(super) fn get_timestamp(notification: &NotificationType) -> u64 {
    match notification {
        NotificationType::Mention(e)
        | NotificationType::Reply(e)
        | NotificationType::Reaction(e)
        | NotificationType::Repost(e)
        | NotificationType::Quote(e)
        | NotificationType::Zap(e)
        | NotificationType::AttestationRequest(e) => e.created_at.as_secs(),
    }
}

/// Helper to get event ID from notification
pub(super) fn get_event_id(notification: &NotificationType) -> nostr::event::EventId {
    match notification {
        NotificationType::Mention(e)
        | NotificationType::Reply(e)
        | NotificationType::Reaction(e)
        | NotificationType::Repost(e)
        | NotificationType::Quote(e)
        | NotificationType::Zap(e)
        | NotificationType::AttestationRequest(e) => e.id,
    }
}

/// Classify an event into a notification type
fn classify_notification(event: &NostrEvent, my_pubkey: &str) -> Option<NotificationType> {
    // Skip self-notifications
    if event.pubkey.to_hex() == my_pubkey {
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
        Kind::Reaction => Some(NotificationType::Reaction(event.clone())),
        Kind::Repost => Some(NotificationType::Repost(event.clone())),
        Kind::ZapReceipt => Some(NotificationType::Zap(event.clone())),
        Kind::Custom(k) if k == nostrblue_protocol::attestations::KIND_ATTESTATION_REQUEST => {
            Some(NotificationType::AttestationRequest(event.clone()))
        }
        _ => None,
    }
}

/// Page size for one notifications query. Every READ relay answers the same
/// `limit`-bounded page, so the initial load costs one bounded, newest-first
/// index scan per relay regardless of account age.
const NOTIFICATIONS_PAGE_LIMIT: usize = 100;

/// Build the notifications query filter for the signed-in user.
///
/// Both the initial load and pagination are bounded by count, not time: the
/// `#p` scope plus a relay-side `limit` makes each page a bounded, newest-first
/// scan per relay. The initial load deliberately sets no `since`: a fixed
/// lookback window combined with pagination that only arms after a non-empty
/// first page guarantees a permanently empty view for any account whose
/// latest relevant event is older than the window — and the same deadlock for
/// a fresh install of an established account. Time bounds belong on the
/// live-tail subscription (where they prevent re-fetching), not on history
/// access.
///
/// The SDK persists fetched events into the shared event database, but every
/// home-feed read path applies a per-page `since` floor
/// (`pagination_since_floor` in `routes/home/feed_loaders.rs`), so
/// notification backfill cannot surface there mid-scroll; it is only
/// reachable by chronologically correct deep scrolling.
fn build_notifications_filter(pubkey: nostr::key::PublicKey, until: Option<u64>) -> Filter {
    let mut filter = Filter::new()
        .kinds(vec![
            Kind::TextNote,
            Kind::Repost,
            Kind::Reaction,
            Kind::ZapReceipt,
            Kind::Custom(nostrblue_protocol::attestations::KIND_ATTESTATION_REQUEST),
        ])
        .pubkey(pubkey)
        .limit(NOTIFICATIONS_PAGE_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    filter
}

/// Summary of one streamed notifications page, consumed by the initial-load,
/// refresh, and load-more handlers to advance the pager cursor and decide
/// whether another page remains.
#[derive(Clone, Debug, Default)]
pub(super) struct NotificationsPage {
    /// Unique events delivered by the pool, before classification. Drives the
    /// "page full" signal: classification can drop an entire relay page (e.g.
    /// self-authored zap receipts), but the relay still advanced past those
    /// events and more history may remain.
    pub(super) raw_count: usize,
    /// Events classified into a notification type.
    pub(super) classified_count: usize,
    /// Oldest event timestamp per relay origin, tracked from raw
    /// (pre-classification) events. See [`NotificationsPage::cursor`].
    oldest_per_relay: HashMap<nostr::types::url::RelayUrl, u64>,
}

impl NotificationsPage {
    /// Gap-free backward cursor: the NEWEST of the per-relay page boundaries.
    ///
    /// Every page asks all READ relays the same `until`+`limit` query, so a
    /// cursor at the max per-relay oldest cannot skip events: anything newer
    /// than the cursor lies inside its own relay's returned page (within the
    /// newest-`limit` cut, or that relay is exhausted above its oldest), and
    /// anything at/below it is fetched by the next page. Overlap is re-fetched
    /// and deduplicated by the caller. A cursor at the global oldest (the min
    /// across events) would let a sparse relay's deep history jump past denser
    /// relays' un-fetched middle bands, permanently skipping them.
    pub(super) fn cursor(&self) -> Option<u64> {
        self.oldest_per_relay.values().copied().max()
    }

    /// Whether another page should be fetched. Never `true` without a cursor:
    /// `load_more` re-issues the initial query when the cursor is `None`,
    /// which would loop on the same page forever.
    pub(super) fn has_more(&self) -> bool {
        self.raw_count >= NOTIFICATIONS_PAGE_LIMIT && self.cursor().is_some()
    }
}

/// Stream notifications with progressive loading.
/// Calls on_notification for each notification as it arrives and returns a
/// [`NotificationsPage`] summary for advancing the pager's cursor.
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

    let stream_result =
        nostr_client::stream_events_immediate_with_origin(filter, Duration::from_secs(10), |url, event| {
            let ts = event.created_at.as_secs();
            let entry = page.oldest_per_relay.entry(url.clone()).or_insert(u64::MAX);
            *entry = (*entry).min(ts);
            if let Some(notif) = classify_notification(&event, &pubkey_for_classify) {
                on_notification(notif);
                page.classified_count += 1;
            }
            page.raw_count += 1;
        })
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
    use crate::utils::nips::dip03;
    use crate::utils::profile_prefetch;
    if notifications.is_empty() {
        return;
    }
    let mut seen = HashSet::new();
    let mut pubkeys = Vec::new();
    for notif in notifications {
        let pk = match notif {
            NotificationType::Mention(e)
            | NotificationType::Reply(e)
            | NotificationType::Reaction(e)
            | NotificationType::Repost(e)
            | NotificationType::Quote(e)
            | NotificationType::AttestationRequest(e) => Some(e.pubkey),
            NotificationType::Zap(e) => dip03::parse_description_event(e).and_then(|req| {
                matches!(dip03::classify_anon(&req), dip03::AnonKind::None).then_some(req.pubkey)
            }),
        };
        if let Some(pk) = pk
            && seen.insert(pk) {
                pubkeys.push(pk);
            }
    }
    profile_prefetch::prefetch_pubkeys(pubkeys).await;
}

pub(super) async fn prefetch_notification_posts(notifications: &[NotificationType]) {
    if notifications.is_empty() {
        return;
    }
    let mut event_ids: Vec<nostr::event::EventId> = Vec::new();
    let mut seen: HashSet<nostr::event::EventId> = HashSet::new();
    for notif in notifications {
        let event = match notif {
            NotificationType::Reaction(e)
            | NotificationType::Repost(e)
            | NotificationType::Quote(e)
            | NotificationType::Zap(e) => e,
            _ => continue,
        };
        for tag in event.tags.iter() {
            // Collect referenced event IDs from `e` and `q` tags
            // (0.44 matched TagStandard::Event | TagStandard::Quote).
            let referenced_id = match tag.kind() {
                "e" | "q" => tag
                    .content()
                    .and_then(|c| nostr::event::EventId::from_hex(c).ok()),
                _ => None,
            };
            if let Some(event_id) = referenced_id
                && seen.insert(event_id) {
                    event_ids.push(event_id);
                }
        }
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

    fn test_relay(url: &str) -> nostr::types::url::RelayUrl {
        nostr::types::url::RelayUrl::parse(url).expect("valid relay url")
    }

    #[test]
    fn notifications_filter_initial_load_is_count_bounded_not_time_bounded() {
        let pubkey = nostr::key::Keys::generate().public_key();

        let filter = build_notifications_filter(pubkey, None);

        assert_eq!(filter.limit, Some(NOTIFICATIONS_PAGE_LIMIT));
        assert_eq!(filter.until, None);
        // No `since`: a fixed lookback window plus pagination that only arms
        // after a non-empty first page permanently empties the view for any
        // account whose latest relevant event is older than the window.
        assert_eq!(
            filter.since,
            None,
            "initial load must not pin a lookback window"
        );
        // The scope must stay #p-tagged to the user (single-letter, indexed).
        let json = serde_json::to_string(&filter).expect("filter serializes");
        assert!(json.contains("\"#p\""), "#p scope missing: {json}");
        assert!(
            json.contains(&pubkey.to_hex()),
            "pubkey missing from #p scope: {json}"
        );
    }

    #[test]
    fn notifications_filter_pagination_is_unbounded() {
        let pubkey = nostr::key::Keys::generate().public_key();

        let filter = build_notifications_filter(pubkey, Some(1_234_567));

        assert_eq!(filter.until, Some(Timestamp::from(1_234_567)));
        assert_eq!(filter.since, None, "pagination must scroll back unbounded");
    }

    #[test]
    fn notifications_page_cursor_takes_newest_per_relay_boundary() {
        let mut page = NotificationsPage::default();
        page.oldest_per_relay
            .insert(test_relay("wss://dense.example"), 1_000);
        page.oldest_per_relay
            .insert(test_relay("wss://sparse.example"), 10);

        // NOT the global oldest (10): a cursor at 10 would skip the dense
        // relay's un-fetched band (10, 1000].
        assert_eq!(page.cursor(), Some(1_000));
    }

    #[test]
    fn notifications_page_empty_means_exhausted() {
        let page = NotificationsPage::default();

        assert_eq!(page.cursor(), None);
        assert!(!page.has_more(), "an empty all-time page is a true end");
    }

    #[test]
    fn notifications_page_has_more_requires_cursor() {
        // Full raw page but no cursor (no per-relay boundaries recorded):
        // `load_more` would re-issue the initial query and loop otherwise.
        let page = NotificationsPage {
            raw_count: NOTIFICATIONS_PAGE_LIMIT,
            ..Default::default()
        };
        assert!(!page.has_more());
    }

    #[test]
    fn notifications_page_full_raw_page_advances_even_when_nothing_classifies() {
        // A relay page full of self-excluded events (e.g. zap receipts) must
        // still arm pagination: the relays advanced past those events.
        let mut page = NotificationsPage {
            raw_count: NOTIFICATIONS_PAGE_LIMIT,
            classified_count: 0,
            ..Default::default()
        };
        page.oldest_per_relay
            .insert(test_relay("wss://a.example"), 500);

        assert_eq!(page.cursor(), Some(500));
        assert!(page.has_more());
    }

    #[test]
    fn notifications_page_short_raw_page_ends_pagination() {
        let mut page = NotificationsPage {
            raw_count: NOTIFICATIONS_PAGE_LIMIT - 1,
            classified_count: NOTIFICATIONS_PAGE_LIMIT - 1,
            ..Default::default()
        };
        page.oldest_per_relay
            .insert(test_relay("wss://a.example"), 500);

        assert!(!page.has_more());
    }
}
