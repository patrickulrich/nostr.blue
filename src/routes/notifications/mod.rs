mod cards;
mod grouping;
mod loader;

use crate::components::ClientInitializing;
use crate::error::NostrBlueError;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{use_infinite_scroll_with_generation, use_mute_block_cache};
use crate::stores::{auth_store, nostr_client, notifications as notif_store};
use crate::utils::debounced_collector::DebouncedCollector;
use cards::render_notification_item;
use grouping::group_notifications;
use dioxus::prelude::*;
use futures::join;
use loader::{
    extract_zap_amount, get_event_id, get_timestamp, prefetch_notification_authors,
    prefetch_notification_posts, stream_notifications,
};
use nostr_sdk::prelude::{Event as NostrEvent, Timestamp};
use std::collections::HashSet;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum NotificationType {
    Mention(NostrEvent),
    Reply(NostrEvent),
    Reaction(NostrEvent),
    Repost(NostrEvent),
    Quote(NostrEvent),
    Zap(NostrEvent),
    AttestationRequest(NostrEvent),
}
#[derive(Clone, Copy, PartialEq)]
enum NotificationFilter {
    All,
    Replies,
    Mentions,
    Reactions,
    Reposts,
    Zaps,
    Attestations,
}
impl NotificationFilter {
    fn label(&self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Replies => "Replies",
            Self::Mentions => "Mentions",
            Self::Reactions => "Reactions",
            Self::Reposts => "Reposts",
            Self::Zaps => "Zaps",
            Self::Attestations => "Attestations",
        }
    }
    fn matches(&self, notification: &NotificationType) -> bool {
        match self {
            Self::All => true,
            Self::Replies => matches!(notification, NotificationType::Reply(_)),
            Self::Mentions => matches!(notification, NotificationType::Mention(_)),
            Self::Reactions => matches!(notification, NotificationType::Reaction(_)),
            Self::Reposts => matches!(
                notification,
                NotificationType::Repost(_) | NotificationType::Quote(_)
            ),
            Self::Zaps => matches!(notification, NotificationType::Zap(_)),
            Self::Attestations => matches!(notification, NotificationType::AttestationRequest(_)),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DailySummary {
    replies: usize,
    reactions: usize,
    reposts: usize,
    mentions: usize,
    zap_sats: u64,
}


#[component]
pub fn Notifications() -> Element {
    let mut notifications = use_signal(Vec::<NotificationType>::new);
    let mut loading = use_signal(|| true);
    let mut refreshing = use_signal(|| false);
    let mut error = use_signal(|| None::<NostrBlueError>);
    let mut active_filter = use_signal(|| NotificationFilter::All);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let load_generation = use_stale_guard();
    let feed_reset_generation = use_stale_guard();
    // Both a pull-to-refresh (clears the list) and switching `active_filter`
    // (can empty the filtered view) unmount the sentinel while `has_more`
    // stays true. Bump the generation so the observer re-attaches.
    use_effect(move || {
        let _ = *active_filter.read();
        feed_reset_generation.bump();
    });
    let mut active_task: Signal<Option<dioxus_core::Task>> = use_signal(|| None);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    use_effect(move || {
        // Cancel any previously spawned load task to prevent concurrent streams
        if let Some(task) = active_task.write().take() {
            task.cancel();
        }

        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let auth_state = auth_store::AUTH_STATE.read();
        let is_authenticated = auth_state.is_authenticated;
        let login_method = auth_state.login_method.clone();
        drop(auth_state); // Release lock before async operations

        // Wait for client initialization
        if !client_initialized {
            return;
        }

        // Notifications require authentication
        if !is_authenticated {
            return;
        }

        // For authenticated users with signing capability, wait for signer restoration
        // This prevents race condition where CLIENT_INITIALIZED is true but
        // restore_session_async() hasn't attached the signer yet
        // ReadOnly (npub) users don't need a signer and should bypass this guard
        let requires_signer = matches!(
            login_method,
            Some(auth_store::LoginMethod::BrowserExtension)
                | Some(auth_store::LoginMethod::PrivateKey)
                | Some(auth_store::LoginMethod::RemoteSigner)
        ) || {
            #[cfg(feature = "mobile_platform")]
            {
                matches!(login_method, Some(auth_store::LoginMethod::AndroidSigner))
            }
            #[cfg(not(feature = "mobile_platform"))]
            {
                false
            }
        };
        if requires_signer && !has_signer {
            log::debug!("Waiting for signer restoration before loading notifications...");
            return;
        }
        // Relay readiness gate (canonical pattern, ref routes/dms.rs):
        // notifications are pubkey-scoped, so streaming before
        // USER_RELAYS_APPLIED targets DEFAULT relays and misses events on the
        // user's NIP-65 read relays. The tracked read re-runs this effect
        // when the flag flips; the async 5s wait below stays as
        // defense-in-depth.
        if has_signer && !*crate::stores::relay::USER_RELAYS_APPLIED.read() {
            log::debug!("Waiting for user relays before loading notifications...");
            return;
        }

        // Increment generation for stale detection (matches polls/home.rs pattern)
        load_generation.bump();
        let current_gen = load_generation.current();

        let now = Timestamp::now().as_secs() as i64;
        notif_store::set_checked_at(now);
        loading.set(true);
        error.set(None);
        crate::stores::notification_event_cache::clear_notification_event_cache();

        log::debug!("Notifications effect spawning stream (gen={current_gen})");

        // Use streaming for progressive loading
        let task = spawn(async move {
            let initial_pubkey = auth_store::get_pubkey();

            // Wait for relays before fetching (NIP-46 timing)
            nostr_client::wait_for_user_relays(
                Duration::from_secs(5),
                "notifications_initial_load",
            )
            .await;

            // Stale check after relay wait
            if load_generation.current() != current_gen {
                log::debug!("Notification load stale after relay wait, aborting");
                return;
            }

            // Abort if user changed during relay wait
            if auth_store::get_pubkey() != initial_pubkey {
                log::debug!("Pubkey changed during relay wait, aborting notification load");
                loading.set(false);
                return;
            }

            let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();

            let collector = DebouncedCollector::<NotificationType>::new(50);
            let result = stream_notifications(None, |notif| {
                // Stale check in stream callback
                if load_generation.current() != current_gen {
                    return;
                }
                let event_id = get_event_id(&notif);

                // SDK pattern: insert() returns true if newly inserted (atomic check-and-insert)
                if seen_ids.insert(event_id) {
                    collector.extend([notif], {
                        let mut notifications = notifications;
                        move |batch| {
                            // Stale check in flush callback
                            if load_generation.current() != current_gen {
                                return;
                            }
                            let mut current = notifications.peek().clone();
                            // Defense-in-depth: dedup against existing items
                            let mut existing: HashSet<nostr::event::EventId> =
                                current.iter().map(get_event_id).collect();
                            current.extend(
                                batch
                                    .into_iter()
                                    .filter(|n| existing.insert(get_event_id(n))),
                            );
                            current.sort_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                            notifications.set(current);
                        }
                    });
                }
            })
            .await;

            // Stale check before tail flush
            if load_generation.current() != current_gen {
                return;
            }

            // Flush tail items buffered after the last debounce window.
            let tail = collector.drain();
            if !tail.is_empty() {
                notifications.with_mut(|current| {
                    let mut existing: HashSet<nostr::event::EventId> =
                        current.iter().map(get_event_id).collect();
                    let prev_len = current.len();
                    current.extend(tail.into_iter().filter(|n| existing.insert(get_event_id(n))));
                    if current.len() != prev_len {
                        current.sort_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                    }
                });
            }

            match result {
                Ok(page) => {
                    if load_generation.current() != current_gen {
                        return;
                    }
                    log::debug!(
                        "Notifications stream completed: {} raw / {} classified events (gen={current_gen})",
                        page.raw_count,
                        page.classified_count
                    );
                    // Advance the pager even when nothing classified: the
                    // relay pages still advanced past those events.
                    oldest_timestamp.set(page.cursor());
                    has_more.set(page.has_more());
                    if page.classified_count > 0 {
                        // Dioxus pattern: peek() in async, not read()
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
                    // SDK pattern: log error but continue gracefully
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
    let handle_refresh = move |_| {
        let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
        if !is_authenticated || *refreshing.read() {
            return;
        }
        // Cancel any active task and bump generation
        if let Some(task) = active_task.write().take() {
            task.cancel();
        }
        load_generation.bump();
        let current_gen = load_generation.current();

        refreshing.set(true);
        // Clear existing notifications for fresh load
        notifications.set(Vec::new());
        feed_reset_generation.bump();

        let task = spawn(async move {
            let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();

            let collector = DebouncedCollector::<NotificationType>::new(50);
            let result = stream_notifications(None, |notif| {
                if load_generation.current() != current_gen {
                    return;
                }
                let event_id = get_event_id(&notif);
                if seen_ids.insert(event_id) {
                    collector.extend([notif], {
                        let mut notifications = notifications;
                        move |batch| {
                            if load_generation.current() != current_gen {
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
                                    current.sort_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                                }
                            });
                        }
                    });
                }
            })
            .await;
            if load_generation.current() != current_gen {
                return;
            }
            // Flush tail items buffered after the last debounce window.
            let tail = collector.drain();
            if !tail.is_empty() {
                notifications.with_mut(|current| {
                    let mut existing: HashSet<nostr::event::EventId> =
                        current.iter().map(get_event_id).collect();
                    let prev_len = current.len();
                    current.extend(tail.into_iter().filter(|n| existing.insert(get_event_id(n))));
                    if current.len() != prev_len {
                        current.sort_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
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
                    error.set(Some(e));
                }
            }
            if load_generation.current() == current_gen {
                refreshing.set(false);
            }
        });
        active_task.set(Some(task));
    };
    let load_more = move || {
        if *loading.peek() || *refreshing.peek() || !*has_more.peek() {
            return;
        }
        // Bump generation to invalidate any concurrent loads
        load_generation.bump();
        let current_gen = load_generation.current();

        let until = *oldest_timestamp.read();
        loading.set(true);

        let task = spawn(async move {
            // Get existing IDs to avoid duplicates when loading more
            let existing_ids: HashSet<nostr::event::EventId> =
                notifications.peek().iter().map(get_event_id).collect();
            let mut seen_ids = existing_ids.clone();
            let initial_count = seen_ids.len();

            let collector = DebouncedCollector::<NotificationType>::new(50);
            let result = stream_notifications(until, |notif| {
                if load_generation.current() != current_gen {
                    return;
                }
                let event_id = get_event_id(&notif);
                if seen_ids.insert(event_id) {
                    collector.extend([notif], {
                        let mut notifications = notifications;
                        move |batch| {
                            if load_generation.current() != current_gen {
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
                                    current.sort_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                                }
                            });
                        }
                    });
                }
            })
            .await;
            if load_generation.current() != current_gen {
                return;
            }
            // Flush tail items buffered after the last debounce window.
            let tail = collector.drain();
            if !tail.is_empty() {
                notifications.with_mut(|current| {
                    let mut existing: HashSet<nostr::event::EventId> =
                        current.iter().map(get_event_id).collect();
                    let prev_len = current.len();
                    current.extend(tail.into_iter().filter(|n| existing.insert(get_event_id(n))));
                    if current.len() != prev_len {
                        current.sort_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
                    }
                });
            }

            match result {
                Ok(page) => {
                    if load_generation.current() != current_gen {
                        return;
                    }
                    let new_count = seen_ids.len() - initial_count;
                    // Advance the cursor whenever the relay pages had content,
                    // even if everything classified away or deduplicated —
                    // otherwise the next page would re-query the same band.
                    // Guard against no-progress pages (timestamp ties at the
                    // `until` boundary): `until` is inclusive, so a cursor
                    // that doesn't strictly decrease would loop forever.
                    let next_cursor = page.cursor();
                    let made_progress = match (until, next_cursor) {
                        (Some(prev), Some(next)) => next < prev,
                        (None, Some(_)) => true,
                        _ => false,
                    };
                    oldest_timestamp.set(next_cursor);
                    has_more.set(page.has_more() && made_progress);
                    if new_count > 0 {
                        let notifs = notifications.peek().clone();
                        let new_notifs: Vec<_> = notifs
                            .iter()
                            .filter(|n| !existing_ids.contains(&get_event_id(n)))
                            .cloned()
                            .collect::<Vec<_>>();
                        spawn(async move {
                            join!(
                                prefetch_notification_authors(&new_notifs),
                                prefetch_notification_posts(&new_notifs),
                            );
                        });
                    }
                }
                Err(_) => {
                    has_more.set(false);
                }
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
    let grouped_notifications = use_memo(move || {
        let _lnurl_ver = *crate::services::payments::lnurl::LNURL_PUBKEY_VERSION.read();
        let my_pk = auth_store::get_pubkey()
            .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok());
        let filter = *active_filter.read();
        let filtered: Vec<NotificationType> = notifications
            .read()
            .iter()
            .filter(|n| filter.matches(n))
            .cloned()
            .collect();
        group_notifications(&filtered, my_pk.as_ref())
    });
    let previous_checked_at = notif_store::get_previous_checked_at();
    let summary_memo = use_memo(move || {
        let _lnurl_ver = *crate::services::payments::lnurl::LNURL_PUBKEY_VERSION.read();
        let my_pk = auth_store::get_pubkey()
            .and_then(|hex| nostr::key::PublicKey::from_hex(&hex).ok());
        let all = notifications.read();
        let now_secs = crate::platform::timestamp::now_secs();
        let today_start = now_secs - (now_secs % 86400);
        let today: Vec<_> = all
            .iter()
            .filter(|n| get_timestamp(n) >= today_start)
            .collect();
        let replies = today
            .iter()
            .filter(|n| matches!(n, NotificationType::Reply(_)))
            .count();
        let reactions = today
            .iter()
            .filter(|n| matches!(n, NotificationType::Reaction(_)))
            .count();
        let reposts = today
            .iter()
            .filter(|n| {
                matches!(
                    n,
                    NotificationType::Repost(_) | NotificationType::Quote(_)
                )
            })
            .count();
        let mentions = today
            .iter()
            .filter(|n| matches!(n, NotificationType::Mention(_)))
            .count();
        let zap_sats: u64 = today
            .iter()
            .filter_map(|n| match n {
                NotificationType::Zap(e) => extract_zap_amount(e, my_pk.as_ref()),
                _ => None,
            })
            .sum();
        DailySummary {
            replies,
            reactions,
            reposts,
            mentions,
            zap_sats,
        }
    });
    let summary = *summary_memo.read();
    let grouped = grouped_notifications.read();
    let notif_list_id = use_hook(|| format!("nb-notif-list-{}", uuid::Uuid::new_v4()));
    let notif_window = crate::hooks::use_windowed_list_scoped(
        grouped.len(),
        None,
        Some(notif_list_id.clone()),
        crate::hooks::WindowConfig::COMPACT,
    );
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 flex items-center justify-between",
                    h2 { class: "text-xl font-bold", "🔔 Notifications" }
                    if auth.is_authenticated {
                        button {
                            class: "p-2 hover:bg-accent rounded-lg transition",
                            onclick: handle_refresh,
                            disabled: *refreshing.read(),
                            span { class: if *refreshing.read() { "inline-block animate-spin" } else { "" },
                                "🔄"
                            }
                        }
                    }
                }
                if auth.is_authenticated {
                    div { class: "px-4 pb-2 overflow-x-auto",
                        div { class: "flex gap-2 min-w-max",
                            for filter in [
                                NotificationFilter::All,
                                NotificationFilter::Replies,
                                NotificationFilter::Mentions,
                                NotificationFilter::Reactions,
                                NotificationFilter::Reposts,
                                NotificationFilter::Zaps,
                                NotificationFilter::Attestations,
                            ]
                            {
                                {
                                    let is_active = *active_filter.read() == filter;
                                    rsx! {
                                        button {
                                            key: "{filter.label()}",
                                            class: "px-4 py-2 text-sm rounded-lg transition relative",
                                            class: if is_active { "font-semibold" } else { "text-muted-foreground hover:bg-accent/50" },
                                            onclick: move |_| {
                                                active_filter.set(filter);
                                            },
                                            span { "{filter.label()}" }
                                            if is_active {
                                                div { class: "absolute bottom-0 left-0 right-0 h-0.5 bg-primary rounded-full" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    {
                        let has_any = summary.replies + summary.reactions + summary.reposts + summary.mentions + (summary.zap_sats as usize) > 0;
                        if has_any {
                            rsx! {
                                div { class: "px-4 py-2",
                                    div { class: "bg-muted rounded-lg p-3 flex items-center gap-3 text-sm overflow-x-auto",
                                        if summary.replies > 0 {
                                            button {
                                                class: "flex items-center gap-1 hover:bg-accent rounded px-2 py-1 transition whitespace-nowrap",
                                                onclick: move |_| active_filter.set(NotificationFilter::Replies),
                                                span { "💬 {summary.replies}" }
                                            }
                                        }
                                        if summary.reactions > 0 {
                                            button {
                                                class: "flex items-center gap-1 hover:bg-accent rounded px-2 py-1 transition whitespace-nowrap",
                                                onclick: move |_| active_filter.set(NotificationFilter::Reactions),
                                                span { "❤️ {summary.reactions}" }
                                            }
                                        }
                                        if summary.zap_sats > 0 {
                                            button {
                                                class: "flex items-center gap-1 hover:bg-accent rounded px-2 py-1 transition whitespace-nowrap",
                                                onclick: move |_| active_filter.set(NotificationFilter::Zaps),
                                                span { "⚡ {summary.zap_sats} sats" }
                                            }
                                        }
                                        if summary.reposts > 0 {
                                            button {
                                                class: "flex items-center gap-1 hover:bg-accent rounded px-2 py-1 transition whitespace-nowrap",
                                                onclick: move |_| active_filter.set(NotificationFilter::Reposts),
                                                span { "🔁 {summary.reposts}" }
                                            }
                                        }
                                        if summary.mentions > 0 {
                                            button {
                                                class: "flex items-center gap-1 hover:bg-accent rounded px-2 py-1 transition whitespace-nowrap",
                                                onclick: move |_| active_filter.set(NotificationFilter::Mentions),
                                                span { "@ {summary.mentions}" }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                }
            }
            if !auth.is_authenticated {
                div { class: "text-center py-12",
                    div { class: "text-6xl mb-4", "🔐" }
                    h3 { class: "text-xl font-semibold mb-2", "Sign in to view notifications" }
                    p { class: "text-muted-foreground",
                        "Connect your account to see mentions, replies, and reactions"
                    }
                }
            } else {
                if let Some(err) = error.read().as_ref() {
                    div { class: "p-4",
                        div { class: "p-4 bg-red-100 dark:bg-red-900 text-red-800 dark:text-red-200 rounded-lg",
                            "❌ {err}"
                        }
                    }
                }
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*nostr_client::HAS_SIGNER.read()
                        && !*crate::stores::relay::USER_RELAYS_APPLIED.read())
                    || (*loading.read() && notifications.read().is_empty())
                {
                    ClientInitializing {}
                }
                if !*loading.read() || !notifications.read().is_empty() {
                    if grouped.is_empty() {
                        div { class: "text-center py-12",
                            div { class: "text-6xl mb-4", "🔕" }
                            h3 { class: "text-xl font-semibold mb-2",
                                if *active_filter.read() == NotificationFilter::All {
                                    "No notifications yet"
                                } else {
                                    "No {active_filter.read().label().to_lowercase()}"
                                }
                            }
                            p { class: "text-muted-foreground",
                                if *active_filter.read() == NotificationFilter::All {
                                    "When someone mentions or replies to you, it'll show up here"
                                } else {
                                    "No {active_filter.read().label().to_lowercase()} found"
                                }
                            }
                        }
                    } else {
                        div { id: "{notif_list_id}", class: "divide-y divide-border",
                            if notif_window.top_spacer_px > 0.0 {
                                div {
                                    aria_hidden: "true",
                                    style: "height: {notif_window.top_spacer_px:.0}px;",
                                }
                            }
                            for (offset, item) in grouped[notif_window.range()].iter().enumerate() {
                                {
                                    let idx = notif_window.start + offset;
                                    let is_unread = previous_checked_at > 0
                                        && (item.latest_timestamp() as i64) > previous_checked_at;
                                    rsx! {
                                        div {
                                            key: "{item.key()}",
                                            class: "nb-virtual-item",
                                            "data-virtual-index": "{idx}",
                                            crate::components::CardErrorBoundary {
                                                {
                                                    render_notification_item(
                                                        item,
                                                        is_unread,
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
                            if notif_window.bottom_spacer_px > 0.0 {
                                div {
                                    aria_hidden: "true",
                                    style: "height: {notif_window.bottom_spacer_px:.0}px;",
                                }
                            }
                            if *has_more.read() {
                                div {
                                    id: "{sentinel_id}",
                                    class: "py-8 flex justify-center",
                                    if *loading.read() {
                                        div { class: "animate-spin text-2xl", "🔄" }
                                    }
                                }
                            } else if !grouped.is_empty() {
                                div { class: "py-8 text-center text-sm text-muted-foreground",
                                    "You've reached the end"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
