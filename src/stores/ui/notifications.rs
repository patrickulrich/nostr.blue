use crate::platform::storage;
use crate::stores::{auth_store, nostr_client, settings_store, subscription_manager};
use crate::utils::notification_nip78;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
#[cfg(test)]
use nostr_sdk::prelude::SingleLetterTag;
use nostr_sdk::prelude::{EventId, Filter, FromBech32, Kind, PublicKey, SubscriptionId};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
const NOTIFICATIONS_CHECKED_AT_KEY: &str = "notifications_checked_at";

fn checked_at_storage_key() -> String {
    let scope = auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "guest".to_string());
    format!("{NOTIFICATIONS_CHECKED_AT_KEY}/{scope}")
}

/// Delete persisted per-account `notifications_checked_at` watermark on logout (`D9`).
pub fn clear_checked_at_storage(pubkey: &str) {
    let pk = pubkey.trim().to_ascii_lowercase();
    if !pk.is_empty() {
        let _ = storage::delete(&format!("{NOTIFICATIONS_CHECKED_AT_KEY}/{pk}"));
    }
}
/// Minimum interval between NIP-78 publishes (10 minutes)
const PUBLISH_THROTTLE_SECONDS: i64 = 10 * 60;
/// Global signal to track unread notification count
pub static UNREAD_COUNT: GlobalSignal<usize> = Signal::global(|| 0);
/// Track the current real-time subscription ID
pub static SUBSCRIPTION_ID: GlobalSignal<Option<SubscriptionId>> = Signal::global(|| None);
/// The live mention subscription, tagged with the realtime generation that
/// issued it — a superseded re-arm loop must only ever close its own.
static REALTIME_SUB: GlobalSignal<
    Option<(u64, crate::stores::subscription_manager::SpawnedSubscription)>,
> = Signal::global(|| None);
/// e/q-tag helper subscriptions (replies/quotes to own notes), likewise
/// tagged per generation.
static ETAG_QTAG_SUBS: GlobalSignal<
    Vec<(u64, crate::stores::subscription_manager::SpawnedSubscription)>,
> = Signal::global(Vec::new);
/// Realtime generation: bumped by every `start_realtime_subscription` and
/// `stop_realtime_subscription`. A loop or listener armed for generation N
/// stands down as soon as it reads a different value (superseded or
/// stopped) — it never re-arms a subscription somebody else owns.
static REALTIME_GENERATION: AtomicU64 = AtomicU64::new(0);
/// Set synchronously by `stop_realtime_subscription` and cleared by
/// `start_realtime_subscription`: the explicit "stopped on purpose" verdict
/// that outranks every re-arm decision.
static REALTIME_STOPPED: AtomicBool = AtomicBool::new(false);
/// How often the realtime mention subscription is re-armed (seconds): a
/// fresh REQ with `since` = last sync, so a relay that silently dropped the
/// REQ never leaves the badge dead until restart. Matches the 600 s the
/// subscription used to auto-close after — with nobody re-issuing it.
const REALTIME_REARM_INTERVAL_SECS: u64 = 600;
/// Retry delay when issuing the subscription fails outright.
const REALTIME_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(30);
/// Lookback cap for the mention `since` (seconds): bounds the backfill on
/// fresh installs where the last-checked pointer is still 0.
const REALTIME_LOOKBACK_SECS: u64 = 7 * 86400;
/// Own-note ids packed into one e/q-tag filter (64 hex chars each, so one
/// REQ carries ~13 KiB of ids across its two filters).
#[cfg(test)]
const ETAG_QTAG_IDS_PER_FILTER: usize = 100;
/// Hard cap on tracked e/q-tag subscriptions (own ids are capped at 500 by
/// the lookup below — previously up to 20 untracked REQs, 50 ids at a time).
#[cfg(test)]
const ETAG_QTAG_MAX_SUBSCRIPTIONS: usize = 5;
/// Per-filter result cap for the e/q-tag REQs (unchanged from before).
#[cfg(test)]
const ETAG_QTAG_FILTER_LIMIT: usize = 100;
/// When true, the unread badge is derived from the SDK database via
/// `nostr_client::observe` (initial catch-up of offline events + debounced
/// live re-queries through a re-derivable unread-since-last-checked window).
const OBSERVE_BADGE_ENABLED: bool = true;
static OBSERVE_BADGE_GUARD: GlobalSignal<
    Option<crate::stores::nostr_client::observe::ObserveGuard>,
> = Signal::global(|| None);
/// Global signal to track when notifications were last checked
/// Timestamp in Unix seconds (i64)
pub static NOTIFICATIONS_CHECKED_AT: GlobalSignal<i64> = Signal::global(|| 0);
/// Snapshot of `NOTIFICATIONS_CHECKED_AT` immediately before the user opened
/// `/notifications`, so newly arrived items stay visually highlighted as unread
/// during that visit.
pub static PREVIOUS_CHECKED_AT: GlobalSignal<i64> = Signal::global(|| 0);
/// Track when we last published a NIP-78 event (for throttling)
pub static LAST_PUBLISHED_AT: GlobalSignal<i64> = Signal::global(|| 0);

static NOTIFIED_OS_EVENTS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<EventId>>> =
    std::sync::OnceLock::new();
static SUPPRESSION_TRACKER: std::sync::OnceLock<
    std::sync::Mutex<nostrblue_protocol::notification_policy::NotificationSuppressionTracker>,
> = std::sync::OnceLock::new();

fn notified_os_events() -> &'static std::sync::Mutex<std::collections::HashSet<EventId>> {
    NOTIFIED_OS_EVENTS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

fn suppression_tracker() -> &'static std::sync::Mutex<
    nostrblue_protocol::notification_policy::NotificationSuppressionTracker,
> {
    SUPPRESSION_TRACKER.get_or_init(|| {
        std::sync::Mutex::new(
            nostrblue_protocol::notification_policy::NotificationSuppressionTracker::new(
                crate::platform::timestamp::now_secs(),
            ),
        )
    })
}

/// Local timezone offset in seconds east of UTC (safe on WASM and native).
pub fn local_tz_offset_secs() -> i32 {
    #[cfg(target_arch = "wasm32")]
    {
        let mins_west = js_sys::Date::new_0().get_timezone_offset();
        (-(mins_west * 60.0).round()) as i32
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        chrono::Local::now().offset().local_minus_utc()
    }
}

/// Canonical event kinds subscribed for live notifications and queried by `/notifications`.
pub fn notification_subscription_kinds() -> Vec<Kind> {
    #[allow(unused_mut)]
    let mut kinds = vec![
        Kind::TextNote,
        Kind::Repost,
        Kind::GenericRepost,
        Kind::Reaction,
        Kind::BadgeAward,
        Kind::ZapReceipt,
        Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP),
        Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP),
        Kind::Comment,
        Kind::Custom(9802), // NIP-84 Highlights
        Kind::Custom(818),  // NIP-54 Wiki Merge Requests
        Kind::Custom(20),   // NIP-68 Picture mentions
        Kind::Custom(21),   // NIP-71 Video mentions
        Kind::Custom(22),   // NIP-71 Short video mentions
        Kind::Custom(1068), // NIP-88 Poll mentions
        Kind::Custom(1222), // NIP-A0 Voice mentions
        Kind::Custom(1244), // NIP-A0 Voice replies
        Kind::LongFormTextNote,
        Kind::Custom(nostrblue_protocol::attestations::KIND_ATTESTATION_REQUEST),
        Kind::Custom(nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT),
        Kind::Custom(nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT),
        Kind::Custom(nostrblue_protocol::nip52::KIND_CALENDAR_RSVP),
    ];
    #[cfg(feature = "cashu")]
    {
        kinds.push(Kind::Custom(9321)); // NIP-61 Nutzaps
    }
    #[cfg(feature = "scruple")]
    {
        kinds.push(Kind::Custom(
            nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP,
        ));
    }
    #[cfg(feature = "bch")]
    {
        kinds.push(Kind::Custom(
            nostrblue_protocol::bch_tips::KIND_BCH_TIP,
        ));
    }
    kinds
}

/// Clear the in-memory OS notification dedup set & reset suppression tracker (called on account reset).
pub fn clear_notified_event_ids() {
    notified_os_events()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    suppression_tracker()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reset_session(crate::platform::timestamp::now_secs());
}

/// Record `id` as already OS-notified; returns `true` iff it was newly added.
fn claim_os_notify_id(id: EventId) -> bool {
    let mut set = notified_os_events()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if set.len() > 2_048 {
        set.clear();
    }
    set.insert(id)
}

fn is_event_blocked_or_muted(event: &nostr::event::Event, author_hex: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(cache) = nostr_client::MUTE_LIST_CACHE.peek().as_ref()
    {
        if !author_hex.is_empty() && cache.blocked_users.contains(author_hex) {
            return true;
        }
        let eid = event.id.to_hex();
        if cache.muted_posts.contains(&eid) {
            return true;
        }
        // Check referenced thread/target event IDs (`e` tags) against muted posts.
        for tag in event.tags.iter() {
            if tag.kind() == "e"
                && let Some(ref_id) = tag.content()
                && cache.muted_posts.contains(ref_id)
            {
                return true;
            }
        }
        if !cache.muted_words.is_empty() && !event.content.is_empty() {
            let lower = event.content.to_lowercase();
            if cache
                .muted_words
                .iter()
                .any(|w| !w.is_empty() && lower.contains(&w.to_lowercase()))
            {
                return true;
            }
        }
    }
    if !event.content.is_empty() {
        let hashtags: Vec<String> = event
            .tags
            .iter()
            .filter(|t| t.kind() == "t")
            .filter_map(|t| t.content().map(str::to_string))
            .collect();
        if crate::stores::social::lists_store::match_subscribed_mute_word(&event.content, &hashtags)
            .is_some()
        {
            return true;
        }
    }
    false
}

/// Policy-gated cross-platform OS notification dispatcher shared by Mentions,
/// Replies, Zaps, DMs, Marmot MLS groups, Calendar reminders, and P2P trades.
#[allow(clippy::too_many_arguments)]
pub fn dispatch_category_os_alert(
    category: nostrblue_protocol::notification_policy::AlertCategory,
    notify_kind: crate::platform::os_notify::NotifyKind,
    event_id: &str,
    author_pubkey: Option<&str>,
    target_id: Option<&str>,
    created_at_secs: u64,
    zap_sats: Option<u64>,
    title: &str,
    body: &str,
    target_path: Option<&str>,
    force_when_visible: bool,
    skip_freshness_gate: bool,
    already_blocked_or_muted: bool,
) {
    use nostrblue_protocol::notification_policy::{
        local_hour_from_offset, redacted_banner, AlertCandidate, AlertDecision,
    };

    let now_secs = crate::platform::timestamp::now_secs();
    let local_hour = local_hour_from_offset(now_secs, local_tz_offset_secs());
    let os_enabled = settings_store::load_device_os_alerts_enabled();
    let policy_cfg = if dioxus::core::Runtime::try_current().is_some() {
        settings_store::SETTINGS
            .peek()
            .notifications
            .to_policy_config(os_enabled)
    } else {
        nostrblue_protocol::notification_policy::NotificationPolicyConfig {
            os_alerts_enabled: os_enabled,
            ..Default::default()
        }
    };

    let my_pk = auth_store::get_pubkey().unwrap_or_default();
    let author_hex = author_pubkey.unwrap_or("");
    let is_self = !my_pk.is_empty() && !author_hex.is_empty() && author_hex.eq_ignore_ascii_case(&my_pk);
    let mut blocked = already_blocked_or_muted;
    if !blocked
        && !author_hex.is_empty()
        && dioxus::core::Runtime::try_current().is_some()
        && let Some(cache) = nostr_client::MUTE_LIST_CACHE.peek().as_ref()
        && cache.blocked_users.contains(author_hex)
    {
        blocked = true;
    }

    let is_following = !author_hex.is_empty() && nostr_client::is_following_cached(author_hex);
    let wot_active = crate::stores::social::wot_store::is_wot_active();
    let is_wot_trusted = !author_hex.is_empty()
        && crate::stores::social::wot_store::is_known_or_trusted(author_hex);

    let candidate = AlertCandidate {
        category,
        event_id,
        target_id,
        created_at_secs,
        zap_sats,
        is_self_authored: is_self,
        is_blocked_or_muted: blocked,
        is_following_author: is_following,
        is_wot_trusted_author: is_wot_trusted,
        wot_active,
        skip_freshness_gate,
    };

    let decision = suppression_tracker()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .evaluate(&policy_cfg, &candidate, now_secs, local_hour);

    let privacy_locked = crate::stores::privacy_lock::should_redact_notifications_sync();
    match decision {
        AlertDecision::Allow { redacted } => {
            let force_redacted = redacted || privacy_locked;
            let (final_title, final_body) = if force_redacted {
                redacted_banner(category)
            } else {
                (title, body)
            };
            if notify_kind == crate::platform::os_notify::NotifyKind::DirectMessage
                && let Some(conv_id) = target_id.map(str::trim).filter(|s| !s.is_empty())
            {
                let is_marmot = target_path.is_some_and(|p| p.starts_with("/marmot"));
                crate::platform::os_notify::send_conversation(
                    is_marmot,
                    conv_id,
                    Some(event_id),
                    final_title,
                    final_body,
                    target_path,
                    force_when_visible,
                );
            } else {
                crate::platform::os_notify::send(
                    notify_kind,
                    final_title,
                    final_body,
                    target_path,
                    force_when_visible,
                );
            }
        }
        AlertDecision::Suppress(_) => {}
    }
}

fn first_e_tag_str(event: &nostr::event::Event) -> Option<&str> {
    event
        .tags
        .iter()
        .find(|t| t.kind() == "e")
        .and_then(|t| t.content())
}

fn dispatch_os_alert_for_event(event: &nostr::event::Event) {
    use crate::platform::os_notify::NotifyKind;
    use nostrblue_protocol::notification_policy::AlertCategory;

    if !claim_os_notify_id(event.id) {
        return;
    }

    let author_hex = event.pubkey.to_hex();
    let event_id_hex = event.id.to_hex();
    let created_at = event.created_at.as_secs();
    let target_e = first_e_tag_str(event);
    let blocked_or_muted = is_event_blocked_or_muted(event, &author_hex);

    match event.kind {
        Kind::TextNote | Kind::Comment => {
            let is_reply =
                event.kind == Kind::Comment || crate::utils::event::is_thread_reply(event);
            let (cat, kind, title) = if is_reply {
                (AlertCategory::Reply, NotifyKind::Reply, "New reply")
            } else {
                (AlertCategory::Mention, NotifyKind::Mention, "New mention")
            };
            let body = if event.content.trim().is_empty() {
                "Someone tagged you in a note"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                cat,
                kind,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                title,
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Reaction => {
            let emoji = if event.content.trim().is_empty() || event.content.trim() == "+" {
                "reacted to your post"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Reaction,
                NotifyKind::Reaction,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "New reaction",
                emoji,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Repost | Kind::GenericRepost => {
            dispatch_category_os_alert(
                AlertCategory::Repost,
                NotifyKind::Repost,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "New repost",
                "Someone reposted your post",
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::ZapReceipt => {
            let Some(my_pk) = crate::stores::auth_store::get_pubkey()
                .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
            else {
                return;
            };
            if nostrblue_protocol::bch_tips::is_legacy_bch_tip_event(event) {
                #[cfg(feature = "bch")]
                dispatch_verified_bch_tip_os_alert(
                    event,
                    &my_pk,
                    &event_id_hex,
                    target_e,
                    created_at,
                );
                return;
            }
            let Some(z) = crate::services::aggregation::verified_zap_for_profile(event, &my_pk)
            else {
                return;
            };
            let sender_hex = z.sender.map(|pk| pk.to_hex()).unwrap_or_default();
            // Check mute/block against the zap REQUEST sender (not the LNURL provider pubkey).
            let zap_blocked_or_muted = is_event_blocked_or_muted(event, &sender_hex);
            let sats = z.amount_sats();
            let body = if sats > 0 {
                format!("You received {sats} sats")
            } else {
                "You received a zap".to_string()
            };
            dispatch_category_os_alert(
                AlertCategory::Zap,
                NotifyKind::Zap,
                &event_id_hex,
                (!sender_hex.is_empty()).then_some(sender_hex.as_str()),
                target_e,
                created_at,
                Some(sats),
                "Zap received",
                &body,
                Some("/notifications"),
                false,
                false,
                zap_blocked_or_muted,
            );
        }
        Kind::Custom(k) if k == nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP => {
            let Some(my_pk_hex) = crate::stores::auth_store::get_pubkey() else {
                return;
            };
            let Ok(verified) = nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(event) else {
                return;
            };
            if !verified.offer_crypto_bound
                || !verified.recipient_pubkey.eq_ignore_ascii_case(&my_pk_hex)
            {
                return;
            }
            if crate::stores::bolt12_store::check_recipient_offer_binding(
                &my_pk_hex,
                &verified.offer,
            ) != crate::stores::bolt12_store::Bolt12OfferBinding::Bound
            {
                if crate::stores::bolt12_store::fresh_cached_bolt12_offers(&my_pk_hex).is_none() {
                    crate::stores::bolt12_store::request_bolt12_offers_resolution(&my_pk_hex);
                }
                return;
            }
            let sender_hex = verified.payer_pubkey.clone().unwrap_or_default();
            let zap_blocked_or_muted = is_event_blocked_or_muted(event, &sender_hex);
            let sats = verified.amount_msats / 1_000;
            let body = if sats > 0 {
                format!("You received {sats} sats via BOLT12")
            } else {
                "You received a BOLT12 zap".to_string()
            };
            dispatch_category_os_alert(
                AlertCategory::Zap,
                NotifyKind::Zap,
                &event_id_hex,
                (!sender_hex.is_empty()).then_some(sender_hex.as_str()),
                target_e,
                created_at,
                Some(sats),
                "BOLT12 Zap received",
                &body,
                Some("/notifications"),
                false,
                false,
                zap_blocked_or_muted,
            );
        }
        Kind::Custom(k) if k == nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP => {
            let Some(my_pk_hex) = crate::stores::auth_store::get_pubkey() else {
                return;
            };
            let Some(verified) =
                crate::services::aggregation::OnchainZapVerifier::peek_verified(event)
            else {
                return;
            };
            let Some(sats) = verified.status.confirmed_sats() else {
                return;
            };
            if !verified.recipient_pubkey.eq_ignore_ascii_case(&my_pk_hex) {
                return;
            }
            let zap_blocked_or_muted = is_event_blocked_or_muted(event, &verified.sender_pubkey);
            let body = format!("You received {sats} sats on-chain (BTC)");
            dispatch_category_os_alert(
                AlertCategory::Zap,
                NotifyKind::Zap,
                &event_id_hex,
                Some(verified.sender_pubkey.as_str()),
                target_e,
                created_at,
                Some(sats),
                "On-Chain BTC Zap received",
                &body,
                Some("/notifications"),
                false,
                false,
                zap_blocked_or_muted,
            );
        }
        Kind::Custom(k)
            if k == nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT
                || k == nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT =>
        {
            if let Ok(cal) = crate::utils::nip52::parse_calendar_event(event) {
                let title = if cal.is_cancelled() {
                    "Event cancelled"
                } else {
                    "Event invitation"
                };
                let body = if cal.title.is_empty() {
                    "You were tagged on a calendar event"
                } else {
                    cal.title.as_str()
                };
                dispatch_category_os_alert(
                    AlertCategory::Calendar,
                    NotifyKind::Calendar,
                    &event_id_hex,
                    Some(&author_hex),
                    Some(&cal.coordinate),
                    created_at,
                    None,
                    title,
                    body,
                    Some("/notifications"),
                    false,
                    false,
                    blocked_or_muted,
                );
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::nip52::KIND_CALENDAR_RSVP => {
            if let Ok(rsvp) = crate::utils::nip52::parse_calendar_rsvp(event) {
                let body = if rsvp.note.trim().is_empty() {
                    format!("Someone RSVP'd: {}", rsvp.status.display_name())
                } else {
                    format!("{}: {}", rsvp.status.display_name(), rsvp.note.trim())
                };
                dispatch_category_os_alert(
                    AlertCategory::Calendar,
                    NotifyKind::Calendar,
                    &event_id_hex,
                    Some(&author_hex),
                    Some(&rsvp.event_coordinate),
                    created_at,
                    None,
                    "New Event RSVP",
                    &body,
                    Some("/notifications"),
                    false,
                    false,
                    blocked_or_muted,
                );
            }
        }
        Kind::BadgeAward => {
            let Some(my_pk) = crate::stores::auth_store::get_pubkey()
                .and_then(|raw| nostr::key::PublicKey::parse(&raw).ok())
            else {
                return;
            };
            if !crate::utils::nip58::badge_award_is_authentic(event)
                || !crate::utils::nip58::badge_award_recipient(event, &my_pk)
            {
                return;
            }
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::General,
                &event_id_hex,
                Some(&author_hex),
                None,
                created_at,
                None,
                "Badge awarded",
                "You were awarded a new badge",
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(9802) => {
            let body = if event.content.trim().is_empty() {
                "Someone highlighted your post"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::Mention,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "New highlight",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(818) => {
            let body = if event.content.trim().is_empty() {
                "Someone proposed an edit to your wiki article"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::Mention,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "Wiki merge request",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(20) => {
            let body = if event.content.trim().is_empty() {
                "Someone tagged you in a photo"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::Mention,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "Mentioned in a photo",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(21) => {
            let body = if event.content.trim().is_empty() {
                "Someone tagged you in a video"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::Mention,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "Mentioned in a video",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(22) => {
            let body = if event.content.trim().is_empty() {
                "Someone tagged you in a short video"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::Mention,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "Mentioned in a short video",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(1068) => {
            let body = if event.content.trim().is_empty() {
                "Someone tagged you in a poll"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::Mention,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "Mentioned in a poll",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(1222) => {
            let body = if event.content.trim().is_empty() {
                "Someone tagged you in a voice note"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::Mention,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "New voice mention",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(1244) => {
            let body = if event.content.trim().is_empty() {
                "Someone replied with a voice note"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Reply,
                NotifyKind::Reply,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "New voice reply",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::LongFormTextNote => {
            let article_title = event
                .tags
                .iter()
                .find(|t| t.kind() == "title")
                .and_then(|t| t.content())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let body = article_title.unwrap_or_else(|| {
                let trimmed = event.content.trim();
                if trimmed.is_empty() {
                    "Someone tagged you in an article"
                } else {
                    trimmed
                }
            });
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::Mention,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "Mentioned in an article",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        Kind::Custom(k) if k == nostrblue_protocol::attestations::KIND_ATTESTATION_REQUEST => {
            let body = if event.content.trim().is_empty() {
                "Someone requested an attestation from you"
            } else {
                event.content.trim()
            };
            dispatch_category_os_alert(
                AlertCategory::Mention,
                NotifyKind::General,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "Attestation request",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        #[cfg(feature = "cashu")]
        Kind::Custom(9321) => {
            let Some(my_pk) = crate::stores::auth_store::get_pubkey()
                .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
            else {
                return;
            };
            if event.pubkey == my_pk || dioxus::core::Runtime::try_current().is_none() {
                return;
            }
            let my_hex = my_pk.to_hex();
            let targets_me = event.tags.iter().any(|t| {
                t.kind() == "p"
                    && t.content()
                        .is_some_and(|pk| pk.trim().eq_ignore_ascii_case(&my_hex))
            });
            let has_proof_tag = event
                .tags
                .iter()
                .any(|t| t.kind() == "proof" && t.content().is_some_and(|c| !c.trim().is_empty()));
            if !targets_me || !has_proof_tag {
                return;
            }
            // Fail closed: require loaded `kind 10019` nutzap info and a matching trusted mint.
            let Some(info) = crate::stores::cashu::MY_NUTZAP_INFO.peek().clone() else {
                return;
            };
            let Some(mint_url) = event
                .tags
                .iter()
                .find(|t| t.kind() == "u")
                .and_then(|t| t.content())
                .map(|u| u.trim().trim_end_matches('/').to_ascii_lowercase())
            else {
                return;
            };
            let mint_trusted = info.mints.iter().any(|m| {
                m.url
                    .trim()
                    .trim_end_matches('/')
                    .eq_ignore_ascii_case(&mint_url)
            });
            if !mint_trusted {
                return;
            }
            // Never claim an unverified proof amount: state satoshis ONLY if already
            // cryptographically redeemed in `PENDING_NUTZAPS`.
            let redeemed_sats = {
                use crate::stores::cashu::nutzap::NutzapStatus;
                let pending = crate::stores::cashu::PENDING_NUTZAPS.peek();
                pending
                    .iter()
                    .find(|p| p.event_id.eq_ignore_ascii_case(&event_id_hex))
                    .filter(|p| matches!(p.status, NutzapStatus::Redeemed) && p.amount > 0)
                    .map(|p| p.amount)
            };
            let body = match redeemed_sats {
                Some(sats) => format!("You received {sats} sats via Nutzap"),
                None => "You received a Cashu nutzap".to_string(),
            };
            dispatch_category_os_alert(
                AlertCategory::Zap,
                NotifyKind::Zap,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                redeemed_sats,
                "Nutzap received",
                &body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        #[cfg(feature = "scruple")]
        Kind::Custom(k) if k == nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP => {
            let Some(my_pk) = crate::stores::auth_store::get_pubkey()
                .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
            else {
                return;
            };
            if !is_verified_scruple_tip_for_user(event, &my_pk) {
                return;
            }
            let body = "You received a verified Scruple tip";
            dispatch_category_os_alert(
                AlertCategory::Zap,
                NotifyKind::Zap,
                &event_id_hex,
                Some(&author_hex),
                target_e,
                created_at,
                None,
                "Scruple tip received",
                body,
                Some("/notifications"),
                false,
                false,
                blocked_or_muted,
            );
        }
        #[cfg(feature = "bch")]
        Kind::Custom(k) if k == nostrblue_protocol::bch_tips::KIND_BCH_TIP => {
            let Some(my_pk) = crate::stores::auth_store::get_pubkey()
                .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok())
            else {
                return;
            };
            dispatch_verified_bch_tip_os_alert(
                event,
                &my_pk,
                &event_id_hex,
                target_e,
                created_at,
            );
        }
        _ => {}
    }
}

#[cfg(feature = "bch")]
fn dispatch_verified_bch_tip_os_alert(
    event: &nostr::event::Event,
    my_pk: &PublicKey,
    event_id_hex: &str,
    target_e: Option<&str>,
    created_at: u64,
) {
    use crate::platform::os_notify::NotifyKind;
    use nostrblue_protocol::notification_policy::AlertCategory;

    if event.pubkey == *my_pk || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(event) else {
        return;
    };
    let my_hex = my_pk.to_hex();
    if !parsed.recipient_pubkey.eq_ignore_ascii_case(&my_hex) {
        return;
    }
    let Some(verified) = crate::stores::bch::get_verified_bch_tip(
        &parsed.txid,
        &my_hex,
        parsed.target_event_id.as_deref(),
    ) else {
        return;
    };
    let author_hex = event.pubkey.to_hex();
    let blocked_or_muted = is_event_blocked_or_muted(event, &author_hex);
    let sats = verified.paid_sats;
    let body = if sats > 0 {
        format!("You received {sats} sats via BCH tip")
    } else {
        "You received a verified BCH tip".to_string()
    };
    dispatch_category_os_alert(
        AlertCategory::Zap,
        NotifyKind::Zap,
        event_id_hex,
        Some(&author_hex),
        target_e,
        created_at,
        (sats > 0).then_some(sats),
        "BCH tip received",
        &body,
        Some("/notifications"),
        false,
        false,
        blocked_or_muted,
    );
}
/// Set the unread notification count
pub fn set_unread_count(count: usize) {
    *UNREAD_COUNT.write() = count;
}
/// Get the current unread count
pub fn get_unread_count() -> usize {
    *UNREAD_COUNT.read()
}
/// Clear the unread notification count (when user views notifications)
pub fn clear_unread_count() {
    *UNREAD_COUNT.write() = 0;
}
/// Increment unread count
pub fn increment_unread_count() {
    *UNREAD_COUNT.write() += 1;
}
/// Load the last checked timestamp from per-account localStorage and update the signal.
pub fn load_checked_at() {
    let key = checked_at_storage_key();
    let timestamp = storage::get::<i64>(&key).unwrap_or(0);
    *NOTIFICATIONS_CHECKED_AT.write() = timestamp;
    log::debug!(
        "Loaded notifications checked_at from localStorage ({key}): {}",
        timestamp
    );
}
/// Get the current checked_at timestamp
pub fn get_checked_at() -> i64 {
    *NOTIFICATIONS_CHECKED_AT.read()
}
/// Get the `checked_at` watermark captured just before the current visit to
/// `/notifications`, used to highlight unread notifications.
pub fn get_previous_checked_at() -> i64 {
    *PREVIOUS_CHECKED_AT.read()
}
/// Capture the current read watermark at the start of a visit to `/notifications`
/// without immediately clearing unread highlights, returning the previous watermark.
pub fn begin_notifications_visit() -> i64 {
    let prev = *NOTIFICATIONS_CHECKED_AT.peek();
    if prev > 0 {
        *PREVIOUS_CHECKED_AT.write() = prev;
    }
    prev
}

/// Explicitly mark all notifications as read right now (clears unread highlights,
/// zeroes the shell badge, and enqueues encrypted `UserPrefsBlob` sync if enabled).
pub fn mark_all_read_now() {
    let now = crate::platform::timestamp::now_secs() as i64;
    *PREVIOUS_CHECKED_AT.write() = now;
    set_checked_at_internal(now, false);
}

/// Set the checked_at timestamp, updating both the signal and localStorage.
/// Preserves the prior watermark in `PREVIOUS_CHECKED_AT` when `preserve_previous` is true.
pub fn set_checked_at(timestamp: i64) {
    set_checked_at_internal(timestamp, true);
}

fn set_checked_at_internal(timestamp: i64, preserve_previous: bool) {
    let prev = *NOTIFICATIONS_CHECKED_AT.peek();
    if preserve_previous && prev > 0 && timestamp > prev {
        *PREVIOUS_CHECKED_AT.write() = prev;
    }
    *NOTIFICATIONS_CHECKED_AT.write() = timestamp;
    if let Err(e) = storage::set(&checked_at_storage_key(), &timestamp) {
        log::error!("Failed to save checked_at to localStorage: {}", e);
    }
    log::debug!("Set notifications checked_at: {}", timestamp);
    clear_unread_count();
    crate::platform::spawn::spawn_forever_catch_unwind(
        "notifications_publish_checked_at",
        async move {
            publish_checked_at_if_enabled(timestamp).await;
        },
    );
}
/// Sync checked_at encrypted inside `UserPrefsBlob` (NIP-44 to self, kind 30078
/// `d="nostr.blue/prefs"`) when notification sync is enabled and throttle allows.
/// No longer publishes a public plaintext `notifications_checked_at` event.
async fn publish_checked_at_if_enabled(timestamp: i64) {
    let settings = settings_store::SETTINGS.peek();
    if !settings.sync_notifications {
        log::debug!("Notification sync disabled, skipping encrypted NIP-78 publish");
        return;
    }
    drop(settings);
    if !auth_store::is_authenticated() {
        log::debug!("Not authenticated, skipping encrypted NIP-78 publish");
        return;
    }
    let last_published = *LAST_PUBLISHED_AT.peek();
    let time_since_last = timestamp - last_published;
    if last_published > 0 && time_since_last < PUBLISH_THROTTLE_SECONDS {
        log::debug!(
            "Throttled encrypted notification read sync (last: {}s ago, need: {}s)",
            time_since_last,
            PUBLISH_THROTTLE_SECONDS
        );
        return;
    }
    if nostr_client::get_client().is_none() {
        log::error!("No client available for notification read sync");
        return;
    }
    *LAST_PUBLISHED_AT.write() = timestamp;
    crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
}
/// Fetch and merge notification checked_at from NIP-78 relays
/// Merges relay timestamp with localStorage (uses maximum of both)
/// Should be called on login after load_checked_at()
pub async fn fetch_and_merge_from_nip78() {
    let settings = settings_store::SETTINGS.read();
    if !settings.sync_notifications {
        log::debug!("NIP-78 sync disabled, skipping fetch");
        return;
    }
    drop(settings);
    if !auth_store::is_authenticated() {
        log::debug!("Not authenticated, skipping NIP-78 fetch");
        return;
    }
    let client = match nostr_client::get_client() {
        Some(c) => c,
        None => {
            log::error!("No client available for NIP-78 fetch");
            return;
        }
    };
    let my_pubkey_str = match auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            log::error!("Cannot fetch NIP-78: no pubkey");
            return;
        }
    };
    let my_pubkey = match PublicKey::from_bech32(&my_pubkey_str)
        .or_else(|_| PublicKey::from_hex(&my_pubkey_str))
    {
        Ok(pk) => pk,
        Err(e) => {
            log::error!("Invalid pubkey for NIP-78 fetch: {}", e);
            return;
        }
    };
    let generation = auth_store::session_generation();
    let filter = Filter::new()
        .author(my_pubkey)
        .kind(Kind::from(30078_u16))
        .identifier("notifications_checked_at")
        .limit(1);
    nostr_client::ensure_relays_ready(&client).await;
    // Gate: ensure the user's NIP-65 outbox relays are in the pool before
    // fetching, so we query the right relays (not the bootstrap set).
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "notifications::fetch_and_merge_from_nip78",
    )
    .await;
    let fetched = crate::stores::nostr_client::fetch_newest_with_quorum(
        &client,
        filter,
        std::time::Duration::from_secs(6),
    )
    .await;
    // A load that outlived its session must not apply the previous
    // account's data under the next one.
    if !auth_store::session_current(generation) {
        log::info!("Notification pointer load: session changed during fetch, not applying");
        return;
    }
    match fetched {
        Ok(Some(event)) => {
            if let Some(relay_timestamp) = notification_nip78::parse_checked_at_event(&event) {
                let local_timestamp = get_checked_at();
                let merged_timestamp = relay_timestamp.max(local_timestamp);
                log::info!(
                    "Fetched NIP-78 checked_at: relay={}, local={}, merged={}",
                    relay_timestamp,
                    local_timestamp,
                    merged_timestamp
                );
                if merged_timestamp > local_timestamp {
                    *NOTIFICATIONS_CHECKED_AT.write() = merged_timestamp;
                    if let Err(e) = storage::set(&checked_at_storage_key(), &merged_timestamp)
                    {
                        log::error!("Failed to save merged checked_at: {}", e);
                    }
                }
            } else {
                log::warn!("Failed to parse NIP-78 checked_at event");
            }
        }
        Ok(None) => {
            log::info!("No NIP-78 checked_at event found on relays");
        }
        Err(e) => {
            log::warn!("Failed to fetch NIP-78 checked_at: {}", e);
        }
    }
}

/// Start real-time notification subscription (limit: 20 for recent notifications only)
/// This should be called once when the app initializes and user is authenticated
///
/// Supersedes whatever is running: the generation bump stands any live
/// re-arm loop down at its next check, its REQs are closed here, and a new
/// [`run_realtime_rearm_loop`] takes over. The loop owns the subscription
/// from here on — nothing else needs to re-arm it.
pub async fn start_realtime_subscription() {
    let is_authenticated = auth_store::is_authenticated();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    if !is_authenticated || !client_initialized {
        log::warn!(
            "Cannot start notification subscription: not authenticated or client not initialized"
        );
        return;
    }
    let my_pubkey_str = match auth_store::get_pubkey() {
        Some(pk) => pk,
        None => {
            log::error!("Cannot start notification subscription: no pubkey");
            return;
        }
    };
    let my_pubkey = match PublicKey::from_bech32(&my_pubkey_str)
        .or_else(|_| PublicKey::from_hex(&my_pubkey_str))
    {
        Ok(pk) => pk,
        Err(e) => {
            log::error!("Invalid pubkey for notification subscription: {}", e);
            return;
        }
    };
    if nostr_client::get_client().is_none() {
        log::error!("Cannot start notification subscription: no client");
        return;
    }
    settings_store::sync_android_bg_relay_service(true);
    // Supersede any running loop: the bump makes it stand down at its next
    // check, and retiring here closes its REQs. Both the published id and
    // the guard slots are emptied before the first await below.
    REALTIME_STOPPED.store(false, Ordering::SeqCst);
    let generation = REALTIME_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    *SUBSCRIPTION_ID.write() = None;
    retire_realtime_subscriptions(None).await;

    // Wait for user relay lists before subscribing (prevents empty subscriptions on NIP-46 mobile)
    let session_gen = auth_store::session_generation();
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "start_realtime_subscription",
    )
    .await;

    // Re-check after await: a newer start, a stop, or a logout may have
    // landed during the relay wait.
    if !realtime_generation_is_live(generation) || !auth_store::session_current(session_gen) {
        log::debug!("Notification subscription start {generation} superseded during relay wait");
        return;
    }
    if auth_store::get_pubkey().as_deref() != Some(my_pubkey_str.as_str()) {
        log::warn!("Pubkey changed during relay wait, aborting notification subscription");
        return;
    }

    // Warm our own `kind:10058` BOLT12 offer list early so live `kind:9736` zaps
    // pass strict fail-closed recipient-offer binding as soon as they arrive.
    crate::stores::bolt12_store::request_bolt12_offers_resolution(&my_pubkey.to_hex());

    // On Android, pump pending notification-shade actions (`RemoteInput` quick-reply,
    // Mark Read) and silent push wakes for the lifetime of this subscription generation.
    #[cfg(feature = "mobile_platform")]
    {
        crate::platform::spawn::spawn_forever_catch_unwind(
            "android_push_action_pump",
            async move {
                let mut last_ver =
                    crate::platform::android_push::pending_android_notification_signal_version();
                let _ =
                    crate::services::push_notifications::process_android_pending_notification_actions()
                        .await;
                let _ =
                    crate::services::push_notifications::process_android_pending_push_wakes().await;
                let mut ticks = 0u32;
                loop {
                    crate::platform::timer::sleep_ms(1_000).await;
                    if !realtime_generation_is_live(generation)
                        || !auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    ticks = ticks.wrapping_add(1);
                    let cur_ver =
                        crate::platform::android_push::pending_android_notification_signal_version();
                    if cur_ver != last_ver || ticks.is_multiple_of(30) {
                        last_ver = cur_ver;
                        let _ =
                            crate::services::push_notifications::process_android_pending_notification_actions()
                                .await;
                        let _ =
                            crate::services::push_notifications::process_android_pending_push_wakes()
                                .await;
                    }
                }
            },
        );
    }

    // Phase 6 first consumer (staged): DB-derived unread badge via observe.
    // Same event universe as the live counter below (mention kinds, p-tag =
    // me, own-author events excluded in the callback), but the count comes
    // from a re-derivable unread-since-last-checked DB query — so offline
    // arrivals are counted on boot and "mark checked" resets the window.
    if OBSERVE_BADGE_ENABLED {
        let client = match nostr_client::get_client() {
            Some(c) => c,
            None => return,
        };
        nostr_client::ensure_relays_ready(&client).await;
        let holder_since = crate::stores::subscription_coordinator::holder_since_for_read_relays(
            "notifications:live",
            &client,
        )
        .await
        .map(|ts| ts.saturating_sub(120))
        .unwrap_or(0);
        let since_secs = realtime_since(crate::platform::timestamp::now_secs(), get_checked_at())
            .max(holder_since);
        let my_pk = my_pubkey;
        let kinds = notification_subscription_kinds();
        // Live signal: static, wide (7-day clamped) window.
        let signal_filter = Filter::new()
            .kinds(kinds.clone())
            .pubkey(my_pubkey)
            .since(nostr::types::time::Timestamp::from(since_secs));
        let make_query: crate::stores::nostr_client::observe::MakeQueryFilter = Arc::new(
            move || {
                let checked = unread_query_since(
                    crate::platform::timestamp::now_secs(),
                    get_checked_at(),
                );
                Filter::new()
                    .kinds(kinds.clone())
                    .pubkey(my_pk)
                    .since(nostr::types::time::Timestamp::from(checked))
            },
        );
        let my_pk_count = my_pubkey;
        let initialized_snapshot = Arc::new(AtomicBool::new(false));
        let on_events: Arc<dyn Fn(Vec<nostr::event::Event>) + Send + Sync> = Arc::new(
            move |events: Vec<nostr::event::Event>| {
                if !realtime_generation_is_live(generation)
                    || !auth_store::session_current(session_gen)
                {
                    return;
                }
                let first_pass = !initialized_snapshot.swap(true, Ordering::SeqCst);
                let checked_at = get_checked_at();
                let mut seen_ids = std::collections::HashSet::with_capacity(events.len());
                let mut count = 0usize;
                for event in &events {
                    if !seen_ids.insert(event.id) {
                        continue;
                    }
                    if !should_count_live_notification(event, &my_pk_count, checked_at) {
                        continue;
                    }
                    count += 1;
                    if first_pass {
                        // Mark already-present backlog events as seen so boot
                        // doesn't fire OS banners for historical items.
                        let _ = claim_os_notify_id(event.id);
                    } else {
                        dispatch_os_alert_for_event(event);
                    }
                }
                set_unread_count(count);
            },
        );
        match crate::stores::nostr_client::observe::observe_with_client(
            client.clone(),
            signal_filter,
            make_query,
            on_events,
        )
        .await
        {
            Ok(guard) => {
                if !realtime_generation_is_live(generation)
                    || !auth_store::session_current(session_gen)
                    || auth_store::get_pubkey().as_deref() != Some(my_pubkey_str.as_str())
                {
                    log::debug!(
                        "Notification observe badge superseded during setup (gen {generation}); shutting down"
                    );
                    guard.shutdown().await;
                    return;
                }
                log::info!("Notification badge observing (phase 6 staged)");
                let prev = OBSERVE_BADGE_GUARD.write().replace(guard);
                if let Some(prev) = prev {
                    prev.shutdown().await;
                }
            }
            Err(e) => {
                log::error!("observe badge failed, falling back to live counter: {e}");
                // Fall through to the live-counter path below.
            }
        }
        if OBSERVE_BADGE_GUARD.read().is_some() {
            return;
        }
    }

    log::info!("Starting real-time notification subscription using gossip (limit: 20)");
    crate::platform::spawn::spawn_forever_catch_unwind(
        "notif_rearm_loop",
        run_realtime_rearm_loop(my_pubkey, generation, session_gen),
    );
}

/// `since` for a (re-)armed mention subscription: the later of the 7-day
/// lookback floor and the last-checked pointer ("last sync" — the unread
/// counter ignores events at or before it anyway, so a re-arm never re-pulls
/// more history than the initial arm did).
fn realtime_since(now_secs: u64, checked_at: i64) -> u64 {
    now_secs
        .saturating_sub(REALTIME_LOOKBACK_SECS)
        .max(checked_at.max(0) as u64)
}

/// Exclusive `since` (`checked_at + 1` when `checked_at > 0`) for DB unread queries so
/// events whose `created_at == checked_at` are not perpetually re-counted as unread.
fn unread_query_since(now_secs: u64, checked_at: i64) -> u64 {
    let base = realtime_since(now_secs, checked_at);
    if checked_at > 0 {
        base.max((checked_at as u64).saturating_add(1))
    } else {
        base
    }
}

#[cfg(feature = "bch")]
fn is_verified_bch_tip_for_user(event: &nostr::event::Event, my_pk: &PublicKey) -> bool {
    if event.pubkey == *my_pk {
        return false;
    }
    let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(event) else {
        return false;
    };
    let my_hex = my_pk.to_hex();
    if !parsed.recipient_pubkey.eq_ignore_ascii_case(&my_hex) {
        return false;
    }
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    if crate::stores::bch::get_verified_bch_tip(
        &parsed.txid,
        &my_hex,
        parsed.target_event_id.as_deref(),
    )
    .is_none()
    {
        return false;
    }
    !is_event_blocked_or_muted(event, &event.pubkey.to_hex())
}

#[cfg(feature = "scruple")]
fn is_verified_scruple_tip_for_user(event: &nostr::event::Event, my_pk: &PublicKey) -> bool {
    if event.pubkey == *my_pk || dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    let my_hex = my_pk.to_hex();
    let Some(cfg) = crate::stores::scruple::peek_tip_config(&my_hex) else {
        return false;
    };
    let tally =
        nostrblue_protocol::scruple_tips::collect_verified_tips(std::slice::from_ref(event), &cfg);
    if tally.tip_count == 0 {
        return false;
    }
    let Ok(parsed) = nostrblue_protocol::scruple_tips::parse_tip_event(event) else {
        return false;
    };
    let has_verified_note = parsed.token.notes.iter().any(|note| {
        note.commitment(&parsed.token.fed_id)
            .ok()
            .is_some_and(|cm| crate::stores::scruple::is_tip_commitment_verified(&cm))
    });
    has_verified_note && !is_event_blocked_or_muted(event, &event.pubkey.to_hex())
}

/// Gate live unread badge counting & OS alert dispatch on:
/// - timestamp strictly newer than `checked_at`
/// - non-self authorship
/// - strict NIP-57 verification for `Kind::ZapReceipt` (and mute/block by zap sender)
/// - strict NIP-58 issuer + recipient authenticity for `Kind::BadgeAward`
/// - feature gating + fail-closed verification for Cashu / Scruple / BCH tips
/// - valid parseability for NIP-52 calendar invites/RSVPs
/// - mute/block list filtering for all supported kinds so unread tallies never
///   drift above what `/notifications` will actually display.
fn should_count_live_notification(
    event: &nostr::event::Event,
    my_pk: &PublicKey,
    checked_at: i64,
) -> bool {
    if (event.created_at.as_secs() as i64) <= checked_at {
        return false;
    }
    match event.kind {
        Kind::ZapReceipt => {
            if nostrblue_protocol::bch_tips::is_legacy_bch_tip_event(event) {
                #[cfg(feature = "bch")]
                {
                    return is_verified_bch_tip_for_user(event, my_pk);
                }
                #[cfg(not(feature = "bch"))]
                {
                    return false;
                }
            }
            let Some(z) = crate::services::aggregation::verified_zap_for_profile(event, my_pk)
            else {
                return false;
            };
            if z.sender.as_ref() == Some(my_pk) {
                return false;
            }
            let sender_hex = z.sender.map(|pk| pk.to_hex()).unwrap_or_default();
            !is_event_blocked_or_muted(event, &sender_hex)
        }
        Kind::Custom(k) if k == nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP => {
            let Ok(verified) = nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(event) else {
                return false;
            };
            let my_hex = my_pk.to_hex();
            if !verified.offer_crypto_bound
                || !verified.recipient_pubkey.eq_ignore_ascii_case(&my_hex)
            {
                return false;
            }
            if verified
                .payer_pubkey
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(&my_hex))
            {
                return false;
            }
            if crate::stores::bolt12_store::check_recipient_offer_binding(&my_hex, &verified.offer)
                != crate::stores::bolt12_store::Bolt12OfferBinding::Bound
            {
                if crate::stores::bolt12_store::fresh_cached_bolt12_offers(&my_hex).is_none() {
                    crate::stores::bolt12_store::request_bolt12_offers_resolution(&my_hex);
                }
                return false;
            }
            let sender_hex = verified.payer_pubkey.unwrap_or_default();
            !is_event_blocked_or_muted(event, &sender_hex)
        }
        Kind::Custom(k) if k == nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP => {
            let Some(verified) =
                crate::services::aggregation::OnchainZapVerifier::peek_verified(event)
            else {
                return false;
            };
            if !verified.status.is_confirmed() {
                return false;
            }
            let my_hex = my_pk.to_hex();
            if !verified.recipient_pubkey.eq_ignore_ascii_case(&my_hex)
                || verified.sender_pubkey.eq_ignore_ascii_case(&my_hex)
            {
                return false;
            }
            !is_event_blocked_or_muted(event, &verified.sender_pubkey)
        }
        Kind::BadgeAward => {
            event.pubkey != *my_pk
                && crate::utils::nip58::badge_award_is_authentic(event)
                && crate::utils::nip58::badge_award_recipient(event, my_pk)
                && !is_event_blocked_or_muted(event, &event.pubkey.to_hex())
        }
        Kind::Custom(k) if k == nostrblue_protocol::bch_tips::KIND_BCH_TIP => {
            #[cfg(feature = "bch")]
            {
                is_verified_bch_tip_for_user(event, my_pk)
            }
            #[cfg(not(feature = "bch"))]
            {
                false
            }
        }
        Kind::Custom(k) if k == nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP => {
            #[cfg(feature = "scruple")]
            {
                is_verified_scruple_tip_for_user(event, my_pk)
            }
            #[cfg(not(feature = "scruple"))]
            {
                false
            }
        }
        Kind::Custom(9321) => {
            #[cfg(feature = "cashu")]
            {
                event.pubkey != *my_pk
                    && !is_event_blocked_or_muted(event, &event.pubkey.to_hex())
            }
            #[cfg(not(feature = "cashu"))]
            {
                false
            }
        }
        Kind::Custom(k)
            if k == nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT
                || k == nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT =>
        {
            event.pubkey != *my_pk
                && crate::utils::nip52::parse_calendar_event(event).is_ok()
                && !is_event_blocked_or_muted(event, &event.pubkey.to_hex())
        }
        Kind::Custom(k) if k == nostrblue_protocol::nip52::KIND_CALENDAR_RSVP => {
            event.pubkey != *my_pk
                && crate::utils::nip52::parse_calendar_rsvp(event).is_ok()
                && !is_event_blocked_or_muted(event, &event.pubkey.to_hex())
        }
        Kind::TextNote
        | Kind::Repost
        | Kind::GenericRepost
        | Kind::Reaction
        | Kind::Comment
        | Kind::LongFormTextNote
        | Kind::Custom(9802)
        | Kind::Custom(818)
        | Kind::Custom(20)
        | Kind::Custom(21)
        | Kind::Custom(22)
        | Kind::Custom(1068)
        | Kind::Custom(1222)
        | Kind::Custom(1244) => {
            event.pubkey != *my_pk && !is_event_blocked_or_muted(event, &event.pubkey.to_hex())
        }
        Kind::Custom(k)
            if k == nostrblue_protocol::attestations::KIND_ATTESTATION_REQUEST =>
        {
            event.pubkey != *my_pk && !is_event_blocked_or_muted(event, &event.pubkey.to_hex())
        }
        _ => false,
    }
}

/// True while `generation` is still the live one and no stop was requested.
fn realtime_generation_is_live(generation: u64) -> bool {
    !REALTIME_STOPPED.load(Ordering::SeqCst)
        && REALTIME_GENERATION.load(Ordering::SeqCst) == generation
}

/// Re-arm decision once a listener has ended or the interval elapsed: only
/// a still-signed-in session that was neither stopped on purpose nor
/// superseded by a newer arm gets a fresh subscription.
fn should_rearm(
    stopped_deliberately: bool,
    authenticated: bool,
    generation_changed: bool,
) -> bool {
    !stopped_deliberately && authenticated && !generation_changed
}

/// Clear the published id if it belongs to `id` — never a newer arm's.
fn clear_published_subscription_id(id: &SubscriptionId) {
    let is_mine = SUBSCRIPTION_ID.read().as_ref() == Some(id);
    if is_mine {
        *SUBSCRIPTION_ID.write() = None;
    }
}

/// Take the live mention subscription when `generation` owns it — or whoever
/// owns it when `None` (`stop`). Synchronous: no await may follow inside.
fn take_realtime_sub(generation: Option<u64>) -> Option<crate::stores::subscription_manager::SpawnedSubscription> {
    let mut slot = REALTIME_SUB.write();
    let owned = match slot.as_ref() {
        Some((owner, _)) => generation.is_none_or(|g| g == *owner),
        None => false,
    };
    if owned {
        slot.take().map(|(_, sub)| sub)
    } else {
        None
    }
}

/// Take the e/q-tag helpers owned by `generation` — all of them when `None`.
fn take_etag_qtag_subscriptions(
    generation: Option<u64>,
) -> Vec<crate::stores::subscription_manager::SpawnedSubscription> {
    let mut slot = ETAG_QTAG_SUBS.write();
    let mut taken = Vec::new();
    let mut kept = Vec::new();
    for (owner, sub) in slot.drain(..) {
        if generation.is_none_or(|g| g == owner) {
            taken.push(sub);
        } else {
            kept.push((owner, sub));
        }
    }
    *slot = kept;
    taken
}

/// Close the live mention subscription and the e/q-tag helpers owned by
/// `generation` (every one when `None`). Both slots are emptied
/// synchronously before the first await, so a re-entrant
/// `start_realtime_subscription` during the shutdown awaits never observes
/// a stale id.
async fn retire_realtime_subscriptions(generation: Option<u64>) {
    let sub = take_realtime_sub(generation);
    let helpers = take_etag_qtag_subscriptions(generation);
    let observe_guard = if generation.is_none() {
        OBSERVE_BADGE_GUARD.write().take()
    } else {
        None
    };
    if let Some(sub) = &sub {
        clear_published_subscription_id(sub.sub_id());
    }
    if let Some(sub) = sub {
        sub.shutdown().await;
    }
    if let Some(guard) = observe_guard {
        guard.shutdown().await;
    }
    for helper in helpers {
        helper.shutdown().await;
    }
}

/// Re-arm loop for the realtime mention subscription. Owns it end to end:
/// issue, wait for the stream to end OR the re-arm interval, close, decide,
/// repeat with `since` = last sync.
///
/// Previously the REQ auto-closed 600 s after EOSE and nothing re-issued it
/// (the end hook only cleared ids), so live notifications silently stopped
/// after ten minutes until restart. The REQ is long-lived now: this loop
/// closes it itself, which the SDK only honours for non-auto-closing REQs.
async fn run_realtime_rearm_loop(my_pubkey: PublicKey, generation: u64, session_gen: u64) {
    use futures::FutureExt;
    let interval = std::time::Duration::from_secs(REALTIME_REARM_INTERVAL_SECS);
    // Dedup counted event IDs across periodic re-arms (keyed by active `checked_at`)
    // so re-arming the REQ every 10 minutes never double-increments `UNREAD_COUNT`.
    let counted_events: Arc<std::sync::Mutex<(i64, std::collections::HashSet<EventId>)>> =
        Arc::new(std::sync::Mutex::new((get_checked_at(), std::collections::HashSet::new())));
    loop {
        if !realtime_generation_is_live(generation)
            || !auth_store::is_authenticated()
            || !auth_store::session_current(session_gen)
        {
            log::debug!("Notification re-arm loop {generation}: standing down");
            return;
        }
        // Resolved per arm: a client rebuild must not leave us on a dead client.
        let client = match nostr_client::get_client() {
            Some(c) => c,
            None => {
                log::warn!(
                    "Notification re-arm loop {generation}: no client yet, retrying in {:?}",
                    REALTIME_RETRY_DELAY
                );
                crate::platform::timer::sleep(REALTIME_RETRY_DELAY).await;
                if realtime_generation_is_live(generation) {
                    continue;
                }
                return;
            }
        };
        nostr_client::ensure_relays_ready(&client).await;
        if !realtime_generation_is_live(generation) {
            return;
        }
        let holder_since = crate::stores::subscription_coordinator::holder_since_for_read_relays(
            "notifications:live",
            &client,
        )
        .await
        .map(|ts| ts.saturating_sub(120))
        .unwrap_or(0);
        let since_secs = realtime_since(crate::platform::timestamp::now_secs(), get_checked_at())
            .max(holder_since);
        let filter = Filter::new()
            .kinds(notification_subscription_kinds())
            .pubkey(my_pubkey)
            .since(nostr::types::time::Timestamp::from(since_secs))
            .limit(20);
        let (end_tx, end_rx) = tokio::sync::oneshot::channel::<()>();
        // The end hook is `Fn()` and may be invoked more than once; the
        // one-shot sender can only be taken once, so it lives behind a mutex.
        let end_tx = std::sync::Mutex::new(Some(end_tx));
        let my_pubkey_clone = my_pubkey;
        let counted_for_cb = Arc::clone(&counted_events);
        let armed = subscription_manager::spawn_subscription_forever_with_end(
            client.clone(),
            subscription_manager::SubTarget::Auto(filter),
            // Long-lived: this loop closes and re-issues the REQ itself.
            None,
            // Stand down as soon as a newer generation (or a stop) lands.
            #[allow(clippy::arc_with_non_send_sync)]
            std::sync::Arc::new(std::sync::Mutex::new(Box::new(move || {
                REALTIME_GENERATION.load(Ordering::SeqCst) != generation
                    || !auth_store::session_current(session_gen)
            }))),
            #[allow(clippy::arc_with_non_send_sync)]
            std::sync::Arc::new(std::sync::Mutex::new(Box::new(
                move |event: &nostr::event::Event| {
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                    let checked_at = get_checked_at();
                    if should_count_live_notification(event, &my_pubkey_clone, checked_at) {
                        let is_new = {
                            let mut guard = counted_for_cb
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            if guard.0 != checked_at || guard.1.len() > 4_096 {
                                guard.0 = checked_at;
                                guard.1.clear();
                            }
                            guard.1.insert(event.id)
                        };
                        if !is_new {
                            return;
                        }
                        log::debug!(
                            "New notification received: kind={}, from={}, created_at={}",
                            event.kind,
                            event.pubkey,
                            event.created_at.as_secs()
                        );
                        increment_unread_count();
                        dispatch_os_alert_for_event(event);
                    }
                },
            ))),
            // Stream-end hook: wake the loop (dispatcher drain on a client
            // rebuild, raw stream end, …). The re-arm decision is the
            // loop's, not the hook's.
            #[allow(clippy::arc_with_non_send_sync)]
            std::sync::Arc::new(std::sync::Mutex::new(Box::new(move || {
                let taken = end_tx.lock().ok().and_then(|mut guard| guard.take());
                let _ = taken.map(|tx| tx.send(()));
            }))),
        )
        .await;
        let sub = match armed {
            Ok(sub) => {
                crate::stores::subscription_coordinator::register_subscription_holder(
                    sub.sub_id(),
                    "notifications:live",
                );
                sub
            }
            Err(e) => {
                log::error!(
                    "Failed to start notification subscription: {e}; retrying in {:?}",
                    REALTIME_RETRY_DELAY
                );
                crate::platform::timer::sleep(REALTIME_RETRY_DELAY).await;
                if should_rearm(
                    REALTIME_STOPPED.load(Ordering::SeqCst),
                    auth_store::is_authenticated(),
                    REALTIME_GENERATION.load(Ordering::SeqCst) != generation,
                ) {
                    continue;
                }
                return;
            }
        };

        log::info!(
            "Real-time notification subscription armed (generation {generation}): {:?}",
            sub.sub_id()
        );
        *SUBSCRIPTION_ID.write() = Some(sub.sub_id().clone());
        *REALTIME_SUB.write() = Some((generation, sub));

        // Stopped/superseded while the awaits above were in flight: the stop
        // could not see this arm yet — close it ourselves.
        if !realtime_generation_is_live(generation) {
            retire_realtime_subscriptions(Some(generation)).await;
            return;
        }

        // Wait for the stream to end OR the re-arm interval, whichever first.
        let deadline = crate::platform::timer::sleep(interval).fuse();
        let ended = end_rx.fuse();
        futures::pin_mut!(deadline, ended);
        futures::select! {
            _ = ended => log::info!(
                "Notification listener ended (generation {generation})"
            ),
            _ = deadline => log::debug!(
                "Notification re-arm interval elapsed (generation {generation})"
            ),
        };

        retire_realtime_subscriptions(Some(generation)).await;
        if !should_rearm(
            REALTIME_STOPPED.load(Ordering::SeqCst),
            auth_store::is_authenticated(),
            REALTIME_GENERATION.load(Ordering::SeqCst) != generation,
        ) {
            log::info!("Notification subscription not re-armed (stopped, logged out or superseded)");
            return;
        }
    }
}

/// Stop real-time notification subscription
///
/// Invalidates the live subscription synchronously — before any await — so
/// a re-entrant `start_realtime_subscription` during the shutdown awaits
/// below never sees a stale id (it used to be cleared only after them).
pub async fn stop_realtime_subscription() {
    REALTIME_STOPPED.store(true, Ordering::SeqCst);
    REALTIME_GENERATION.fetch_add(1, Ordering::SeqCst);
    *SUBSCRIPTION_ID.write() = None;
    settings_store::sync_android_bg_relay_service(false);
    let guard = OBSERVE_BADGE_GUARD.write().take();
    retire_realtime_subscriptions(None).await;
    if let Some(guard) = guard {
        log::info!("Stopping observe-based notification badge");
        guard.shutdown().await;
    }
}

/// Split own note ids into at most [`ETAG_QTAG_MAX_SUBSCRIPTIONS`] chunks of
/// at least [`ETAG_QTAG_IDS_PER_FILTER`] ids each — more ids make for wider
/// filters, never for more REQs.
#[cfg(test)]
fn etag_qtag_chunks(ids: &[EventId]) -> Vec<&[EventId]> {
    if ids.is_empty() {
        return Vec::new();
    }
    let chunk_size = ids
        .len()
        .div_ceil(ETAG_QTAG_MAX_SUBSCRIPTIONS)
        .max(ETAG_QTAG_IDS_PER_FILTER);
    ids.chunks(chunk_size).collect()
}

/// The OR'd filter pair for one e/q-tag REQ: replies (`#e`) and quotes (`#q`)
/// to `ids` since `since`. Two filters, because NIP-01 ANDs the fields of a
/// single filter — one filter with both tags would only match notes that
/// are a reply AND a quote of the same set.
#[cfg(test)]
fn etag_qtag_filters(ids: &[EventId], since: nostr::types::time::Timestamp) -> Vec<Filter> {
    vec![
        Filter::new()
            .kind(Kind::TextNote)
            .events(ids.iter().copied())
            .since(since)
            .limit(ETAG_QTAG_FILTER_LIMIT),
        Filter::new()
            .kind(Kind::TextNote)
            .custom_tags(
                SingleLetterTag::LOWERCASE_Q,
                ids.iter().map(|id| id.to_hex()),
            )
            .since(since)
            .limit(ETAG_QTAG_FILTER_LIMIT),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)] // used by the runtime-backed tests only
    use dioxus::prelude::*;
    use dioxus::signals::ReadableExt;

    fn ids(n: usize) -> Vec<EventId> {
        (0..n)
            .map(|i| EventId::from_hex(&format!("{i:064x}")).expect("64 hex chars"))
            .collect()
    }

    #[test]
    fn rearm_only_for_a_live_signed_in_session() {
        assert!(
            should_rearm(false, true, false),
            "interval elapsed on a live session"
        );
        assert!(!should_rearm(true, true, false), "a deliberate stop wins");
        assert!(!should_rearm(false, false, false), "logged out");
        assert!(
            !should_rearm(false, true, true),
            "superseded: the newer arm owns the REQ"
        );
        assert!(!should_rearm(true, false, true));
    }

    #[test]
    fn since_never_repulls_more_than_the_initial_arm() {
        const DAY: u64 = 86400;
        // Fresh install (never checked): the 7-day lookback floor.
        assert_eq!(realtime_since(100 * DAY, 0), 93 * DAY);
        // Checked recently: the pointer wins over the floor.
        assert_eq!(realtime_since(100 * DAY, (99 * DAY) as i64), 99 * DAY);
        // Checked long ago: the floor wins (bounded backfill).
        assert_eq!(realtime_since(100 * DAY, (10 * DAY) as i64), 93 * DAY);
        // A corrupt negative pointer is treated as 0.
        assert_eq!(realtime_since(100 * DAY, -5), 93 * DAY);
        // Clock earlier than the lookback: no underflow.
        assert_eq!(realtime_since(DAY, 0), 0);
    }

    #[test]
    fn etag_qtag_reqs_are_capped_at_five_and_pack_ids() {
        // 500 own ids (the lookup cap): exactly 5 REQs of 100 ids — the old
        // scheme issued 20 for the same list.
        let five_hundred = ids(500);
        let chunks = etag_qtag_chunks(&five_hundred);
        assert_eq!(chunks.len(), 5);
        assert!(chunks.iter().all(|c| c.len() == 100));
        // A handful of notes: a single REQ.
        let seven = ids(7);
        let chunks = etag_qtag_chunks(&seven);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].len(), 7);
        // Over the cap: wider filters, still never more than 5 REQs.
        let over_cap = ids(1001);
        let chunks = etag_qtag_chunks(&over_cap);
        assert_eq!(chunks.len(), 5);
        // Every id is covered, in 5 REQs of ~201 (the last is the remainder).
        assert_eq!(chunks.iter().map(|c| c.len()).sum::<usize>(), 1001);
        assert!(chunks.iter().all(|c| c.len() <= 201));
        // Nothing to watch: no REQ at all.
        assert!(etag_qtag_chunks(&[]).is_empty());
    }

    #[test]
    fn etag_qtag_filters_or_replies_and_quotes_instead_of_anding() {
        let ids = ids(3);
        let since = nostr::types::time::Timestamp::from(1_700_000_000_u64);
        let filters = etag_qtag_filters(&ids, since);
        assert_eq!(filters.len(), 2, "replies OR quotes = two OR'd filters in one REQ");

        // Replies: the `#e` set carries the ids and there is no `#q` constraint.
        let replies = &filters[0];
        let e = replies
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_E)
            .expect("#e");
        assert_eq!(e.len(), 3);
        assert!(e.contains(&ids[0].to_hex()));
        assert!(!replies.generic_tags.contains_key(&SingleLetterTag::LOWERCASE_Q));

        // Quotes: the `#q` set carries the ids and there is no `#e` constraint.
        let quotes = &filters[1];
        let q = quotes
            .generic_tags
            .get(&SingleLetterTag::LOWERCASE_Q)
            .expect("#q");
        assert_eq!(q.len(), 3);
        assert!(q.contains(&ids[2].to_hex()));
        assert!(!quotes.generic_tags.contains_key(&SingleLetterTag::LOWERCASE_E));

        for f in &filters {
            assert_eq!(f.kinds.as_ref().map(|k| k.contains(&Kind::TextNote)), Some(true));
            assert_eq!(f.since, Some(since));
            assert_eq!(f.limit, Some(ETAG_QTAG_FILTER_LIMIT));
        }
    }

    /// Generation-tagged ownership: a superseded loop only ever takes its
    /// own helpers; `stop` (None) takes all of them. Dropping the guards
    /// spawns their cleanup tasks, which needs a Dioxus runtime AND a live
    /// scope on this thread (same harness as `stores/social/dms.rs`).
    #[test]
    fn helpers_are_taken_only_by_their_owner_or_a_stop() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        vdom.runtime().in_scope(dioxus::core::ScopeId::ROOT, || {
            let client = Arc::new(nostr_sdk::client::Client::default());
            let guard = |name: &str| {
                crate::stores::subscription_manager::SpawnedSubscription::track(
                    client.clone(),
                    SubscriptionId::new(name),
                )
            };
            ETAG_QTAG_SUBS.write().clear();
            ETAG_QTAG_SUBS
                .write()
                .extend([(1, guard("a")), (1, guard("b")), (2, guard("c"))]);

            let taken = take_etag_qtag_subscriptions(Some(1));
            assert_eq!(taken.len(), 2);
            assert_eq!(taken[0].sub_id(), &SubscriptionId::new("a"));
            assert_eq!(taken[1].sub_id(), &SubscriptionId::new("b"));
            {
                let kept = ETAG_QTAG_SUBS.read();
                assert_eq!(kept.len(), 1);
                assert_eq!(kept[0].0, 2);
            }
            assert!(take_etag_qtag_subscriptions(Some(3)).is_empty());
            assert_eq!(take_etag_qtag_subscriptions(None).len(), 1);
            assert!(ETAG_QTAG_SUBS.read().is_empty());
        });
    }

    /// The live-subscription slot follows the same ownership rule, and the
    /// published id is only cleared by the arm that published it.
    #[test]
    fn live_slot_and_published_id_follow_ownership() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        vdom.runtime().in_scope(dioxus::core::ScopeId::ROOT, || {
            let client = Arc::new(nostr_sdk::client::Client::default());
            let sub = crate::stores::subscription_manager::SpawnedSubscription::track(
                client,
                SubscriptionId::new("live"),
            );
            *REALTIME_SUB.write() = Some((7, sub));
            *SUBSCRIPTION_ID.write() = Some(SubscriptionId::new("live"));

            // Another generation's cleanup leaves both alone.
            assert!(take_realtime_sub(Some(6)).is_none());
            assert!(REALTIME_SUB.read().is_some());
            clear_published_subscription_id(&SubscriptionId::new("other"));
            assert_eq!(*SUBSCRIPTION_ID.read(), Some(SubscriptionId::new("live")));

            // The owner's cleanup takes the slot and clears its own id.
            let taken = take_realtime_sub(Some(7)).expect("owner takes its own");
            assert_eq!(taken.sub_id(), &SubscriptionId::new("live"));
            assert!(REALTIME_SUB.read().is_none());
            clear_published_subscription_id(taken.sub_id());
            assert_eq!(*SUBSCRIPTION_ID.read(), None);
        });
    }

    #[test]
    fn notification_subscription_kinds_respect_feature_gates() {
        let kinds = notification_subscription_kinds();
        let has_scruple = kinds.contains(&Kind::Custom(
            nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP,
        ));
        let has_bch = kinds.contains(&Kind::Custom(
            nostrblue_protocol::bch_tips::KIND_BCH_TIP,
        ));
        let has_cashu = kinds.contains(&Kind::Custom(9321));
        assert!(kinds.contains(&Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP)));
        assert!(kinds.contains(&Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP)));
        assert_eq!(has_scruple, cfg!(feature = "scruple"));
        assert_eq!(has_bch, cfg!(feature = "bch"));
        assert_eq!(has_cashu, cfg!(feature = "cashu"));
    }

    #[test]
    fn should_count_live_notification_blocks_forged_badges_and_unclassified_events() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        use nostr::key::Keys;

        let recipient = Keys::generate();
        let real_issuer = Keys::generate();
        let forger = Keys::generate();
        let checked_at = 1_700_000_000_i64;
        let fresh_ts = nostr::types::time::Timestamp::from(1_700_000_100_u64);

        // Forged kind:8 badge award: `a` tag names `real_issuer`, signed by `forger`.
        let forged_badge = EventBuilder::new(Kind::BadgeAward, "")
            .tags([
                Tag::custom("a", [format!("30009:{}:vip", real_issuer.public_key().to_hex())]),
                Tag::custom("p", [recipient.public_key().to_hex()]),
            ])
            .custom_created_at(fresh_ts)
            .finalize(&forger)
            .expect("sign forged badge");
        assert!(
            !should_count_live_notification(&forged_badge, &recipient.public_key(), checked_at),
            "forged badge award signed by non-issuer must not increment unread count"
        );

        // Authentic badge award addressed to someone else must not count for `recipient`.
        let other_recipient = Keys::generate();
        let wrong_recipient_badge = EventBuilder::new(Kind::BadgeAward, "")
            .tags([
                Tag::custom("a", [format!("30009:{}:vip", real_issuer.public_key().to_hex())]),
                Tag::custom("p", [other_recipient.public_key().to_hex()]),
            ])
            .custom_created_at(fresh_ts)
            .finalize(&real_issuer)
            .expect("sign badge for other user");
        assert!(
            !should_count_live_notification(
                &wrong_recipient_badge,
                &recipient.public_key(),
                checked_at
            ),
            "badge award for another recipient must not count"
        );

        // Authentic badge award signed by issuer and naming `recipient` counts.
        let valid_badge = EventBuilder::new(Kind::BadgeAward, "")
            .tags([
                Tag::custom("a", [format!("30009:{}:vip", real_issuer.public_key().to_hex())]),
                Tag::custom("p", [recipient.public_key().to_hex()]),
            ])
            .custom_created_at(fresh_ts)
            .finalize(&real_issuer)
            .expect("sign authentic badge");
        assert!(
            should_count_live_notification(&valid_badge, &recipient.public_key(), checked_at),
            "authentic badge award addressed to recipient must count"
        );

        // Unverified BCH / Scruple tip events must not inflate unread badges.
        let unverified_bch = EventBuilder::new(
            Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP),
            "",
        )
        .tags([Tag::custom("p", [recipient.public_key().to_hex()])])
        .custom_created_at(fresh_ts)
        .finalize(&forger)
        .expect("sign unverified bch tip");
        assert!(!should_count_live_notification(
            &unverified_bch,
            &recipient.public_key(),
            checked_at
        ));

        let unverified_scruple = EventBuilder::new(
            Kind::Custom(nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP),
            "",
        )
        .tags([Tag::custom("p", [recipient.public_key().to_hex()])])
        .custom_created_at(fresh_ts)
        .finalize(&forger)
        .expect("sign unverified scruple tip");
        assert!(!should_count_live_notification(
            &unverified_scruple,
            &recipient.public_key(),
            checked_at
        ));

        // Forged BOLT12 zap and unverified On-Chain BTC zap must not inflate unread badges.
        let forged_bolt12 = EventBuilder::new(
            Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP),
            "",
        )
        .tags([Tag::custom("p", [recipient.public_key().to_hex()])])
        .custom_created_at(fresh_ts)
        .finalize(&forger)
        .expect("sign forged bolt12 zap");
        assert!(!should_count_live_notification(
            &forged_bolt12,
            &recipient.public_key(),
            checked_at
        ));

        let unverified_onchain = EventBuilder::new(
            Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP),
            "",
        )
        .tags([
            Tag::custom("p", [recipient.public_key().to_hex()]),
            Tag::custom("i", [format!("bitcoin:tx:{}", "a".repeat(64))]),
            Tag::custom("amount", ["21000"]),
        ])
        .custom_created_at(fresh_ts)
        .finalize(&forger)
        .expect("sign unverified onchain zap");
        assert!(!should_count_live_notification(
            &unverified_onchain,
            &recipient.public_key(),
            checked_at
        ));

        // Unknown / unclassified event kind must never cause phantom unread counts.
        let unknown_kind = EventBuilder::new(Kind::Custom(39999), "")
            .tags([Tag::custom("p", [recipient.public_key().to_hex()])])
            .custom_created_at(fresh_ts)
            .finalize(&forger)
            .expect("sign unknown kind");
        assert!(!should_count_live_notification(
            &unknown_kind,
            &recipient.public_key(),
            checked_at
        ));
    }

    #[test]
    fn bolt12_zap_live_notification_fails_closed_until_kind_10058_bound() {
        use nostrblue_protocol::nips::bolt12::{
            canonicalize_mainnet_bolt12_offer, BITCOIN_MAINNET_CHAIN_HASH,
        };
        use nostrblue_protocol::nips::nip_b1::{
            bolts1346_constants::*, build_bolt12_zap_event_builder,
            build_bolt12_zap_intent_builder, expected_payer_note, ln_branch, tagged_hash,
            Bolt12ZapIntentParams, TAG_INVOICE_SIGNATURE, TAG_LN_LEAF, TAG_LN_NONCE,
            TAG_PAYER_PROOF_SIGNATURE,
        };
        use secp256k1::{Keypair, PublicKey as SecpPublicKey, Secp256k1, SecretKey};
        use sha2::{Digest, Sha256};

        const BECH32_CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
        fn encode_bolt12_bech32(hrp: &str, payload: &[u8]) -> String {
            let mut out = String::with_capacity(hrp.len() + 1 + (payload.len() * 8).div_ceil(5));
            out.push_str(hrp);
            out.push('1');
            let mut acc: u32 = 0;
            let mut bits: u32 = 0;
            for &b in payload {
                acc = (acc << 8) | u32::from(b);
                bits += 8;
                while bits >= 5 {
                    bits -= 5;
                    out.push(BECH32_CHARSET[((acc >> bits) & 0x1f) as usize] as char);
                }
            }
            if bits > 0 {
                out.push(BECH32_CHARSET[((acc << (5 - bits)) & 0x1f) as usize] as char);
            }
            out
        }
        fn write_bigsize(v: u64, out: &mut Vec<u8>) {
            if v < 0xfd {
                out.push(v as u8);
            } else if v <= 0xffff {
                out.push(0xfd);
                out.extend_from_slice(&(v as u16).to_be_bytes());
            } else if v <= 0xffff_ffff {
                out.push(0xfe);
                out.extend_from_slice(&(v as u32).to_be_bytes());
            } else {
                out.push(0xff);
                out.extend_from_slice(&v.to_be_bytes());
            }
        }
        fn encode_tu64(val: u64) -> Vec<u8> {
            if val == 0 {
                return Vec::new();
            }
            let be = val.to_be_bytes();
            let first = be.iter().position(|&b| b != 0).unwrap_or(8);
            be[first..].to_vec()
        }
        fn make_tlv(t: u64, val: &[u8]) -> (u64, Vec<u8>) {
            let mut out = Vec::new();
            write_bigsize(t, &mut out);
            write_bigsize(val.len() as u64, &mut out);
            out.extend_from_slice(val);
            (t, out)
        }
        fn reduce_merkle(nodes: &[[u8; 32]]) -> [u8; 32] {
            if nodes.len() == 1 {
                return nodes[0];
            }
            let k = 1usize << (usize::BITS - 1 - (nodes.len() - 1).leading_zeros());
            ln_branch(reduce_merkle(&nodes[..k]), reduce_merkle(&nodes[k..]))
        }
        fn merkle_root(tlvs: &[(u64, Vec<u8>)]) -> [u8; 32] {
            let first_bytes = &tlvs[0].1;
            let nodes: Vec<[u8; 32]> = tlvs
                .iter()
                .map(|(t, raw)| {
                    let leaf = tagged_hash(TAG_LN_LEAF, raw);
                    let mut nonce_tag = Vec::with_capacity(TAG_LN_NONCE.len() + first_bytes.len());
                    nonce_tag.extend_from_slice(TAG_LN_NONCE);
                    nonce_tag.extend_from_slice(first_bytes);
                    let mut type_bytes = Vec::new();
                    write_bigsize(*t, &mut type_bytes);
                    let nonce = tagged_hash(&nonce_tag, &type_bytes);
                    ln_branch(leaf, nonce)
                })
                .collect();
            reduce_merkle(&nodes)
        }
        fn make_kp(seed: u8) -> (Keypair, [u8; 33]) {
            let secp = Secp256k1::new();
            let sk = SecretKey::from_byte_array(&[seed; 32]).unwrap();
            let kp = Keypair::from_secret_key(&secp, &sk);
            let pk = SecpPublicKey::from_keypair(&kp).serialize();
            (kp, pk)
        }
        type TestOfferParts = (String, Keypair, [u8; 33], Vec<(u64, Vec<u8>)>);
        fn make_offer(seed: u8, desc: &[u8]) -> TestOfferParts {
            let (kp, pk) = make_kp(seed);
            let tlvs = vec![
                make_tlv(TLV_OFFER_CHAINS, &BITCOIN_MAINNET_CHAIN_HASH),
                make_tlv(10, desc),
                make_tlv(22, &pk),
            ];
            let payload: Vec<u8> = tlvs.iter().flat_map(|(_, b)| b.iter().copied()).collect();
            let offer =
                canonicalize_mainnet_bolt12_offer(&encode_bolt12_bech32("lno", &payload)).unwrap();
            (offer, kp, pk, tlvs)
        }

        use nostr::event::FinalizeEvent;
        use nostr::key::Keys;
        use nostr::types::Timestamp;

        let secp = Secp256k1::new();
        let (offer, payee_kp, payee_pk, offer_tlvs) = make_offer(0x41, b"notif-test");
        let (other_offer, _, _, _) = make_offer(0x42, b"other-offer");
        let (payer_kp, payer_pk) = make_kp(0x43);

        let recipient = Keys::generate();
        let payer = Keys::generate();
        let recipient_hex = recipient.public_key().to_hex();
        let checked_at = 1_700_000_000i64;
        let fresh_ts = Timestamp::from(1_700_000_120u64);
        let amount_msats = 21_000u64;

        let intent_ev = build_bolt12_zap_intent_builder(&Bolt12ZapIntentParams {
            recipient_pubkey: recipient.public_key(),
            amount_msats,
            offer: offer.clone(),
            zap_id: "0123456789abcdef0123456789abcdef".to_string(),
            target_event_id: None,
            target_coordinate: None,
            target_kind: None,
            comment: "self-signed attacker zap".to_string(),
            relays: Vec::new(),
        })
        .expect("intent builder")
        .custom_created_at(fresh_ts)
        .finalize(&payer)
        .expect("sign intent");

        let preimage = [0x99u8; 32];
        let payment_hash: [u8; 32] = Sha256::digest(preimage).into();
        let payer_note = expected_payer_note(&intent_ev.id.to_hex());

        let mut invoice_tlvs = vec![make_tlv(TLV_INVREQ_METADATA, &[0xde, 0xad, 0xbe, 0xef])];
        invoice_tlvs.extend(offer_tlvs);
        invoice_tlvs.push(make_tlv(TLV_INVREQ_CHAIN, &BITCOIN_MAINNET_CHAIN_HASH));
        invoice_tlvs.push(make_tlv(TLV_INVREQ_PAYER_ID, &payer_pk));
        invoice_tlvs.push(make_tlv(TLV_INVREQ_PAYER_NOTE, payer_note.as_bytes()));
        invoice_tlvs.push(make_tlv(TLV_INVOICE_CREATED_AT, &encode_tu64(1_700_000_100)));
        invoice_tlvs.push(make_tlv(TLV_INVOICE_PAYMENT_HASH, &payment_hash));
        invoice_tlvs.push(make_tlv(TLV_INVOICE_AMOUNT, &encode_tu64(amount_msats)));
        invoice_tlvs.push(make_tlv(TLV_INVOICE_NODE_ID, &payee_pk));
        invoice_tlvs.sort_by_key(|(t, _)| *t);

        let inv_root = merkle_root(&invoice_tlvs);
        let inv_sig = secp
            .sign_schnorr_no_aux_rand(&tagged_hash(TAG_INVOICE_SIGNATURE, &inv_root), &payee_kp)
            .to_byte_array();

        let mut proof_body_tlvs = invoice_tlvs.clone();
        proof_body_tlvs.push(make_tlv(TLV_PROOF_PREIMAGE, &preimage));
        let proof_root = merkle_root(&proof_body_tlvs);
        let proof_sig = secp
            .sign_schnorr_no_aux_rand(
                &tagged_hash(TAG_PAYER_PROOF_SIGNATURE, &proof_root),
                &payer_kp,
            )
            .to_byte_array();

        let mut wire_tlvs = invoice_tlvs;
        wire_tlvs.push(make_tlv(TLV_SIGNATURE, &inv_sig));
        wire_tlvs.push(make_tlv(TLV_PROOF_SIGNATURE, &proof_sig));
        wire_tlvs.push(make_tlv(TLV_PROOF_PREIMAGE, &preimage));
        wire_tlvs.sort_by_key(|(t, _)| *t);
        let wire_bytes: Vec<u8> = wire_tlvs
            .into_iter()
            .flat_map(|(_, b)| b.into_iter())
            .collect();
        let proof_lnp = encode_bolt12_bech32(HRP_PAYER_PROOF, &wire_bytes);

        let ev = build_bolt12_zap_event_builder(&intent_ev, &proof_lnp, false)
            .expect("build valid bolt12 zap")
            .custom_created_at(fresh_ts)
            .finalize(&payer)
            .expect("sign bolt12 zap");

        // 1. Missing kind:10058 cache -> fails closed.
        assert!(
            !should_count_live_notification(&ev, &recipient.public_key(), checked_at),
            "pending kind:10058 offer list must fail closed"
        );

        // 2. Cached kind:10058 with a different offer -> fails closed.
        crate::stores::bolt12_store::store_cached_bolt12_offers(
            &recipient_hex,
            vec![other_offer],
        );
        assert!(
            !should_count_live_notification(&ev, &recipient.public_key(), checked_at),
            "unrelated offer must not count as a live BOLT12 zap notification"
        );

        // 3. Cached kind:10058 binding the exact offer -> counts.
        crate::stores::bolt12_store::store_cached_bolt12_offers(&recipient_hex, vec![offer]);
        assert!(
            should_count_live_notification(&ev, &recipient.public_key(), checked_at),
            "bound kind:10058 offer must count as a live BOLT12 zap notification"
        );
    }
}
