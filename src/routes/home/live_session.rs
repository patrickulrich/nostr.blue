use crate::services::aggregation::InteractionStreamHandle;
use crate::stores::{nostr_client, subscription_manager};
use dioxus::prelude::*;

/// The home route's live subscriptions, each through the signal that
/// holds it.
#[derive(Clone, Copy)]
pub(super) struct Live {
    /// REQ ids the route closes itself: the follows batches, and the relay
    /// feed's and the global feed's subscriptions.
    pub(super) ids: Signal<Vec<nostr::message::SubscriptionId>>,
    /// Dispatcher-backed subscriptions: relay feed + global. The follows
    /// path keeps raw batch sub ids in `ids` instead, because ONE listener
    /// watches N batch subs.
    pub(super) guards: Signal<Vec<subscription_manager::SpawnedSubscription>>,
    /// The interaction-count stream.
    pub(super) counts: Signal<Option<InteractionStreamHandle>>,
    /// The relay feed's subscription, and the GOSSIP-only relays the route
    /// added to the pool to reach it (only the URLs it inserted).
    pub(super) relay_feed_sub: Signal<Option<nostr::message::SubscriptionId>>,
    pub(super) relay_feed_relays: Signal<Vec<String>>,
}

/// What a teardown leaves running.
#[derive(Clone, Copy)]
pub(super) struct Keep {
    /// The interaction-count stream: the list on screen stays, and so do
    /// its counts.
    counts: bool,
    /// The GOSSIP-only relays the relay feed added. They stay only where
    /// the same feed's realtime session is rebuilt at once: removing them
    /// would race that rebuild's pool snapshot, and the relay feed would
    /// subscribe to relays about to leave.
    relay_feed_relays: bool,
}

impl Keep {
    /// A new epoch reloads the same feed: its counts are fetched again,
    /// and its realtime session is rebuilt for it.
    pub(super) const EPOCH: Keep = Keep {
        counts: false,
        relay_feed_relays: true,
    };
    /// A re-key for a new follow set.
    pub(super) const REKEY: Keep = Keep {
        counts: true,
        relay_feed_relays: true,
    };
    /// Another feed takes over, or the route goes away.
    pub(super) const NOTHING: Keep = Keep {
        counts: false,
        relay_feed_relays: false,
    };
}

impl Live {
    /// Take everything off the signals, except what `keep` leaves — so
    /// that nothing closes the same subscription twice, and a session
    /// rebuilt in the meantime starts from empty signals.
    pub(super) fn take(mut self, keep: Keep) -> TakenLive {
        // Closed with the ids: the relay feed's subscription is one of them.
        self.relay_feed_sub.set(None);
        TakenLive {
            guards: self.guards.write().drain(..).collect(),
            ids: std::mem::take(&mut *self.ids.write()),
            counts: if keep.counts {
                None
            } else {
                self.counts.write().take()
            },
            relay_feed_relays: if keep.relay_feed_relays {
                Vec::new()
            } else {
                std::mem::take(&mut *self.relay_feed_relays.write())
            },
        }
    }
}

/// What was live, taken off its signals.
pub(super) struct TakenLive {
    ids: Vec<nostr::message::SubscriptionId>,
    guards: Vec<subscription_manager::SpawnedSubscription>,
    /// The interaction-count stream, when this teardown ends it.
    counts: Option<InteractionStreamHandle>,
    /// The GOSSIP-only relays this teardown removes from the pool.
    relay_feed_relays: Vec<String>,
}

impl TakenLive {
    /// Close it all: the guards (dispatcher entry and REQ), the REQ ids,
    /// the relay feed's relays, the nostrdb subscription and the count
    /// stream. Run it where it can finish — a scope-bound `spawn` from an
    /// effect, `spawn_forever_catch_unwind` from `use_drop`.
    pub(super) async fn close(self, reason: &'static str) {
        for guard in self.guards {
            guard.shutdown().await;
        }
        if !self.relay_feed_relays.is_empty() {
            crate::stores::relay::room_relays::release_view_relays(&self.relay_feed_relays);
        }
        if let Some(client) = nostr_client::get_client() {
            if !self.ids.is_empty() {
                log::info!(
                    "Cleaning up {} real-time subscriptions due to {reason}",
                    self.ids.len()
                );
                subscription_manager::unsubscribe_all(&client, &self.ids).await;
            }
            if !self.relay_feed_relays.is_empty() {
                crate::stores::relay::room_relays::cleanup_room_relays(
                    &client,
                    &self.relay_feed_relays,
                )
                .await;
            }
        }
        #[cfg(feature = "native")]
        let _ = crate::stores::ndb::subscriptions::unsubscribe(
            crate::stores::ndb::subscriptions::SubKey::FollowingFeed,
        )
        .await;
        if let Some(handle) = self.counts {
            log::info!("Cleaning up interaction stream due to {reason}");
            handle.unsubscribe().await;
        }
    }
}
