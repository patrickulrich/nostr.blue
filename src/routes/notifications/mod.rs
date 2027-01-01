use nostrblue_protocol::CompactSortExt;
mod cards;
mod grouping;
mod loader;
mod summary;

use crate::components::icons::{
    AlertTriangleIcon, BellIcon, CheckCircleIcon, ChevronDownIcon, ChevronUpIcon, FilterIcon,
    LockIcon, RefreshIcon, SettingsIcon, ShieldIcon, XIcon,
};
use crate::components::{
    CardErrorBoundary, ClientInitializing, LoadMoreNotice, NewItemsNotice, PublishQueueIndicator,
    WotTogglePill,
};
use crate::error::NostrBlueError;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{
    use_infinite_scroll_with_generation, use_mute_block_cache, use_pinned_since,
    use_relay_subscription,
};
use crate::platform::os_notify::{self, NotificationPermissionState};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::social::{lists_store, wot_store};
use crate::stores::ui::settings_store::{self, NotificationAudience, SETTINGS};
use crate::stores::{auth_store, nostr_client, notifications as notif_store};
use crate::utils::debounced_collector::DebouncedCollector;
use cards::{render_notification_item, NotificationCardSkeleton};
use dioxus::prelude::*;
use futures::join;
use grouping::{group_notifications, slice_display_items_by_filter, NotificationDisplayItem};
use loader::{
    classify_notification, extract_actor_pubkey, get_event, get_event_id, get_timestamp,
    load_cached_notifications, prefetch_notification_authors, prefetch_notification_posts,
    stream_notifications,
};
use nostr_sdk::prelude::{Event as NostrEvent, Filter, Kind, PublicKey};
use nostrblue_protocol::anti_spam::{classify_spam, DuplicateSpamWindow};
use nostrblue_protocol::notification_policy::local_epoch_day;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;
use summary::{compute_activity_summary, NotificationSummaryStrip, SummaryPeriod};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum NotificationType {
    Mention(NostrEvent),
    Reply(NostrEvent),
    Reaction(NostrEvent),
    Repost(NostrEvent),
    Quote(NostrEvent),
    Zap(NostrEvent),
    Bolt12Zap(NostrEvent),
    OnchainZap(NostrEvent),
    #[cfg(feature = "cashu")]
    Nutzap(NostrEvent),
    #[cfg(feature = "scruple")]
    ScrupleTip(NostrEvent),
    #[cfg(feature = "bch")]
    BchTip(NostrEvent),
    BadgeAward(NostrEvent),
    Highlight(NostrEvent),
    WikiMergeRequest(NostrEvent),
    AttestationRequest(NostrEvent),
    EventInvite(NostrEvent),
    EventRsvp(NostrEvent),
    EventUpdate(NostrEvent),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotificationFilter {
    All,
    Replies,
    Mentions,
    Reactions,
    Reposts,
    Zaps,
    Events,
    Badges,
    Attestations,
    WikiAndHighlights,
}

impl NotificationFilter {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Replies => "Replies",
            Self::Mentions => "Mentions",
            Self::Reactions => "Reactions",
            Self::Reposts => "Reposts",
            Self::Zaps => "Zaps",
            Self::Events => "Events",
            Self::Badges => "Badges",
            Self::Attestations => "Attestations",
            Self::WikiAndHighlights => "Wiki & Highlights",
        }
    }

    pub(super) fn matches(self, notification: &NotificationType) -> bool {
        match self {
            Self::All => true,
            Self::Replies => matches!(notification, NotificationType::Reply(_)),
            Self::Mentions => matches!(notification, NotificationType::Mention(_)),
            Self::Reactions => matches!(notification, NotificationType::Reaction(_)),
            Self::Reposts => matches!(
                notification,
                NotificationType::Repost(_) | NotificationType::Quote(_)
            ),
            Self::Zaps => {
                let is_zap = matches!(
                    notification,
                    NotificationType::Zap(_)
                        | NotificationType::Bolt12Zap(_)
                        | NotificationType::OnchainZap(_)
                );
                #[cfg(feature = "scruple")]
                let is_zap = is_zap || matches!(notification, NotificationType::ScrupleTip(_));
                #[cfg(feature = "bch")]
                let is_zap = is_zap || matches!(notification, NotificationType::BchTip(_));
                #[cfg(feature = "cashu")]
                let is_zap = is_zap || matches!(notification, NotificationType::Nutzap(_));
                is_zap
            }
            Self::Events => matches!(
                notification,
                NotificationType::EventInvite(_)
                    | NotificationType::EventRsvp(_)
                    | NotificationType::EventUpdate(_)
            ),
            Self::Badges => matches!(notification, NotificationType::BadgeAward(_)),
            Self::Attestations => matches!(notification, NotificationType::AttestationRequest(_)),
            Self::WikiAndHighlights => matches!(
                notification,
                NotificationType::Highlight(_) | NotificationType::WikiMergeRequest(_)
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimeDivider {
    New,
    Today,
    Yesterday,
    ThisWeek,
    Earlier,
}

impl TimeDivider {
    fn label(self) -> &'static str {
        match self {
            Self::New => "New",
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::ThisWeek => "This Week",
            Self::Earlier => "Earlier",
        }
    }
}

fn time_divider_for(
    ts: u64,
    is_unread: bool,
    today_day: i64,
    tz_offset_secs: i32,
) -> TimeDivider {
    if is_unread {
        return TimeDivider::New;
    }
    let item_day = local_epoch_day(ts, tz_offset_secs);
    if item_day >= today_day {
        TimeDivider::Today
    } else if item_day == today_day - 1 {
        TimeDivider::Yesterday
    } else if item_day >= today_day - 6 {
        TimeDivider::ThisWeek
    } else {
        TimeDivider::Earlier
    }
}

#[derive(Clone, Debug, PartialEq)]
enum RenderedFeedRow {
    Item {
        item: NotificationDisplayItem,
        is_unread: bool,
        divider: Option<TimeDivider>,
    },
    CollapsedOutside {
        key: String,
        items: Vec<NotificationDisplayItem>,
    },
}

fn is_notification_muted(
    notif: &NotificationType,
    blocked_users: Option<&HashSet<String>>,
    muted_posts: Option<&HashSet<String>>,
    muted_words: Option<&HashSet<String>>,
) -> bool {
    let ev = get_event(notif);
    let actor = extract_actor_pubkey(notif).unwrap_or_default();
    if let Some(blocked) = blocked_users
        && !actor.is_empty()
        && blocked.contains(&actor)
    {
        return true;
    }
    if let Some(posts) = muted_posts {
        let eid = ev.id.to_hex();
        if posts.contains(&eid) {
            return true;
        }
        for tag in ev.tags.iter() {
            if matches!(tag.kind(), "e" | "E")
                && let Some(ref_id) = tag.content()
                && posts.contains(ref_id)
            {
                return true;
            }
        }
    }
    if !ev.content.is_empty() {
        if let Some(words) = muted_words
            && !words.is_empty()
        {
            let lower = ev.content.to_lowercase();
            if words
                .iter()
                .any(|w| !w.is_empty() && lower.contains(&w.to_lowercase()))
            {
                return true;
            }
        }
        let hashtags: Vec<String> = ev
            .tags
            .iter()
            .filter(|t| t.kind() == "t")
            .filter_map(|t| t.content().map(str::to_string))
            .collect();
        if lists_store::match_subscribed_mute_word(&ev.content, &hashtags).is_some() {
            return true;
        }
    }
    false
}

/// Whether a notification represents a verified zap/tip (exempt from anti-spam / anonymous WoT gate).
/// Unverified NIP-61 Nutzaps remain subject to WoT and anti-spam filtering.
fn is_zap_notification(notif: &NotificationType) -> bool {
    let z = matches!(
        notif,
        NotificationType::Zap(_)
            | NotificationType::Bolt12Zap(_)
            | NotificationType::OnchainZap(_)
    );
    #[cfg(feature = "scruple")]
    let z = z || matches!(notif, NotificationType::ScrupleTip(_));
    #[cfg(feature = "bch")]
    let z = z || matches!(notif, NotificationType::BchTip(_));
    #[cfg(feature = "cashu")]
    let z = z
        || matches!(notif, NotificationType::Nutzap(ev) if loader::extract_nutzap_amount(ev).is_some());
    z
}

fn is_read_only_login(method: &Option<auth_store::LoginMethod>) -> bool {
    let requires_signer = matches!(
        method,
        Some(auth_store::LoginMethod::BrowserExtension)
            | Some(auth_store::LoginMethod::PrivateKey)
            | Some(auth_store::LoginMethod::RemoteSigner)
    ) || {
        #[cfg(feature = "mobile_platform")]
        {
            matches!(method, Some(auth_store::LoginMethod::AndroidSigner))
        }
        #[cfg(not(feature = "mobile_platform"))]
        {
            false
        }
    };
    !requires_signer
}

#[component]
pub fn Notifications() -> Element {
    let initial_audience = SETTINGS.peek().notifications.default_audience;

    let mut notifications = use_signal(Vec::<NotificationType>::new);
    let mut pending_live = use_signal(Vec::<NotificationType>::new);
    let mut loading = use_signal(|| true);
    let mut refreshing = use_signal(|| false);
    let mut error = use_signal(|| None::<NostrBlueError>);
    let mut load_more_error = use_signal(|| false);
    let mut active_filter = use_signal(|| NotificationFilter::All);
    let mut audience = use_signal(move || initial_audience);
    let mut unread_only = use_signal(|| false);
    let mut summary_period = use_signal(|| SummaryPeriod::Last24h);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut visit_started = use_signal(|| false);
    let mut visit_marked_read = use_signal(|| false);
    let mut loaded_pubkey = use_signal(|| Option::<String>::None);
    let mut show_spam_drawer = use_signal(|| false);
    let mut revealed_outside_ids = use_signal(HashSet::<String>::new);
    let mut perm_banner_dismissed =
        use_signal(settings_store::is_notif_perm_banner_dismissed);
    let mut perm_state = use_signal(os_notify::permission_state);
    let mut onchain_verify_refresh = use_signal(|| 0u64);

    let load_generation = use_stale_guard();
    let feed_reset_generation = use_stale_guard();

    // When on-chain NIP-BC zap verification is opted-in, asynchronously verify
    // uncached `kind:8333` notifications via Esplora and trigger a memo refresh.
    use_effect(move || {
        let enabled = SETTINGS.read().payments.enable_onchain_zap_verification;
        if !enabled {
            return;
        }
        let pending: Vec<NostrEvent> = notifications
            .read()
            .iter()
            .filter_map(|n| match n {
                NotificationType::OnchainZap(ev)
                    if crate::services::aggregation::OnchainZapVerifier::peek_verified(ev)
                        .is_none() =>
                {
                    Some(ev.clone())
                }
                _ => None,
            })
            .collect();
        if pending.is_empty() {
            return;
        }
        let session_gen = auth_store::session_generation();
        spawn(async move {
            let verified =
                crate::services::aggregation::OnchainZapVerifier::verify_events_batch(&pending)
                    .await;
            if !verified.is_empty() && auth_store::session_current(session_gen) {
                onchain_verify_refresh.with_mut(|n| *n = n.wrapping_add(1));
            }
        });
    });

    // Re-attach infinite scroll sentinel whenever filter/scope/unread mode changes.
    use_effect(move || {
        let _ = *active_filter.read();
        let _ = *audience.read();
        let _ = *unread_only.read();
        feed_reset_generation.bump();
    });

    // Re-classify cached notifications when Mode-2 Scruple tip verification finishes
    // so verified `kind:9322` tips that initially returned `None` appear immediately (`P0-8`).
    #[cfg(feature = "scruple")]
    use_effect(move || {
        let ver = *crate::stores::scruple::VERIFIED_TIP_COMMITMENTS_VERSION.read();
        if ver == 0 {
            return;
        }
        let session_gen = auth_store::session_generation();
        let expected_pk = auth_store::get_pubkey();
        spawn(async move {
            let refreshed = load_cached_notifications().await;
            if refreshed.is_empty()
                || !auth_store::session_current(session_gen)
                || auth_store::get_pubkey() != expected_pk
            {
                return;
            }
            notifications.with_mut(|current| {
                let mut existing: HashSet<nostr::event::EventId> =
                    current.iter().map(get_event_id).collect();
                let prev_len = current.len();
                current.extend(
                    refreshed
                        .into_iter()
                        .filter(|n| existing.insert(get_event_id(n))),
                );
                if current.len() != prev_len {
                    current.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                }
            });
        });
    });

    // Mark notifications as read on leave (only if the active account still
    // matches the account whose notifications were loaded — `D9`).
    use_drop(move || {
        let active_pk = auth_store::get_pubkey();
        if !*visit_marked_read.peek()
            && auth_store::is_authenticated()
            && active_pk.is_some()
            && active_pk == *loaded_pubkey.peek()
        {
            let now = crate::platform::timestamp::now_secs() as i64;
            notif_store::set_checked_at(now);
        }
    });

    let mut active_task: Signal<Option<dioxus::core::Task>> = use_signal(|| None);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    // Capture visit read watermark once per account session, resetting route-local
    // notification state whenever the active pubkey changes (`D9`).
    use_effect(move || {
        let auth_state = auth_store::AUTH_STATE.read();
        let is_auth = auth_state.is_authenticated;
        let current_pk = auth_state.pubkey.clone();
        drop(auth_state);
        if *loaded_pubkey.peek() != current_pk {
            if let Some(task) = active_task.write().take() {
                task.cancel();
            }
            load_generation.bump();
            notifications.set(Vec::new());
            pending_live.set(Vec::new());
            oldest_timestamp.set(None);
            has_more.set(true);
            visit_started.set(false);
            visit_marked_read.set(false);
            revealed_outside_ids.write().clear();
            loaded_pubkey.set(current_pk);
        }
        if is_auth && !*visit_started.peek() {
            notif_store::begin_notifications_visit();
            visit_started.set(true);
        }
    });

    // Initial SWR load: frame-0 local SDK DB hydration followed by relay stream reconciliation.
    use_effect(move || {
        if let Some(task) = active_task.write().take() {
            task.cancel();
        }

        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let auth_state = auth_store::AUTH_STATE.read();
        let is_authenticated = auth_state.is_authenticated;
        let login_method = auth_state.login_method.clone();
        drop(auth_state);

        if !client_initialized || !is_authenticated {
            return;
        }
        let requires_signer = !is_read_only_login(&login_method);
        if requires_signer && !has_signer {
            log::debug!("Waiting for signer restoration before loading notifications...");
            return;
        }
        if has_signer && !*crate::stores::relay::USER_RELAYS_APPLIED.read() {
            log::debug!("Waiting for user relays before loading notifications...");
            return;
        }

        load_generation.bump();
        let current_gen = load_generation.current();
        let session_gen = auth_store::session_generation();
        loading.set(true);
        error.set(None);
        load_more_error.set(false);
        crate::stores::notification_event_cache::clear_notification_event_cache();

        let task = spawn(async move {
            let initial_pubkey = auth_store::get_pubkey();
            if let Some(pk) = initial_pubkey
                .as_deref()
                .and_then(|hex| PublicKey::from_hex(hex).ok())
            {
                // Prime our own LNURL `nostrPubkey` early so verified `kind 9735` zap receipts
                // pass NIP-57 verification as soon as they render.
                spawn(async move {
                    crate::services::aggregation::prime_zap_recipient_pubkeys(&[pk]).await;
                });
                // Warm our own `kind:10058` BOLT12 offer list so valid `kind:9736` zaps
                // pass strict fail-closed offer binding without blocking first paint.
                crate::stores::bolt12_store::request_bolt12_offers_resolution(&pk.to_hex());
                #[cfg(feature = "bch")]
                crate::stores::bch::queue_bch_address_request(pk.to_hex());
            }

            // 1. Frame-0 local DB SWR hydration (instant paint before network stream)
            let cached = load_cached_notifications().await;
            if load_generation.current() != current_gen
                || !auth_store::session_current(session_gen)
            {
                return;
            }
            if !cached.is_empty() && notifications.peek().is_empty() {
                let to_prefetch = cached.clone();
                notifications.set(cached);
                spawn(async move {
                    join!(
                        prefetch_notification_authors(&to_prefetch),
                        prefetch_notification_posts(&to_prefetch),
                    );
                });
            }

            nostr_client::wait_for_user_relays(
                Duration::from_secs(5),
                "notifications_initial_load",
            )
            .await;

            if load_generation.current() != current_gen
                || !auth_store::session_current(session_gen)
            {
                return;
            }
            if auth_store::get_pubkey() != initial_pubkey {
                loading.set(false);
                return;
            }

            let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();
            let collector = DebouncedCollector::<NotificationType>::new(50);
            let result = stream_notifications(None, |notif| {
                if load_generation.current() != current_gen
                    || !auth_store::session_current(session_gen)
                {
                    return;
                }
                let event_id = get_event_id(&notif);
                if seen_ids.insert(event_id) {
                    collector.extend([notif], {
                        let mut notifications = notifications;
                        move |batch| {
                            if load_generation.current() != current_gen
                                || !auth_store::session_current(session_gen)
                            {
                                return;
                            }
                            notifications.with_mut(|current| {
                                let mut existing: HashSet<nostr::event::EventId> =
                                    current.iter().map(get_event_id).collect();
                                let prev_len = current.len();
                                current.extend(
                                    batch
                                        .into_iter()
                                        .filter(|n| existing.insert(get_event_id(n))),
                                );
                                if current.len() != prev_len {
                                    current.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                                }
                            });
                        }
                    });
                }
            })
            .await;

            if load_generation.current() != current_gen
                || !auth_store::session_current(session_gen)
            {
                return;
            }

            let tail = collector.drain();
            if !tail.is_empty() {
                notifications.with_mut(|current| {
                    let mut existing: HashSet<nostr::event::EventId> =
                        current.iter().map(get_event_id).collect();
                    let prev_len = current.len();
                    current.extend(tail.into_iter().filter(|n| existing.insert(get_event_id(n))));
                    if current.len() != prev_len {
                        current.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                    }
                });
            }

            match result {
                Ok(page) => {
                    if load_generation.current() != current_gen {
                        return;
                    }
                    oldest_timestamp.set(page.cursor());
                    has_more.set(page.has_more());
                    if page.classified_count > 0 {
                        let notifs = notifications.peek().clone();
                        spawn(async move {
                            join!(
                                prefetch_notification_authors(&notifs),
                                prefetch_notification_posts(&notifs),
                            );
                        });
                    }
                }
                Err(e) => {
                    log::error!("Failed to stream notifications: {:?}", e);
                    error.set(Some(e));
                    has_more.set(false);
                }
            }
            if load_generation.current() == current_gen {
                loading.set(false);
            }
        });
        active_task.set(Some(task));
    });

    // Live tail relay subscription buffering newly arriving items into `NewItemsNotice`.
    let live_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
    let live_ready = *nostr_client::CLIENT_INITIALIZED.read()
        && auth_store::AUTH_STATE.read().is_authenticated
        && (!*nostr_client::HAS_SIGNER.read()
            || *crate::stores::relay::USER_RELAYS_APPLIED.read());
    let live_since = use_pinned_since(live_pubkey.clone().unwrap_or_default());
    let live_filter = if live_ready {
        live_pubkey
            .as_deref()
            .and_then(|hex| PublicKey::parse(hex).ok())
            .map(|pk| {
                Filter::new()
                    .kinds(notif_store::notification_subscription_kinds())
                    .pubkey(pk)
                    .since(live_since)
            })
    } else {
        None
    };
    let live_my_pk = live_pubkey.unwrap_or_default();
    let live_session_gen = auth_store::session_generation();
    use_relay_subscription(live_filter, move |ev| {
        if !auth_store::session_current(live_session_gen)
            || live_my_pk.is_empty()
            || auth_store::get_pubkey().as_deref() != Some(live_my_pk.as_str())
        {
            return;
        }
        let Some(classified) = classify_notification(ev, &live_my_pk) else {
            return;
        };
        let id = get_event_id(&classified);
        let already_in_feed = notifications.peek().iter().any(|n| get_event_id(n) == id);
        if already_in_feed {
            return;
        }
        pending_live.with_mut(|buf| {
            if !buf.iter().any(|n| get_event_id(n) == id) {
                buf.push(classified);
            }
        });
    });

    // SWR Refresh: keeps painted rows visible while streaming new items in-place.
    let handle_refresh = move |_| {
        let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
        if !is_authenticated || *refreshing.read() {
            return;
        }
        if let Some(task) = active_task.write().take() {
            task.cancel();
        }
        load_generation.bump();
        let current_gen = load_generation.current();
        let session_gen = auth_store::session_generation();

        refreshing.set(true);
        error.set(None);
        load_more_error.set(false);
        pending_live.set(Vec::new());

        let task = spawn(async move {
            let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();
            let collector = DebouncedCollector::<NotificationType>::new(50);
            let result = stream_notifications(None, |notif| {
                if load_generation.current() != current_gen
                    || !auth_store::session_current(session_gen)
                {
                    return;
                }
                let event_id = get_event_id(&notif);
                if seen_ids.insert(event_id) {
                    collector.extend([notif], {
                        let mut notifications = notifications;
                        move |batch| {
                            if load_generation.current() != current_gen
                                || !auth_store::session_current(session_gen)
                            {
                                return;
                            }
                            notifications.with_mut(|current| {
                                let mut existing: HashSet<nostr::event::EventId> =
                                    current.iter().map(get_event_id).collect();
                                let prev_len = current.len();
                                current.extend(
                                    batch
                                        .into_iter()
                                        .filter(|n| existing.insert(get_event_id(n))),
                                );
                                if current.len() != prev_len {
                                    current.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                                }
                            });
                        }
                    });
                }
            })
            .await;

            if load_generation.current() != current_gen
                || !auth_store::session_current(session_gen)
            {
                return;
            }
            let tail = collector.drain();
            if !tail.is_empty() {
                notifications.with_mut(|current| {
                    let mut existing: HashSet<nostr::event::EventId> =
                        current.iter().map(get_event_id).collect();
                    let prev_len = current.len();
                    current.extend(tail.into_iter().filter(|n| existing.insert(get_event_id(n))));
                    if current.len() != prev_len {
                        current.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                    }
                });
            }

            match result {
                Ok(page) => {
                    if load_generation.current() != current_gen {
                        return;
                    }
                    if oldest_timestamp.peek().is_none() {
                        oldest_timestamp.set(page.cursor());
                    }
                    has_more.set(page.has_more());
                    if page.classified_count > 0 {
                        let notifs = notifications.peek().clone();
                        spawn(async move {
                            join!(
                                prefetch_notification_authors(&notifs),
                                prefetch_notification_posts(&notifs),
                            );
                        });
                    }
                }
                Err(e) => {
                    error.set(Some(e));
                }
            }
            if load_generation.current() == current_gen {
                refreshing.set(false);
            }
        });
        active_task.set(Some(task));
    };

    // Pagination with `LoadMoreNotice` recovery & sparse-page walking for filtered views.
    let mut load_more = move || {
        if *loading.peek() || *refreshing.peek() || !*has_more.peek() {
            return;
        }
        load_generation.bump();
        let current_gen = load_generation.current();
        let session_gen = auth_store::session_generation();
        let active_f = *active_filter.peek();
        loading.set(true);
        load_more_error.set(false);

        let task = spawn(async move {
            let mut cursor = *oldest_timestamp.peek();
            let mut total_matched_in_walk = 0usize;
            let mut all_new_notifs: Vec<NotificationType> = Vec::new();
            let mut walk_pages = 0usize;
            const MAX_SPARSE_WALK: usize = 3;

            loop {
                let existing_ids: HashSet<nostr::event::EventId> =
                    notifications.peek().iter().map(get_event_id).collect();
                let mut seen_ids = existing_ids.clone();
                let mut page_new: Vec<NotificationType> = Vec::new();

                let collector = DebouncedCollector::<NotificationType>::new(50);
                let result = stream_notifications(cursor, |notif| {
                    if load_generation.current() != current_gen
                        || !auth_store::session_current(session_gen)
                    {
                        return;
                    }
                    let event_id = get_event_id(&notif);
                    if seen_ids.insert(event_id) {
                        if active_f.matches(&notif) {
                            total_matched_in_walk += 1;
                        }
                        page_new.push(notif.clone());
                        collector.extend([notif], {
                            let mut notifications = notifications;
                            move |batch| {
                                if load_generation.current() != current_gen
                                    || !auth_store::session_current(session_gen)
                                {
                                    return;
                                }
                                notifications.with_mut(|current| {
                                    let mut existing: HashSet<nostr::event::EventId> =
                                        current.iter().map(get_event_id).collect();
                                    let prev_len = current.len();
                                    current.extend(
                                        batch
                                            .into_iter()
                                            .filter(|n| existing.insert(get_event_id(n))),
                                    );
                                    if current.len() != prev_len {
                                        current
                                            .sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                                    }
                                });
                            }
                        });
                    }
                })
                .await;

                if load_generation.current() != current_gen
                    || !auth_store::session_current(session_gen)
                {
                    return;
                }
                let tail = collector.drain();
                if !tail.is_empty() {
                    notifications.with_mut(|current| {
                        let mut existing: HashSet<nostr::event::EventId> =
                            current.iter().map(get_event_id).collect();
                        let prev_len = current.len();
                        current
                            .extend(tail.into_iter().filter(|n| existing.insert(get_event_id(n))));
                        if current.len() != prev_len {
                            current.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                        }
                    });
                }

                all_new_notifs.extend(page_new);

                match result {
                    Ok(page) => {
                        let next_cursor = page.cursor();
                        let made_progress = match (cursor, next_cursor) {
                            (Some(prev), Some(next)) => next < prev,
                            (None, Some(_)) => true,
                            _ => false,
                        };
                        oldest_timestamp.set(next_cursor);
                        let can_continue = page.has_more() && made_progress;
                        has_more.set(can_continue);
                        cursor = next_cursor;
                        walk_pages += 1;

                        if total_matched_in_walk > 0
                            || !can_continue
                            || walk_pages >= MAX_SPARSE_WALK
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        log::warn!("Notifications load_more failed: {:?}", e);
                        load_more_error.set(true);
                        break;
                    }
                }
            }

            if !all_new_notifs.is_empty() && load_generation.current() == current_gen {
                spawn(async move {
                    join!(
                        prefetch_notification_authors(&all_new_notifs),
                        prefetch_notification_posts(&all_new_notifs),
                    );
                });
            }
            if load_generation.current() == current_gen {
                loading.set(false);
            }
        });
        active_task.set(Some(task));
    };

    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, loading, feed_reset_generation);

    let auth = auth_store::AUTH_STATE.read();
    let tz_offset_secs = use_hook(notif_store::local_tz_offset_secs);

    // Core processing pipeline: mute/block -> audience -> spam -> unified grouping -> type slicing -> WoT collapse -> dividers.
    let processed_feed = use_memo(move || {
        let _lnurl_ver = *crate::services::payments::lnurl::LNURL_PUBKEY_VERSION.read();
        let _wot_ver = *wot_store::WOT_VERSION.read();
        let _onchain_tick = *onchain_verify_refresh.read();
        #[cfg(feature = "bch")]
        let _bch_ver = *crate::stores::bch::VERIFIED_BCH_TIPS_VERSION.read();
        let my_pk = auth_store::get_pubkey()
            .and_then(|hex| PublicKey::from_hex(&hex).ok());
        // Tracked per-key read of our own `kind:10058` BOLT12 offers so `processed_feed`
        // reactively promotes verified `kind:9736` zaps as soon as offers arrive.
        let my_bolt12_offers = my_pk.as_ref().and_then(|pk| {
            crate::stores::bolt12_store::get_cached_bolt12_offers_tracked(&pk.to_hex())
        });
        let settings_snap = SETTINGS.read();
        let notif_prefs = settings_snap.notifications.clone();
        let anti_spam_global = settings_snap.anti_spam_enabled;
        let onchain_verify_enabled = settings_snap.payments.enable_onchain_zap_verification;
        drop(settings_snap);

        let blocked = cached_blocked_users.read();
        let muted_p = cached_muted_posts.read();
        let muted_w = cached_muted_words.read();

        let filter = *active_filter.read();
        let scope = *audience.read();
        let only_unread = *unread_only.read();
        let prev_checked = notif_store::get_previous_checked_at();
        let revealed = revealed_outside_ids.read();
        let wot_active = wot_store::is_wot_active();
        let spam_enabled = notif_prefs.filter_untrusted_spam && anti_spam_global;

        let raw = notifications.read();

        // Track specialty pill availability across all non-muted notifications.
        let mut has_events = false;
        let mut has_badges = false;
        let mut has_attestations = false;
        let mut has_wiki_hl = false;

        let mut clean_items: Vec<NotificationType> = Vec::with_capacity(raw.len());
        let mut spam_items: Vec<NotificationType> = Vec::new();
        let mut spam_window = DuplicateSpamWindow::default();
        let mut seen_bolt12_payment_hashes: HashSet<String> = HashSet::new();
        let mut seen_onchain_txids: HashSet<String> = HashSet::new();
        #[cfg(feature = "bch")]
        let mut seen_bch_tip_outpoints: HashSet<(String, u32)> = HashSet::new();

        // Pre-pass: record canonical kind:9323 txids ONLY for verified, non-muted receipts so a
        // spoofed or muted kind:9323 referencing a real legacy kind:9735 #bch-tip txid cannot
        // suppress the legitimate tip notification.
        #[cfg(feature = "bch")]
        let canonical_9323_txids: HashSet<String> = raw
            .iter()
            .filter_map(|n| match n {
                NotificationType::BchTip(ev)
                    if ev.kind == Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP) =>
                {
                    if is_notification_muted(
                        n,
                        blocked.as_deref(),
                        muted_p.as_deref(),
                        muted_w.as_deref(),
                    ) {
                        return None;
                    }
                    let pk_hex = my_pk.as_ref()?.to_hex();
                    let parsed = nostrblue_protocol::bch_tips::parse_bch_tip_event(ev).ok()?;
                    let txid_lower = parsed.txid.to_ascii_lowercase();
                    let rec = crate::stores::bch::get_verified_bch_tip(
                        &txid_lower,
                        &pk_hex,
                        parsed.target_event_id.as_deref(),
                    )?;
                    (rec.paid_sats >= nostrblue_protocol::bch_tips::BCH_DUST_FLOOR_SATS)
                        .then_some(txid_lower)
                }
                _ => None,
            })
            .collect();

        for notif in raw.iter() {
            // Fail closed on unverified/forged `kind 9735` zap receipts across single cards,
            // grouped cards, and activity summaries (reactively updates on `LNURL_PUBKEY_VERSION`).
            if let NotificationType::Zap(ev) = notif {
                let verified = my_pk.as_ref().is_some_and(|pk| {
                    crate::services::aggregation::verified_zap_for_profile(ev, pk).is_some()
                });
                if !verified {
                    continue;
                }
            }
            // Fail closed on unverified/forged NIP-B1 `kind:9736` BOLT12 zaps,
            // strictly bind `verified.offer` against our published `kind:10058` list,
            // and deduplicate strictly by `payment_hash_hex`.
            if let NotificationType::Bolt12Zap(ev) = notif {
                let Some(ref pk) = my_pk else {
                    continue;
                };
                let pk_hex = pk.to_hex();
                let Ok(verified) = nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(ev) else {
                    continue;
                };
                if !verified.offer_crypto_bound
                    || !verified.recipient_pubkey.eq_ignore_ascii_case(&pk_hex)
                {
                    continue;
                }
                let offer_bound = my_bolt12_offers.as_ref().is_some_and(|offers| {
                    offers
                        .iter()
                        .any(|o| o.eq_ignore_ascii_case(&verified.offer))
                });
                if !offer_bound {
                    if crate::stores::bolt12_store::fresh_cached_bolt12_offers(&pk_hex).is_none() {
                        crate::stores::bolt12_store::request_bolt12_offers_resolution(&pk_hex);
                    }
                    continue;
                }
                if !seen_bolt12_payment_hashes.insert(verified.payment_hash_hex.to_ascii_lowercase())
                {
                    continue;
                }
            }
            // Fail closed on unverified/unconfirmed NIP-BC `kind:8333` on-chain BTC zaps
            // (strictly gated on opt-in Esplora verification) and deduplicate by `txid`.
            if let NotificationType::OnchainZap(ev) = notif {
                if !onchain_verify_enabled {
                    continue;
                }
                let Some(ref pk) = my_pk else {
                    continue;
                };
                let Some(verified) =
                    crate::services::aggregation::OnchainZapVerifier::peek_verified(ev)
                else {
                    continue;
                };
                if !verified.status.is_confirmed()
                    || !verified.recipient_pubkey.eq_ignore_ascii_case(&pk.to_hex())
                {
                    continue;
                }
                if !seen_onchain_txids.insert(verified.txid.to_ascii_lowercase()) {
                    continue;
                }
            }
            // Fail closed on unverified/forged BCH tips (reactively updates on `VERIFIED_BCH_TIPS_VERSION`)
            // and deduplicate dual-published `kind:9323` + legacy `kind:9735` `#bch-tip` by `(txid, vout)`.
            #[cfg(feature = "bch")]
            if let NotificationType::BchTip(ev) = notif {
                let Some(ref pk) = my_pk else {
                    continue;
                };
                let pk_hex = pk.to_hex();
                let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(ev) else {
                    continue;
                };
                let txid_lower = parsed.txid.to_ascii_lowercase();
                if ev.kind == Kind::ZapReceipt && canonical_9323_txids.contains(&txid_lower) {
                    continue;
                }
                let Some(rec) = crate::stores::bch::get_verified_bch_tip(
                    &txid_lower,
                    &pk_hex,
                    parsed.target_event_id.as_deref(),
                ) else {
                    continue;
                };
                if rec.paid_sats < nostrblue_protocol::bch_tips::BCH_DUST_FLOOR_SATS {
                    continue;
                }
                if !seen_bch_tip_outpoints.insert((txid_lower, rec.vout)) {
                    continue;
                }
            }
            if is_notification_muted(
                notif,
                blocked.as_deref(),
                muted_p.as_deref(),
                muted_w.as_deref(),
            ) {
                continue;
            }
            match notif {
                NotificationType::EventInvite(_)
                | NotificationType::EventRsvp(_)
                | NotificationType::EventUpdate(_) => has_events = true,
                NotificationType::BadgeAward(_) => has_badges = true,
                NotificationType::AttestationRequest(_) => has_attestations = true,
                NotificationType::Highlight(_) | NotificationType::WikiMergeRequest(_) => {
                    has_wiki_hl = true
                }
                _ => {}
            }

            // Respect optional "Hide reactions in All feed" preference (still reachable via Reactions pill).
            if !notif_prefs.show_reactions_in_feed
                && filter == NotificationFilter::All
                && matches!(notif, NotificationType::Reaction(_))
            {
                continue;
            }

            let actor = extract_actor_pubkey(notif);
            let is_zap = is_zap_notification(notif);
            let is_following = actor
                .as_deref()
                .is_some_and(nostr_client::is_following_cached);
            let is_wot_trusted = is_following
                || actor
                    .as_deref()
                    .is_some_and(wot_store::is_known_or_trusted);

            // Audience gate (zaps remain visible if `alert_zap_exempt` and anonymous/private).
            let passes_scope = match scope {
                NotificationAudience::Everyone => true,
                NotificationAudience::Following => {
                    is_following || (is_zap && notif_prefs.alert_zap_exempt && actor.is_none())
                }
                NotificationAudience::Wot => {
                    if !wot_active {
                        true
                    } else {
                        is_wot_trusted
                            || (is_zap && notif_prefs.alert_zap_exempt && actor.is_none())
                    }
                }
            };
            if !passes_scope {
                continue;
            }

            // Anti-spam check for untrusted non-zap events.
            if spam_enabled && !is_wot_trusted && !is_zap {
                let verdict = classify_spam(get_event(notif), false, &mut spam_window);
                if verdict.is_spam() {
                    spam_items.push(notif.clone());
                    continue;
                }
            }

            clean_items.push(notif.clone());
        }

        // Compute activity summary over the audience-filtered clean notifications.
        let now_secs = crate::platform::timestamp::now_secs();
        let period = *summary_period.read();
        let (summary_stats, daily_buckets) = compute_activity_summary(
            &clean_items,
            my_pk.as_ref(),
            now_secs,
            tz_offset_secs,
            period,
        );

        let grouped = group_notifications(
            &clean_items,
            my_pk.as_ref(),
            tz_offset_secs,
            notif_prefs.group_activity_bursts,
        );
        let mut sliced = slice_display_items_by_filter(grouped, filter);

        let unread_in_view = if prev_checked > 0 {
            sliced
                .iter()
                .filter(|item| (item.latest_timestamp() as i64) > prev_checked)
                .count()
        } else {
            0
        };

        if only_unread && prev_checked > 0 {
            sliced.retain(|item| (item.latest_timestamp() as i64) > prev_checked);
        }

        // In unfiltered Everyone mode with active WoT, collapse consecutive
        // outside-network runs (preserving zaps & already-revealed IDs).
        let should_collapse_outside = scope == NotificationAudience::Everyone
            && wot_active
            && !only_unread;
        let vouched = HashSet::<String>::new();
        let segments = wot_store::group_outside_network_runs(
            sliced,
            should_collapse_outside,
            &revealed,
            &vouched,
            |item| item.key(),
            |item| item.primary_author_pubkey().unwrap_or_default(),
            |item| {
                if item.is_zap_item() {
                    Kind::ZapReceipt
                } else {
                    Kind::TextNote
                }
            },
            |author_pk| {
                !author_pk.is_empty()
                    && !nostr_client::is_following_cached(author_pk)
                    && !wot_store::is_known_or_trusted(author_pk)
            },
        );

        let today_day = local_epoch_day(now_secs, tz_offset_secs);
        let mut last_divider: Option<TimeDivider> = None;
        let mut rows: Vec<RenderedFeedRow> = Vec::with_capacity(segments.len());

        for seg in segments {
            match seg {
                wot_store::TrustGroupedSegment::Visible(item) => {
                    let is_unread = prev_checked > 0
                        && (item.latest_timestamp() as i64) > prev_checked;
                    let div = time_divider_for(
                        item.latest_timestamp(),
                        is_unread,
                        today_day,
                        tz_offset_secs,
                    );
                    let emit_div = if last_divider != Some(div) {
                        last_divider = Some(div);
                        Some(div)
                    } else {
                        None
                    };
                    rows.push(RenderedFeedRow::Item {
                        item,
                        is_unread,
                        divider: emit_div,
                    });
                }
                wot_store::TrustGroupedSegment::CollapsedOutside(items) => {
                    if let Some(first) = items.first() {
                        let key = format!("outside-run-{}", first.key());
                        rows.push(RenderedFeedRow::CollapsedOutside { key, items });
                    }
                }
            }
        }

        (
            Rc::new(rows),
            Rc::new(spam_items),
            summary_stats,
            daily_buckets,
            unread_in_view,
            (has_events, has_badges, has_attestations, has_wiki_hl),
        )
    });

    let (
        rows_rc,
        spam_rc,
        summary_stats,
        daily_buckets,
        unread_in_view,
        (has_events, has_badges, has_attestations, has_wiki_hl),
    ) = processed_feed.read().clone();

    let split_mode = SETTINGS.read().notifications.split_following_everyone;
    let wot_active = wot_store::is_wot_active();
    let pending_live_count = pending_live.read().len();
    let shell_unread = notif_store::get_unread_count().max(unread_in_view);
    let missing_read_relays = *crate::stores::relay::USER_RELAYS_APPLIED.read()
        && crate::stores::relay::nip65::get_read_relays().is_empty();
    let show_perm_banner = auth.is_authenticated
        && !*perm_banner_dismissed.read()
        && *perm_state.read() == NotificationPermissionState::Default;

    #[cfg(feature = "mostro")]
    let mostro_unread: usize = *nostrblue_core::lifecycle::MOSTRO_UNREAD_TOTAL.read();

    let notif_list_id = use_hook(|| format!("nb-notif-list-{}", uuid::Uuid::new_v4()));
    let notif_window = crate::hooks::use_windowed_list_scoped(
        rows_rc.len(),
        None,
        Some(notif_list_id.clone()),
        crate::hooks::WindowConfig::COMPACT,
    );

    let mut visible_filters = vec![
        NotificationFilter::All,
        NotificationFilter::Replies,
        NotificationFilter::Mentions,
        NotificationFilter::Reactions,
        NotificationFilter::Reposts,
        NotificationFilter::Zaps,
    ];
    let cur_filter = *active_filter.read();
    if has_events || cur_filter == NotificationFilter::Events {
        visible_filters.push(NotificationFilter::Events);
    }
    if has_badges || cur_filter == NotificationFilter::Badges {
        visible_filters.push(NotificationFilter::Badges);
    }
    if has_attestations || cur_filter == NotificationFilter::Attestations {
        visible_filters.push(NotificationFilter::Attestations);
    }
    if has_wiki_hl || cur_filter == NotificationFilter::WikiAndHighlights {
        visible_filters.push(NotificationFilter::WikiAndHighlights);
    }

    let is_initializing = !*nostr_client::CLIENT_INITIALIZED.read()
        || (*nostr_client::HAS_SIGNER.read()
            && !*crate::stores::relay::USER_RELAYS_APPLIED.read());
    let show_skeleton = auth.is_authenticated
        && !is_initializing
        && *loading.read()
        && notifications.read().is_empty();

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header + scope/filter/summary workbench
            div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/80 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        div { class: "w-7 h-7 rounded-lg bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                            BellIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight truncate",
                            "Notifications"
                        }
                        if auth.is_authenticated && shell_unread > 0 {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full text-[11px] font-semibold bg-blue-500/15 text-blue-600 dark:text-blue-400 tabular-nums shrink-0",
                                "{shell_unread} new"
                            }
                        }
                    }

                    if auth.is_authenticated {
                        div { class: "flex items-center gap-1 sm:gap-1.5 shrink-0",
                            // Compact 24h | 7d summary window switch
                            div { class: "hidden sm:inline-flex p-0.5 rounded-lg bg-muted/70 border border-border/60 text-[11px]",
                                for p in [SummaryPeriod::Last24h, SummaryPeriod::Last7d] {
                                    button {
                                        key: "{p.label()}",
                                        r#type: "button",
                                        class: if *summary_period.read() == p {
                                            "px-2 py-0.5 rounded-md bg-background text-foreground font-semibold shadow-2xs cursor-pointer"
                                        } else {
                                            "px-2 py-0.5 rounded-md text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| summary_period.set(p),
                                        "{p.label()}"
                                    }
                                }
                            }
                            if shell_unread > 0 {
                                button {
                                    r#type: "button",
                                    title: "Mark all notifications as read",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg text-xs font-medium text-blue-600 dark:text-blue-400 hover:bg-blue-500/10 transition cursor-pointer",
                                    onclick: move |_| {
                                        notif_store::mark_all_read_now();
                                        visit_marked_read.set(true);
                                    },
                                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { class: "hidden md:inline", "Mark read" }
                                }
                            }
                            button {
                                r#type: "button",
                                title: "Refresh notifications",
                                class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                onclick: handle_refresh,
                                disabled: *refreshing.read(),
                                RefreshIcon {
                                    class: if *refreshing.read() {
                                        "w-4 h-4 animate-spin".to_string()
                                    } else {
                                        "w-4 h-4".to_string()
                                    },
                                }
                            }
                            Link {
                                to: Route::SettingsNotifications {},
                                title: "Notification settings",
                                class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                SettingsIcon { class: "w-4 h-4".to_string() }
                            }
                            PublishQueueIndicator {}
                        }
                    }
                }

                if auth.is_authenticated {
                    // Scope row: Split Following | Everyone tabs (opt-in) OR Unified All | Following | WoT pills
                    div { class: "px-3 sm:px-4 pb-2 flex items-center justify-between gap-2 overflow-x-auto scrollbar-hide",
                        div { class: "flex items-center gap-1.5 shrink-0",
                            if split_mode {
                                {
                                    let is_following = *audience.read() == NotificationAudience::Following;
                                    let is_everyone = *audience.read() != NotificationAudience::Following;
                                    rsx! {
                                        div { class: "inline-flex items-center gap-1 border-b border-border/60",
                                            button {
                                                r#type: "button",
                                                class: if is_following {
                                                    "px-3 py-1 text-xs font-semibold text-foreground border-b-2 border-blue-500 cursor-pointer"
                                                } else {
                                                    "px-3 py-1 text-xs font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent cursor-pointer"
                                                },
                                                onclick: move |_| audience.set(NotificationAudience::Following),
                                                "Following"
                                            }
                                            button {
                                                r#type: "button",
                                                class: if is_everyone {
                                                    "px-3 py-1 text-xs font-semibold text-foreground border-b-2 border-blue-500 cursor-pointer"
                                                } else {
                                                    "px-3 py-1 text-xs font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent cursor-pointer"
                                                },
                                                onclick: move |_| audience.set(NotificationAudience::Everyone),
                                                "Everyone"
                                            }
                                        }
                                        if is_everyone {
                                            WotTogglePill {
                                                active: *audience.read() == NotificationAudience::Wot,
                                                compact: true,
                                                on_toggle: move |_| {
                                                    let cur = *audience.peek();
                                                    if cur == NotificationAudience::Wot {
                                                        audience.set(NotificationAudience::Everyone);
                                                    } else {
                                                        audience.set(NotificationAudience::Wot);
                                                    }
                                                },
                                            }
                                        }
                                    }
                                }
                            } else {
                                {
                                    let cur_aud = *audience.read();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: if cur_aud == NotificationAudience::Everyone {
                                                "px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent transition cursor-pointer"
                                            },
                                            onclick: move |_| audience.set(NotificationAudience::Everyone),
                                            "All"
                                        }
                                        button {
                                            r#type: "button",
                                            class: if cur_aud == NotificationAudience::Following {
                                                "px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent transition cursor-pointer"
                                            },
                                            onclick: move |_| audience.set(NotificationAudience::Following),
                                            "Following"
                                        }
                                        WotTogglePill {
                                            active: cur_aud == NotificationAudience::Wot,
                                            compact: true,
                                            on_toggle: move |_| {
                                                let cur = *audience.peek();
                                                if cur == NotificationAudience::Wot {
                                                    audience.set(NotificationAudience::Everyone);
                                                } else {
                                                    audience.set(NotificationAudience::Wot);
                                                }
                                            },
                                        }
                                    }
                                }
                            }

                            button {
                                r#type: "button",
                                aria_pressed: *unread_only.read(),
                                class: if *unread_only.read() {
                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    let cur = *unread_only.peek();
                                    unread_only.set(!cur);
                                },
                                FilterIcon { class: "w-3 h-3 shrink-0".to_string() }
                                "Unread"
                            }
                        }

                        // Subtle cross-vertical notification jumps
                        div { class: "flex items-center gap-1.5 shrink-0",
                            {
                                #[cfg(feature = "mostro")]
                                {
                                    if mostro_unread > 0 {
                                        rsx! {
                                            Link {
                                                to: Route::MostroNotifications {},
                                                class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30 hover:bg-amber-500/20 transition",
                                                "P2P · {mostro_unread}"
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                                #[cfg(not(feature = "mostro"))]
                                {
                                    rsx! {}
                                }
                            }
                            {
                                #[cfg(feature = "code_hosting")]
                                {
                                    rsx! {
                                        Link {
                                            to: Route::CodeNotifications {},
                                            class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                            "Code"
                                        }
                                    }
                                }
                                #[cfg(not(feature = "code_hosting"))]
                                {
                                    rsx! {}
                                }
                            }
                        }
                    }

                    // Type filter pill rail
                    div { class: "px-3 sm:px-4 pb-2 overflow-x-auto scrollbar-hide",
                        div { class: "flex items-center gap-1.5 min-w-max",
                            for filter in visible_filters {
                                {
                                    let is_active = *active_filter.read() == filter;
                                    rsx! {
                                        button {
                                            key: "{filter.label()}",
                                            r#type: "button",
                                            class: if is_active {
                                                "px-3 py-1 rounded-lg text-xs font-semibold bg-foreground text-background transition cursor-pointer"
                                            } else {
                                                "px-3 py-1 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent/60 transition cursor-pointer"
                                            },
                                            onclick: move |_| active_filter.set(filter),
                                            "{filter.label()}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Interactive rolling activity summary strip + collapsible 7-day SVG chart
                    NotificationSummaryStrip {
                        summary: summary_stats,
                        buckets: daily_buckets,
                        period: *summary_period.read(),
                        active_filter: *active_filter.read(),
                        on_toggle_filter: move |target: NotificationFilter| {
                            let cur = *active_filter.peek();
                            if cur == target {
                                active_filter.set(NotificationFilter::All);
                            } else {
                                active_filter.set(target);
                            }
                        },
                    }
                }
            }

            if !auth.is_authenticated {
                div { class: "max-w-md mx-auto text-center py-16 px-6 space-y-3",
                    div { class: "w-14 h-14 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                        LockIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "text-lg font-semibold", "Sign in to view notifications" }
                    p { class: "text-sm text-muted-foreground",
                        "Connect your Nostr account to see replies, mentions, zaps, badges, and activity across your relays."
                    }
                }
            } else {
                // Proactive setup banners (missing NIP-65 read relays / OS permission prompt)
                if missing_read_relays {
                    div { class: "mx-3 sm:mx-4 mt-3 px-3.5 py-2.5 rounded-xl bg-amber-500/10 border border-amber-500/25 flex items-center justify-between gap-3 text-xs",
                        div { class: "flex items-center gap-2 min-w-0",
                            AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                            span { class: "text-foreground/90",
                                "No NIP-65 inbox (read) relays configured — some mentions or zaps may be missed."
                            }
                        }
                        Link {
                            to: Route::SettingsRelays {},
                            class: "px-2.5 py-1 rounded-lg bg-amber-500/20 hover:bg-amber-500/30 text-amber-800 dark:text-amber-200 font-semibold shrink-0 transition",
                            "Configure Relays"
                        }
                    }
                }

                if show_perm_banner {
                    div { class: "mx-3 sm:mx-4 mt-3 px-3.5 py-2.5 rounded-xl bg-blue-500/10 border border-blue-500/25 flex items-center justify-between gap-3 text-xs",
                        div { class: "flex items-center gap-2 min-w-0",
                            BellIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                            span { class: "text-foreground/90",
                                "Turn on device alerts to get notified about replies, zaps, and DMs while away."
                            }
                        }
                        div { class: "flex items-center gap-1.5 shrink-0",
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1 rounded-lg bg-blue-500 hover:bg-blue-600 text-white font-semibold transition cursor-pointer",
                                onclick: move |_| {
                                    os_notify::request_permission();
                                    settings_store::set_device_os_alerts_enabled(true);
                                    perm_state.set(os_notify::permission_state());
                                    perm_banner_dismissed.set(true);
                                },
                                "Enable"
                            }
                            button {
                                r#type: "button",
                                title: "Dismiss",
                                class: "p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    settings_store::dismiss_notif_perm_banner();
                                    perm_banner_dismissed.set(true);
                                },
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }

                // Live incoming notifications banner (never jumps scroll position)
                if pending_live_count > 0 {
                    NewItemsNotice {
                        count: pending_live_count,
                        singular: "notification",
                        plural: "notifications",
                        on_show: move |_| {
                            let incoming = pending_live.write().drain(..).collect::<Vec<_>>();
                            if incoming.is_empty() {
                                return;
                            }
                            let for_prefetch = incoming.clone();
                            notifications.with_mut(|current| {
                                let mut existing: HashSet<nostr::event::EventId> =
                                    current.iter().map(get_event_id).collect();
                                current.extend(
                                    incoming
                                        .into_iter()
                                        .filter(|n| existing.insert(get_event_id(n))),
                                );
                                current.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                            });
                            spawn(async move {
                                join!(
                                    prefetch_notification_authors(&for_prefetch),
                                    prefetch_notification_posts(&for_prefetch),
                                );
                            });
                        },
                    }
                }

                if let Some(err) = error.read().as_ref() {
                    div { class: "px-3 sm:px-4 pt-3",
                        div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-sm flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{err}" }
                        }
                    }
                }

                if is_initializing {
                    ClientInitializing {}
                } else if show_skeleton {
                    div { class: "divide-y divide-border/70",
                        for i in 0..6 {
                            NotificationCardSkeleton { key: "skel-{i}" }
                        }
                    }
                } else {
                    if rows_rc.is_empty() {
                        div { class: "max-w-md mx-auto text-center py-16 px-6 space-y-3",
                            div { class: "w-12 h-12 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                                BellIcon { class: "w-6 h-6".to_string() }
                            }
                            h3 { class: "text-base font-semibold",
                                if *unread_only.read() {
                                    "You're all caught up"
                                } else if *active_filter.read() == NotificationFilter::All {
                                    "No notifications yet"
                                } else {
                                    "No {active_filter.read().label().to_lowercase()} found"
                                }
                            }
                            p { class: "text-sm text-muted-foreground",
                                if *unread_only.read() {
                                    "No unread notifications match your current filters."
                                } else if *audience.read() == NotificationAudience::Wot && !wot_active {
                                    "Follow accounts or configure NIP-85 providers in Trust settings to activate Web of Trust filtering."
                                } else if *audience.read() != NotificationAudience::Everyone {
                                    "Try switching back to All to see activity from outside this audience."
                                } else {
                                    "Replies, mentions, reposts, zaps, badges, and calendar activity will appear here."
                                }
                            }
                            if *unread_only.read()
                                || *active_filter.read() != NotificationFilter::All
                                || *audience.read() != NotificationAudience::Everyone
                            {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center px-3 py-1.5 rounded-lg text-xs font-medium bg-muted hover:bg-accent text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        active_filter.set(NotificationFilter::All);
                                        audience.set(NotificationAudience::Everyone);
                                        unread_only.set(false);
                                    },
                                    "Reset filters"
                                }
                            }
                        }
                    } else {
                        div { id: "{notif_list_id}", class: "divide-y divide-border/70",
                            if notif_window.top_spacer_px > 0.0 {
                                div {
                                    aria_hidden: "true",
                                    style: "height: {notif_window.top_spacer_px:.0}px;",
                                }
                            }
                            for (offset, row) in rows_rc[notif_window.range()].iter().enumerate() {
                                {
                                    let idx = notif_window.start + offset;
                                    match row {
                                        RenderedFeedRow::Item { item, is_unread, divider } => {
                                            rsx! {
                                                div {
                                                    key: "{item.key()}",
                                                    class: "nb-virtual-item",
                                                    "data-virtual-index": "{idx}",
                                                    if let Some(div_label) = divider {
                                                        div { class: "px-4 py-1.5 bg-muted/40 border-b border-border/50 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                                            "{div_label.label()}"
                                                        }
                                                    }
                                                    CardErrorBoundary {
                                                        {
                                                            render_notification_item(
                                                                item,
                                                                *is_unread,
                                                                cached_muted_posts.read().clone(),
                                                                cached_blocked_users.read().clone(),
                                                                cached_muted_words.read().clone(),
                                                            )
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        RenderedFeedRow::CollapsedOutside { key, items } => {
                                            let count = items.len();
                                            let keys_to_reveal: Vec<String> =
                                                items.iter().map(NotificationDisplayItem::key).collect();
                                            let noun = if count == 1 {
                                                "notification"
                                            } else {
                                                "notifications"
                                            };
                                            rsx! {
                                                div {
                                                    key: "{key}",
                                                    class: "nb-virtual-item px-4 py-2.5 bg-muted/25",
                                                    "data-virtual-index": "{idx}",
                                                    button {
                                                        r#type: "button",
                                                        class: "w-full flex items-center justify-between gap-2 px-3 py-2 rounded-xl border border-border/60 bg-background/80 hover:bg-accent/60 text-xs text-muted-foreground hover:text-foreground transition cursor-pointer",
                                                        onclick: move |_| {
                                                            revealed_outside_ids.with_mut(|set| {
                                                                for k in &keys_to_reveal {
                                                                    set.insert(k.clone());
                                                                }
                                                            });
                                                        },
                                                        span { class: "inline-flex items-center gap-1.5",
                                                            ShieldIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                                                            "Show {count} {noun} from outside your network"
                                                        }
                                                        ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if notif_window.bottom_spacer_px > 0.0 {
                                div {
                                    aria_hidden: "true",
                                    style: "height: {notif_window.bottom_spacer_px:.0}px;",
                                }
                            }
                        }
                    }

                    // Collapsible anti-spam disclosure drawer (never silently drops events)
                    if !spam_rc.is_empty() {
                        div { class: "border-t border-border/70 px-4 py-3 bg-muted/20",
                            button {
                                r#type: "button",
                                aria_expanded: *show_spam_drawer.read(),
                                class: "w-full flex items-center justify-between gap-2 px-3 py-2 rounded-xl border border-border/60 bg-background hover:bg-accent/50 text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    let cur = *show_spam_drawer.peek();
                                    show_spam_drawer.set(!cur);
                                },
                                span { class: "inline-flex items-center gap-1.5",
                                    ShieldIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                    "Filtered / Potential Spam ({spam_rc.len()})"
                                }
                                if *show_spam_drawer.read() {
                                    ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                                } else {
                                    ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            if *show_spam_drawer.read() {
                                div { class: "mt-2 divide-y divide-border/60 rounded-xl border border-border/60 bg-background overflow-hidden",
                                    for spam_notif in spam_rc.iter() {
                                        {
                                            let item = NotificationDisplayItem::Single(spam_notif.clone());
                                            rsx! {
                                                CardErrorBoundary {
                                                    key: "spam-{item.key()}",
                                                    {
                                                        render_notification_item(
                                                            &item,
                                                            false,
                                                            cached_muted_posts.read().clone(),
                                                            cached_blocked_users.read().clone(),
                                                            cached_muted_words.read().clone(),
                                                        )
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Pagination error recovery or sentinel
                    if *load_more_error.read() {
                        div { class: "py-4 px-4",
                            LoadMoreNotice {
                                on_retry: move |_| {
                                    load_more_error.set(false);
                                    load_more();
                                },
                            }
                        }
                    } else if *has_more.read() {
                        div {
                            id: "{sentinel_id}",
                            class: "py-6 flex justify-center",
                            if *loading.read() {
                                RefreshIcon { class: "w-5 h-5 text-muted-foreground animate-spin".to_string() }
                            }
                        }
                    } else if !rows_rc.is_empty() {
                        div { class: "py-8 text-center text-xs text-muted-foreground",
                            "You've reached the end"
                        }
                    }
                }
            }
        }
    }
}
