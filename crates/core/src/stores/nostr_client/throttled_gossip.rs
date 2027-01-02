//! Throttled wrapper over [`NostrGossip`] (`NostrGossipSqlite`).
//!
//! `nostr-sdk 0.45`'s `RelayInner::handle_event_msg` calls
//! `gossip.process(&event, Some(&self.url)).await` on *every* received event of
//! every kind — including duplicates that `database().check_id()` already
//! reported as `Saved`. Against `NostrGossipSqlite` on Web WASM (`relaxed-idb`
//! VFS on the single main thread), each call opens a synchronous SQLite write
//! transaction (`public_keys`, `update_hints`, `relays`, `relays_per_user`) and
//! commits an IndexedDB flush.
//!
//! [`ThrottledGossip`] preserves all authoritative relay list updates
//! (`Kind::RelayList` / NIP-65 and `Kind::InboxRelays` / NIP-17) and `p`-tag
//! relay hints immediately, while deduplicating repetitive `(pubkey, relay_url)`
//! `GossipFlags::RECEIVED` writes within a bounded session TTL LRU and
//! cooperatively yielding to the browser frame loop on `wasm32`.

use std::collections::HashSet;
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Mutex;

use lru::LruCache;
use nostr::event::{Event, Kind};
use nostr::key::PublicKey;
use nostr::types::RelayUrl;
use nostr_gossip::error::Error as GossipError;
use nostr_gossip::{
    BestRelaySelection, GossipAllowedRelays, GossipListKind, GossipPublicKeyStatus, NostrGossip,
    OutdatedPublicKey,
};

const RECEIVED_DEDUP_CAPACITY: usize = 4_096;
const RECEIVED_DEDUP_TTL_SECS: u64 = 300;

/// Deduplicating and WASM-frame-budget-aware wrapper around any [`NostrGossip`]
/// backend (primarily `NostrGossipSqlite`).
#[derive(Debug)]
pub struct ThrottledGossip<G> {
    inner: G,
    recent_received: Mutex<LruCache<(PublicKey, String), u64>>,
    ttl_secs: u64,
}

impl<G> ThrottledGossip<G> {
    pub fn new(inner: G) -> Self {
        Self::with_config(inner, RECEIVED_DEDUP_CAPACITY, RECEIVED_DEDUP_TTL_SECS)
    }

    pub fn with_config(inner: G, capacity: usize, ttl_secs: u64) -> Self {
        let cap = NonZeroUsize::new(capacity.max(1)).expect("capacity >= 1");
        Self {
            inner,
            recent_received: Mutex::new(LruCache::new(cap)),
            ttl_secs,
        }
    }

    /// Returns `true` when `event` contains at least one NIP-01 `p` tag carrying
    /// a plausible `ws://` / `wss://` relay hint (matching the only tag shape
    /// `nostr-gossip-sqlite`'s `update_hints` inspects).
    #[inline]
    fn has_p_tag_relay_hint(event: &Event) -> bool {
        event.tags.iter().any(|tag| {
            let slice = tag.as_slice();
            slice.first().map(String::as_str) == Some("p")
                && slice.get(2).is_some_and(|hint| {
                    let trimmed = hint.trim();
                    trimmed.starts_with("wss://") || trimmed.starts_with("ws://")
                })
        })
    }

    /// Returns `true` when `process()` should forward to the underlying SQLite
    /// gossip store; returns `false` when the `(pubkey, relay_url)` observation
    /// was already recorded within `ttl_secs` and the event carries no
    /// authoritative relay list or `p`-tag relay hint.
    fn should_forward_process(&self, event: &Event, relay_url: Option<&RelayUrl>, now: u64) -> bool {
        if matches!(event.kind, Kind::RelayList | Kind::InboxRelays) {
            return true;
        }
        if Self::has_p_tag_relay_hint(event) {
            return true;
        }
        let relay_key = relay_url
            .map(|u| u.as_str_without_trailing_slash().to_string())
            .unwrap_or_default();
        let key = (event.pubkey, relay_key);
        let mut cache = self
            .recent_received
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(&last_seen) = cache.get(&key)
            && now.saturating_sub(last_seen) < self.ttl_secs
        {
            return false;
        }
        cache.put(key, now);
        true
    }
}

impl<G: NostrGossip + 'static> NostrGossip for ThrottledGossip<G> {
    fn process<'a>(
        &'a self,
        event: &'a Event,
        relay_url: Option<&'a RelayUrl>,
    ) -> Pin<Box<dyn Future<Output = Result<(), GossipError>> + Send + 'a>> {
        Box::pin(async move {
            let now = crate::platform::timestamp::now_secs();
            if !self.should_forward_process(event, relay_url, now) {
                return Ok(());
            }
            crate::platform::timer::yield_frame_budget_send().await;
            self.inner.process(event, relay_url).await
        })
    }

    fn status<'a>(
        &'a self,
        public_key: &'a PublicKey,
        list: GossipListKind,
    ) -> Pin<Box<dyn Future<Output = Result<GossipPublicKeyStatus, GossipError>> + Send + 'a>> {
        self.inner.status(public_key, list)
    }

    fn update_fetch_attempt<'a>(
        &'a self,
        public_key: &'a PublicKey,
        list: GossipListKind,
    ) -> Pin<Box<dyn Future<Output = Result<(), GossipError>> + Send + 'a>> {
        self.inner.update_fetch_attempt(public_key, list)
    }

    fn outdated_public_keys(
        &self,
        list: GossipListKind,
        limit: NonZeroUsize,
    ) -> Pin<Box<dyn Future<Output = Result<std::collections::BTreeSet<OutdatedPublicKey>, GossipError>> + Send + '_>>
    {
        self.inner.outdated_public_keys(list, limit)
    }

    fn get_best_relays<'a>(
        &'a self,
        public_key: &'a PublicKey,
        selection: BestRelaySelection,
        allowed: GossipAllowedRelays,
    ) -> Pin<Box<dyn Future<Output = Result<HashSet<RelayUrl>, GossipError>> + Send + 'a>> {
        self.inner.get_best_relays(public_key, selection, allowed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Default)]
    struct CountingGossip {
        process_calls: AtomicUsize,
    }

    impl NostrGossip for CountingGossip {
        fn process<'a>(
            &'a self,
            _event: &'a Event,
            _relay_url: Option<&'a RelayUrl>,
        ) -> Pin<Box<dyn Future<Output = Result<(), GossipError>> + Send + 'a>> {
            self.process_calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }

        fn status<'a>(
            &'a self,
            _public_key: &'a PublicKey,
            _list: GossipListKind,
        ) -> Pin<Box<dyn Future<Output = Result<GossipPublicKeyStatus, GossipError>> + Send + 'a>>
        {
            Box::pin(async { Ok(GossipPublicKeyStatus::Missing) })
        }

        fn update_fetch_attempt<'a>(
            &'a self,
            _public_key: &'a PublicKey,
            _list: GossipListKind,
        ) -> Pin<Box<dyn Future<Output = Result<(), GossipError>> + Send + 'a>> {
            Box::pin(async { Ok(()) })
        }

        fn outdated_public_keys(
            &self,
            _list: GossipListKind,
            _limit: NonZeroUsize,
        ) -> Pin<
            Box<
                dyn Future<Output = Result<std::collections::BTreeSet<OutdatedPublicKey>, GossipError>>
                    + Send
                    + '_,
            >,
        > {
            Box::pin(async { Ok(std::collections::BTreeSet::new()) })
        }

        fn get_best_relays<'a>(
            &'a self,
            _public_key: &'a PublicKey,
            _selection: BestRelaySelection,
            _allowed: GossipAllowedRelays,
        ) -> Pin<Box<dyn Future<Output = Result<HashSet<RelayUrl>, GossipError>> + Send + 'a>>
        {
            Box::pin(async { Ok(HashSet::new()) })
        }
    }

    #[test]
    fn deduplicates_repeated_received_events_per_author_and_relay() {
        let gossip = ThrottledGossip::with_config(CountingGossip::default(), 64, 300);
        let keys = Keys::generate();
        let relay_a = RelayUrl::parse("wss://relay-a.example").unwrap();
        let relay_b = RelayUrl::parse("wss://relay-b.example").unwrap();

        let note1 = EventBuilder::new(Kind::TextNote, "hello")
            .finalize(&keys)
            .unwrap();
        let note2 = EventBuilder::new(Kind::TextNote, "world")
            .finalize(&keys)
            .unwrap();

        // First observation on relay A forwards.
        futures::executor::block_on(gossip.process(&note1, Some(&relay_a))).unwrap();
        assert_eq!(gossip.inner.process_calls.load(Ordering::SeqCst), 1);

        // Second note (or duplicate) from same author on same relay within TTL is skipped.
        futures::executor::block_on(gossip.process(&note2, Some(&relay_a))).unwrap();
        assert_eq!(gossip.inner.process_calls.load(Ordering::SeqCst), 1);

        // Same author on a different relay still forwards.
        futures::executor::block_on(gossip.process(&note2, Some(&relay_b))).unwrap();
        assert_eq!(gossip.inner.process_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn relay_lists_and_p_tag_hints_always_forward() {
        let gossip = ThrottledGossip::with_config(CountingGossip::default(), 64, 300);
        let keys = Keys::generate();
        let mentioned = Keys::generate();
        let relay_a = RelayUrl::parse("wss://relay-a.example").unwrap();

        // Seed cache for (keys, relay_a).
        let plain = EventBuilder::new(Kind::TextNote, "plain")
            .finalize(&keys)
            .unwrap();
        futures::executor::block_on(gossip.process(&plain, Some(&relay_a))).unwrap();
        assert_eq!(gossip.inner.process_calls.load(Ordering::SeqCst), 1);

        // Authoritative NIP-65 & NIP-17 lists always bypass dedup.
        let nip65 = EventBuilder::new(Kind::RelayList, "")
            .finalize(&keys)
            .unwrap();
        let nip17 = EventBuilder::new(Kind::InboxRelays, "")
            .finalize(&keys)
            .unwrap();
        futures::executor::block_on(gossip.process(&nip65, Some(&relay_a))).unwrap();
        futures::executor::block_on(gossip.process(&nip17, Some(&relay_a))).unwrap();
        assert_eq!(gossip.inner.process_calls.load(Ordering::SeqCst), 3);

        // Regular event with a `p` tag relay hint also bypasses dedup.
        let with_hint = EventBuilder::new(Kind::TextNote, "mention")
            .tags(vec![
                Tag::parse(["p", &mentioned.public_key().to_hex(), "wss://hint.example"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        futures::executor::block_on(gossip.process(&with_hint, Some(&relay_a))).unwrap();
        assert_eq!(gossip.inner.process_calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn ttl_expiration_re_forwards_author_relay_pair() {
        let gossip = ThrottledGossip::with_config(CountingGossip::default(), 64, 60);
        let keys = Keys::generate();
        let relay = RelayUrl::parse("wss://relay.example").unwrap();
        let note = EventBuilder::new(Kind::TextNote, "hi")
            .finalize(&keys)
            .unwrap();

        assert!(gossip.should_forward_process(&note, Some(&relay), 1_000));
        assert!(!gossip.should_forward_process(&note, Some(&relay), 1_059));
        assert!(gossip.should_forward_process(&note, Some(&relay), 1_060));
    }
}
