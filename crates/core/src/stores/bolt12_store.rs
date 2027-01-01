//! NIP-B1 BOLT12 Offer List (`kind:10058`) cache, fetcher, and verified publisher.
//!
//! Caches recipient `kind:10058` offer lists in a bounded O(1) per-key
//! [`GlobalEntityStore`] (`BOLT12_OFFERS_CACHE`) with a 5-minute TTL, queries
//! local DB + `nostr_client::fetch`, and publishes user offer-list updates
//! losslessly through [`crate::stores::replaceable_publish`] so unknown tags
//! authored by other clients are never stripped.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use dioxus::prelude::*;
use futures::FutureExt;
use lru::LruCache;
use nostr::event::{Event, EventId, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_protocol::nips::bolt12;
use nostrblue_protocol::nips::nip_b1::{self, KIND_BOLT12_OFFER_LIST};

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::{self, FetchProfile};
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation};

/// Freshness window for cached recipient `kind:10058` BOLT12 offer lists (5 minutes).
const BOLT12_OFFERS_TTL_SECS: u64 = 300;
/// Retry cooldown after a transient relay failure fetching `kind:10058` (60 seconds).
const BOLT12_OFFERS_RETRY_SECS: u64 = 60;
/// Maximum time [`prime_recipient_bolt12_offers`] waits for concurrent `kind:10058` fetches.
const BOLT12_OFFERS_PRIME_BUDGET: Duration = Duration::from_secs(3);
/// Maximum number of recipient pubkeys retained in the LRU cache.
const BOLT12_OFFERS_CACHE_CAP: usize = 512;

/// Outcome of binding a verified BOLT12 zap's offer against a recipient's
/// published `kind:10058` offer list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bolt12OfferBinding {
    /// Recipient's cached `kind:10058` offer list explicitly includes this offer.
    Bound,
    /// Recipient's cached `kind:10058` offer list does NOT include this offer.
    Unbound,
    /// Recipient's `kind:10058` offer list is not yet cached (fail closed until resolved).
    Pending,
}

/// Cached `kind:10058` BOLT12 offers for a single recipient pubkey.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CachedBolt12Offers {
    /// Validated, deduplicated canonical lowercase mainnet `lno1…` offers.
    pub offers: Vec<String>,
    /// UNIX timestamp (seconds) when this cache entry was written.
    pub fetched_at: u64,
}

/// Bounded O(1) reactive cache of recipient `kind:10058` BOLT12 offer lists,
/// keyed by lowercase 64-char hex pubkey.
pub static BOLT12_OFFERS_CACHE: GlobalEntityStore<String, CachedBolt12Offers> =
    Global::new(|| EntityMap::new(BOLT12_OFFERS_CACHE_CAP));

/// Thread-safe mirror of [`BOLT12_OFFERS_CACHE`] so off-runtime tasks (e.g.,
/// background notification observers or aggregation streams) can still verify
/// `kind:10058` bindings without requiring an active Dioxus runtime.
static BOLT12_OFFERS_MIRROR: LazyLock<Mutex<LruCache<String, CachedBolt12Offers>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(BOLT12_OFFERS_CACHE_CAP).expect("non-zero cache capacity"),
        ))
    });

/// Bounded retry-throttle timestamps (UNIX seconds) for transient `kind:10058`
/// fetch failures so background resolution never stampedes relays.
static FAILED_OFFER_FETCHES: LazyLock<Mutex<LruCache<String, u64>>> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(BOLT12_OFFERS_CACHE_CAP).expect("non-zero cache capacity"),
    ))
});

/// Per-pubkey in-flight fetch dedup so concurrent mounts do not stampede relays.
static IN_FLIGHT_OFFER_FETCHES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct InFlightGuard {
    key: String,
}

impl InFlightGuard {
    fn acquire(key: &str) -> Option<Self> {
        let mut set = IN_FLIGHT_OFFER_FETCHES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !set.insert(key.to_string()) {
            return None;
        }
        Some(Self {
            key: key.to_string(),
        })
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT_OFFER_FETCHES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

fn normalize_pubkey_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    PublicKey::parse(trimmed).ok().map(|pk| pk.to_hex())
}

/// Validate and canonicalize a list of `lno1…` BOLT12 offers for Bitcoin mainnet,
/// deduplicating case-insensitively while preserving order.
pub fn validate_and_canonicalize_offers(offers: &[String]) -> Result<Vec<String>, String> {
    let mut seen = HashSet::new();
    let mut canonical = Vec::with_capacity(offers.len());
    for raw in offers {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("BOLT12 offer cannot be empty".to_string());
        }
        let canon = bolt12::canonicalize_mainnet_bolt12_offer(trimmed)
            .map_err(|e| format!("Invalid mainnet BOLT12 offer: {e}"))?;
        if seen.insert(canon.clone()) {
            canonical.push(canon);
        }
    }
    Ok(canonical)
}

/// Build the lossless `ListMutation` replacing only `"offer"` tags on `kind:10058`
/// while preserving all unknown tags and `content` verbatim.
fn build_offer_list_mutation(canonical_offers: &[String]) -> ListMutation {
    let mut mutation = ListMutation::remove_where(|tag| tag.kind() == "offer");
    for offer in canonical_offers {
        let tag = Tag::custom("offer", vec![offer.clone()]);
        let expected = tag.clone();
        mutation = mutation.and_add_tag_unless(tag, move |existing| existing == &expected);
    }
    mutation
}

fn peek_mirror_entry(pk_lower: &str) -> Option<CachedBolt12Offers> {
    BOLT12_OFFERS_MIRROR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(pk_lower)
        .cloned()
}

fn newer_entry(
    primary: Option<CachedBolt12Offers>,
    mirror: Option<CachedBolt12Offers>,
) -> Option<CachedBolt12Offers> {
    match (primary, mirror) {
        (Some(a), Some(b)) => Some(if b.fetched_at > a.fetched_at { b } else { a }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

/// Reactive O(1) lookup of cached `kind:10058` BOLT12 offers for `pubkey_hex`.
pub fn get_cached_bolt12_offers_tracked(pubkey_hex: &str) -> Option<Vec<String>> {
    let pk_lower = normalize_pubkey_hex(pubkey_hex)?;
    let tracked = if dioxus::core::Runtime::try_current().is_some() {
        BOLT12_OFFERS_CACHE
            .resolve()
            .get_tracked(pk_lower.as_str())
    } else {
        None
    };
    newer_entry(tracked, peek_mirror_entry(&pk_lower)).map(|entry| entry.offers)
}

/// Non-reactive lookup of cached `kind:10058` BOLT12 offers (regardless of TTL).
pub fn peek_cached_bolt12_offers(pubkey_hex: &str) -> Option<Vec<String>> {
    let pk_lower = normalize_pubkey_hex(pubkey_hex)?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        BOLT12_OFFERS_CACHE
            .resolve()
            .peek_entry(pk_lower.as_str())
    } else {
        None
    };
    newer_entry(cached, peek_mirror_entry(&pk_lower)).map(|entry| entry.offers)
}

/// Non-reactive lookup returning cached offers only when within the 5-minute TTL.
pub fn fresh_cached_bolt12_offers(pubkey_hex: &str) -> Option<Vec<String>> {
    let pk_lower = normalize_pubkey_hex(pubkey_hex)?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        BOLT12_OFFERS_CACHE
            .resolve()
            .peek_entry(pk_lower.as_str())
    } else {
        None
    };
    let entry = newer_entry(cached, peek_mirror_entry(&pk_lower))?;
    let age = crate::platform::timestamp::now_secs().saturating_sub(entry.fetched_at);
    (age < BOLT12_OFFERS_TTL_SECS).then_some(entry.offers)
}

/// Store (or optimistically update) cached `kind:10058` BOLT12 offers for `pubkey_hex`.
pub fn store_cached_bolt12_offers(pubkey_hex: &str, offers: Vec<String>) {
    let Some(pk_lower) = normalize_pubkey_hex(pubkey_hex) else {
        return;
    };
    let entry = CachedBolt12Offers {
        offers,
        fetched_at: crate::platform::timestamp::now_secs(),
    };
    BOLT12_OFFERS_MIRROR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(pk_lower.clone(), entry.clone());
    FAILED_OFFER_FETCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(&pk_lower);
    if dioxus::core::Runtime::try_current().is_some() {
        BOLT12_OFFERS_CACHE.resolve().insert_entry(pk_lower, entry);
    }
}

/// Non-reactive check whether `canonical_offer` is published in `recipient_pubkey_hex`'s
/// cached `kind:10058` offer list.
pub fn check_recipient_offer_binding(
    recipient_pubkey_hex: &str,
    canonical_offer: &str,
) -> Bolt12OfferBinding {
    let Some(offers) = peek_cached_bolt12_offers(recipient_pubkey_hex) else {
        return Bolt12OfferBinding::Pending;
    };
    if offers
        .iter()
        .any(|o| o.eq_ignore_ascii_case(canonical_offer))
    {
        Bolt12OfferBinding::Bound
    } else {
        Bolt12OfferBinding::Unbound
    }
}

/// Reactive O(1) check whether `canonical_offer` is published in `recipient_pubkey_hex`'s
/// cached `kind:10058` offer list (subscribes the caller to per-key cache updates).
pub fn check_recipient_offer_binding_tracked(
    recipient_pubkey_hex: &str,
    canonical_offer: &str,
) -> Bolt12OfferBinding {
    let Some(offers) = get_cached_bolt12_offers_tracked(recipient_pubkey_hex) else {
        return Bolt12OfferBinding::Pending;
    };
    if offers
        .iter()
        .any(|o| o.eq_ignore_ascii_case(canonical_offer))
    {
        Bolt12OfferBinding::Bound
    } else {
        Bolt12OfferBinding::Unbound
    }
}

/// Schedule a deduplicated, retry-throttled background `kind:10058` fetch for
/// `pubkey_hex` so fail-closed BOLT12 verification promotes valid zaps as soon
/// as the recipient's published offers arrive.
pub fn request_bolt12_offers_resolution(pubkey_hex: &str) {
    let Some(pk_lower) = normalize_pubkey_hex(pubkey_hex) else {
        return;
    };
    if fresh_cached_bolt12_offers(&pk_lower).is_some() {
        return;
    }
    if IN_FLIGHT_OFFER_FETCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&pk_lower)
    {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    {
        let mut failed = FAILED_OFFER_FETCHES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(&failed_at) = failed.peek(&pk_lower) {
            if now.saturating_sub(failed_at) < BOLT12_OFFERS_RETRY_SECS {
                return;
            }
            failed.pop(&pk_lower);
        }
    }
    if nostr_client::get_client().is_none() {
        return;
    }
    if dioxus::core::Runtime::try_current().is_some() {
        crate::platform::spawn::spawn_forever_catch_unwind(
            "bolt12_offer_resolution",
            async move {
                let _ = fetch_recipient_bolt12_offers(&pk_lower).await;
            },
        );
    } else {
        #[cfg(feature = "native")]
        if tokio::runtime::Handle::try_current().is_ok() {
            crate::platform::spawn::spawn_detached(async move {
                let _ = fetch_recipient_bolt12_offers(&pk_lower).await;
            });
        }
        #[cfg(all(feature = "web", target_arch = "wasm32"))]
        {
            crate::platform::spawn::spawn_local_catch_unwind(
                "bolt12_offer_resolution",
                async move {
                    let _ = fetch_recipient_bolt12_offers(&pk_lower).await;
                },
            );
        }
    }
}

/// Concurrently prime missing/stale `kind:10058` offer lists for `pubkeys` within
/// [`BOLT12_OFFERS_PRIME_BUDGET`] (3 seconds).
pub async fn prime_recipient_bolt12_offers(pubkeys: &[String]) {
    let mut pending: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in pubkeys {
        let Some(pk_lower) = normalize_pubkey_hex(raw) else {
            continue;
        };
        if seen.insert(pk_lower.clone()) && fresh_cached_bolt12_offers(&pk_lower).is_none() {
            pending.push(pk_lower);
        }
    }
    if pending.is_empty() {
        return;
    }
    let work = async {
        let _ = futures::future::join_all(
            pending
                .iter()
                .map(|pk| fetch_recipient_bolt12_offers(pk)),
        )
        .await;
    }
    .fuse();
    tokio::pin!(work);
    let budget = crate::platform::timer::sleep(BOLT12_OFFERS_PRIME_BUDGET).fuse();
    tokio::pin!(budget);
    futures::future::select(work, budget).await;
}

/// Fetch a recipient's `kind:10058` BOLT12 offer list (serving fresh cache hits
/// within 5 minutes, otherwise querying local DB + `nostr_client::fetch` +
/// best-effort DISCOVERY indexers).
pub async fn fetch_recipient_bolt12_offers(pubkey_hex: &str) -> Vec<String> {
    fetch_recipient_bolt12_offers_inner(pubkey_hex, false).await
}

/// Force-refresh a recipient's `kind:10058` BOLT12 offer list from relays,
/// bypassing the in-memory TTL cache.
pub async fn refresh_recipient_bolt12_offers(pubkey_hex: &str) -> Vec<String> {
    fetch_recipient_bolt12_offers_inner(pubkey_hex, true).await
}

async fn fetch_recipient_bolt12_offers_inner(pubkey_hex: &str, force_refresh: bool) -> Vec<String> {
    let Some(pk_lower) = normalize_pubkey_hex(pubkey_hex) else {
        return Vec::new();
    };
    if !force_refresh
        && let Some(fresh) = fresh_cached_bolt12_offers(&pk_lower)
    {
        return fresh;
    }
    let Some(_in_flight) = InFlightGuard::acquire(&pk_lower) else {
        return peek_cached_bolt12_offers(&pk_lower).unwrap_or_default();
    };
    let Ok(pubkey) = PublicKey::from_hex(&pk_lower) else {
        return Vec::new();
    };

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_BOLT12_OFFER_LIST))
        .author(pubkey)
        .limit(1);

    let mut candidates: Vec<Event> = Vec::new();
    let mut any_remote_ok = false;

    if let Some(client) = nostr_client::get_client() {
        if let Ok(local) = client.database().query(filter.clone()).await {
            candidates.extend(local);
        }
        if let Ok(idx) = crate::stores::relay::nip65::fetch_events_from_indexers(
            &client,
            filter.clone(),
            Duration::from_secs(4),
        )
        .await
        {
            any_remote_ok = true;
            candidates.extend(idx);
        }
    }

    match nostr_client::fetch(filter.clone(), FetchProfile::Ui).await {
        Ok(fetched) => {
            any_remote_ok = true;
            candidates.extend(fetched);
        }
        Err(e) => {
            log::debug!("BOLT12 kind:10058 fetch failed for {}: {}", pk_lower, e);
        }
    }

    let newest_verified = candidates
        .into_iter()
        .filter(|ev| ev.kind == Kind::Custom(KIND_BOLT12_OFFER_LIST) && ev.pubkey == pubkey)
        .filter(|ev| ev.verify().is_ok())
        .max_by_key(|ev| ev.created_at);

    let offers = newest_verified
        .as_ref()
        .map(|ev| nip_b1::Bolt12OfferList::from_event(ev).offers)
        .unwrap_or_default();

    if any_remote_ok || newest_verified.is_some() {
        store_cached_bolt12_offers(&pk_lower, offers.clone());
    } else {
        FAILED_OFFER_FETCHES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(pk_lower, crate::platform::timestamp::now_secs());
    }

    offers
}

/// Validate every `lno1…` offer (structure + Bitcoin mainnet check) and publish
/// the signed-in user's replaceable `kind:10058` BOLT12 Offer List losslessly
/// via [`crate::stores::replaceable_publish::publish_verified_replaceable`].
///
/// Unknown tags and `content` on any prior `kind:10058` event are preserved
/// verbatim.
pub async fn publish_bolt12_offer_list(offers: Vec<String>) -> Result<EventId, String> {
    let canonical_offers = validate_and_canonicalize_offers(&offers)?;
    let mutation = build_offer_list_mutation(&canonical_offers);

    let published = publish_verified_replaceable(
        Kind::Custom(KIND_BOLT12_OFFER_LIST),
        None,
        mutation,
        QueueEventType::Other("bolt12_offer_list".to_string()),
    )
    .await
    .map_err(|e| e.to_string())?;

    if let Some(pk) = crate::stores::auth_store::get_pubkey() {
        store_cached_bolt12_offers(&pk, canonical_offers);
    }

    // Best-effort advertisement to DISCOVERY indexers so cross-relay senders
    // discover updated kind:10058 offers immediately.
    if let Some(client) = nostr_client::get_client()
        && let Ok(Some(ev)) = client.database().event_by_id(&published.event_id).await
        && let Err(e) = crate::stores::relay::nip65::publish_event_to_indexers(&client, &ev).await
    {
        log::debug!("NIP-B1 kind:10058 indexer advertise warning: {e}");
    }

    Ok(published.event_id)
}

/// Clear all cached BOLT12 offer lists and in-flight markers on logout / account switch.
pub fn reset_bolt12_store() {
    if dioxus::core::Runtime::try_current().is_some() {
        BOLT12_OFFERS_CACHE.resolve().clear_entries();
    }
    BOLT12_OFFERS_MIRROR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    FAILED_OFFER_FETCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    IN_FLIGHT_OFFER_FETCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    const VALID_MAINNET_OFFER: &str =
        "lno1pgx9getnwss8vetrw3hhyuckyypwa3eyt44h6txtxquqh7lz5djge4afgfjn7k4rgrkuag0jsd5xvxg";
    const VALID_FIXED_OFFER: &str =
        "lno1pqpzwyq2p32x2um5ypmx2cm5dae8x93pqthvwfzadd7jejes8q9lhc4rvjxd022zv5l44g6qah82ru5rdpnpj";

    #[test]
    fn validate_and_canonicalize_offers_dedups_and_rejects_invalid() {
        let upper = VALID_MAINNET_OFFER.to_ascii_uppercase();
        let list = validate_and_canonicalize_offers(&[
            VALID_MAINNET_OFFER.to_string(),
            upper,
            VALID_FIXED_OFFER.to_string(),
        ])
        .expect("valid mainnet offers");
        assert_eq!(
            list,
            vec![VALID_MAINNET_OFFER.to_string(), VALID_FIXED_OFFER.to_string()]
        );

        assert!(validate_and_canonicalize_offers(&["".to_string()]).is_err());
        assert!(validate_and_canonicalize_offers(&["lno1invalid".to_string()]).is_err());
    }

    #[test]
    fn offer_list_mutation_preserves_unknown_tags_and_content() {
        let keys = Keys::generate();
        let base = EventBuilder::new(Kind::Custom(KIND_BOLT12_OFFER_LIST), "custom-content")
            .tags(vec![
                Tag::custom("offer", vec![VALID_FIXED_OFFER.to_string()]),
                Tag::custom("x-ext", vec!["preserve-me".to_string()]),
                Tag::custom("alt", vec!["BOLT12 Offer List".to_string()]),
            ])
            .custom_created_at(Timestamp::from(1_700_000_000))
            .finalize(&keys)
            .unwrap();

        let mutation = build_offer_list_mutation(&[VALID_MAINNET_OFFER.to_string()]);
        let (next_tags, next_content, changed) =
            crate::stores::replaceable_publish::apply_mutation(Some(&base), &mutation, None);
        assert!(changed);
        assert_eq!(next_content, "custom-content");
        assert!(next_tags.iter().any(|t| t.as_slice() == ["x-ext", "preserve-me"]));
        assert!(next_tags.iter().any(|t| t.as_slice() == ["alt", "BOLT12 Offer List"]));
        assert!(next_tags.iter().any(|t| t.as_slice() == ["offer", VALID_MAINNET_OFFER]));
        assert!(!next_tags.iter().any(|t| t.as_slice() == ["offer", VALID_FIXED_OFFER]));
    }

    static BOLT12_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn cache_store_peek_fresh_and_reset_work_safely() {
        let _lock = BOLT12_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let pk = Keys::generate().public_key().to_hex();
        // Safe off-runtime no-ops.
        assert_eq!(peek_cached_bolt12_offers(&pk), None);
        reset_bolt12_store();

        let vdom = VirtualDom::new(|| rsx! { div {} });
        let rt = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(rt.clone());
        rt.in_scope(dioxus::core::ScopeId::ROOT, || {
            store_cached_bolt12_offers(&pk, vec![VALID_MAINNET_OFFER.to_string()]);
            assert_eq!(
                peek_cached_bolt12_offers(&pk),
                Some(vec![VALID_MAINNET_OFFER.to_string()])
            );
            assert_eq!(
                fresh_cached_bolt12_offers(&pk),
                Some(vec![VALID_MAINNET_OFFER.to_string()])
            );
            reset_bolt12_store();
            assert_eq!(peek_cached_bolt12_offers(&pk), None);
        });
    }

    #[test]
    fn in_flight_guard_dedups_and_releases_on_drop() {
        let key = format!("bolt12-test-{}", uuid::Uuid::new_v4());
        let guard = InFlightGuard::acquire(&key).expect("first acquire succeeds");
        assert!(InFlightGuard::acquire(&key).is_none(), "concurrent acquire dedups");
        drop(guard);
        assert!(InFlightGuard::acquire(&key).is_some(), "drop releases key");
    }

    #[test]
    fn recipient_offer_binding_distinguishes_pending_bound_and_unbound() {
        let _lock = BOLT12_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let pk = Keys::generate().public_key().to_hex();
        assert_eq!(
            check_recipient_offer_binding(&pk, VALID_MAINNET_OFFER),
            Bolt12OfferBinding::Pending
        );

        store_cached_bolt12_offers(&pk, vec![VALID_MAINNET_OFFER.to_string()]);
        assert_eq!(
            check_recipient_offer_binding(&pk, VALID_MAINNET_OFFER),
            Bolt12OfferBinding::Bound
        );
        assert_eq!(
            check_recipient_offer_binding(&pk, &VALID_MAINNET_OFFER.to_ascii_uppercase()),
            Bolt12OfferBinding::Bound
        );
        assert_eq!(
            check_recipient_offer_binding(&pk, VALID_FIXED_OFFER),
            Bolt12OfferBinding::Unbound
        );

        // Empty offer list (recipient published no offers) is definitively Unbound.
        store_cached_bolt12_offers(&pk, vec![]);
        assert_eq!(
            check_recipient_offer_binding(&pk, VALID_MAINNET_OFFER),
            Bolt12OfferBinding::Unbound
        );

        reset_bolt12_store();
        assert_eq!(
            check_recipient_offer_binding(&pk, VALID_MAINNET_OFFER),
            Bolt12OfferBinding::Pending
        );
    }
}
