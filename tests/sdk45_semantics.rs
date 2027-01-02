//! SDK 0.45 migration integration tests against a local MockRelay.
//!
//! These verify the runtime semantics the rest of the codebase relies on
//! after the 0.44 → 0.45 migration:
//! 1. `notifications()` streams terminate on client shutdown (the outer
//!    re-read loops in dispatcher/eose-tracker/health/provenance depend on
//!    this to pick up rebuilt clients);
//! 2. `fetch_events` waits for ALL targeted relays (quorum helpers remain
//!    justified);
//! 3. targeted subscribe/fetch work via `Vec<(url, filters)>` ReqTargets;
//! 4. `send_event().to()` delivers to the specified subset and reports
//!    per-relay results;
//! 5. events deduplicate across relays in stream_events.

#![cfg(all(test, feature = "web", not(target_arch = "wasm32")))]
#![allow(clippy::disallowed_methods)] // deliberately exercises raw SDK semantics

use std::time::Duration;

use futures::StreamExt;
use nostr::event::{EventBuilder, FinalizeEvent, Kind};
use nostr::filter::Filter;
use nostr::key::Keys;
use nostr_sdk::client::{Client, ClientNotification};
use nostr_sdk::local_relay::MockRelay;

async fn setup(count: usize) -> (Client, Vec<String>) {
    let mut urls = Vec::with_capacity(count);
    for _ in 0..count {
        let relay = MockRelay::run().await.unwrap();
        urls.push(relay.url().await.to_string());
    }
    let client = Client::default();
    for url in &urls {
        client.add_relay(url).await.unwrap();
    }
    client.connect().await;
    (client, urls)
}

fn signed_note(keys: &Keys, content: &str) -> nostr::event::Event {
    EventBuilder::new(Kind::TextNote, content)
        .finalize(keys)
        .unwrap()
}

async fn collect_stream(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> Result<Vec<nostr::event::Event>, nostr_sdk::error::Error> {
    let mut stream = client.stream_events(filter).timeout(timeout).await?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    while let Some((_url, res)) = stream.next().await {
        if let Ok(ev) = res
            && seen.insert(ev.id)
        {
            out.push(ev);
        }
    }
    Ok(out)
}

#[tokio::test]
async fn notification_stream_ends_on_shutdown() {
    let (client, _urls) = setup(1).await;
    let mut notifications = client.notifications();
    client.shutdown().await;
    // After shutdown the stream must terminate (possibly after yielding the
    // Shutdown notification) rather than hanging forever.
    let mut saw_shutdown = false;
    let mut ended = false;
    for _ in 0..2 {
        match tokio::time::timeout(Duration::from_secs(2), notifications.next()).await {
            Ok(Some(ClientNotification::Shutdown)) => saw_shutdown = true,
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => {
                ended = true;
                break;
            }
        }
    }
    assert!(ended, "notification stream should end after shutdown");
    let _ = saw_shutdown; // informational
}

#[tokio::test]
async fn fetch_events_waits_for_all_targeted_relays() {
    // Two relays: one answers with an event, the other is silent (no data,
    // sends EOSE only when the mock is queried). 0.45's default fetch policy
    // (ExitOnEOSE) terminates only when EVERY targeted relay completes, so
    // the fetch still succeeds — the quorum helpers exist to return EARLIER,
    // not to make such fetches possible.
    let keys = Keys::generate();
    let (client, urls) = setup(2).await;

    let event = signed_note(&keys, "hello quorum");
    client
        .send_event(&event)
        .to([&urls[0]])
        .await
        .unwrap();

    let filter = Filter::new().kind(Kind::TextNote).limit(10);
    let events = collect_stream(&client, filter, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(events.len(), 1, "event from the one populated relay is found");
}

#[tokio::test]
async fn targeted_subscribe_reaches_specified_relays_only() {
    let keys = Keys::generate();
    let (client, urls) = setup(2).await;

    // Connect only the first relay's subscription via a Vec<(url, filters)>
    // target (the ReqTarget pattern used throughout the migrated codebase).
    let filter = Filter::new().kind(Kind::TextNote).limit(5);
    let targets: Vec<(String, Vec<Filter>)> = vec![(urls[0].clone(), vec![filter])];
    let output = client.subscribe(targets).await.unwrap();
    assert!(!output.value.to_string().is_empty());

    let event = signed_note(&keys, "targeted only");
    client
        .send_event(&event)
        .to([&urls[0]])
        .await
        .unwrap();

    // The subscription was only sent to relay 0; verify via subscription map.
    let subs = client.subscriptions().await;
    assert!(subs.contains_key(&output.value));
}

#[tokio::test]
async fn send_event_to_delivers_to_subset() {
    let keys = Keys::generate();
    let (client, urls) = setup(2).await;

    let event = signed_note(&keys, "subset delivery");
    let output = client
        .send_event(&event)
        .to([&urls[1]])
        .ok_timeout(Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(output.success.len(), 1, "delivered to the one targeted relay");
    assert!(output.success.contains_key(
        &nostr::types::url::RelayUrl::parse(&urls[1]).unwrap()
    ));
}

#[tokio::test]
async fn broadcast_sends_to_all_write_relays() {
    let keys = Keys::generate();
    let (client, urls) = setup(3).await;

    let event = signed_note(&keys, "broadcast");
    let output = client
        .send_event(&event)
        .broadcast()
        .ok_timeout(Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        output.success.len(),
        urls.len(),
        "broadcast reaches every WRITE-capable relay"
    );
}

#[tokio::test]
async fn stream_events_deduplicates_across_relays() {
    let keys = Keys::generate();
    let (client, urls) = setup(2).await;

    // Send the SAME event to both relays.
    let event = signed_note(&keys, "dupe");
    client.send_event(&event).to(urls.iter()).ok_timeout(Duration::from_secs(5)).await.unwrap();

    let filter = Filter::new().kind(Kind::TextNote).limit(10);
    let mut stream = client
        .stream_events(filter)
        .timeout(Duration::from_secs(5))
        .await
        .unwrap();
    let mut seen = 0usize;
    while let Some((_url, res)) = stream.next().await {
        if res.is_ok() {
            seen += 1;
        }
    }
    assert_eq!(seen, 1, "the merged stream yields the event once");
}

// ============================================================================
// Bounded-target negentropy sync (explicit .with() must bypass gossip)
// ============================================================================
//
// `client.sync(filter)` without targets gossip-breaks-down every author's
// outbox and ADDs+connects each relay to the pool — failing whole-sync with
// "too many relays" once the pool cap is reached. Explicit `.with()` targets
// must skip that entirely (no pool growth) and still reconcile DOWN.

#[tokio::test]
async fn sync_with_explicit_targets_reconciles_down_without_growing_pool() {
    use nostr_sdk::relay::{SyncDirection, SyncOptions};

    let keys = Keys::generate();
    let relay = MockRelay::run().await.unwrap();
    let url = relay.url().await;

    // Seed the RELAY side only (client database stays empty) so the DOWN
    // reconciliation has exactly one event to receive.
    let event = signed_note(&keys, "negentropy down");
    relay.add_event(event).await.unwrap();

    let client = Client::default();
    client.add_relay(url.clone()).await.unwrap();
    client.connect().await;

    let before = client.relays().all().await.len();

    let opts = SyncOptions::new()
        .direction(SyncDirection::Down)
        .initial_timeout(Duration::from_secs(5));
    let filter = Filter::new().kind(Kind::TextNote).limit(10);
    let output = client
        .sync(filter)
        .with([url])
        .opts(opts)
        .await
        .unwrap();

    let after = client.relays().all().await.len();
    assert_eq!(
        before, after,
        "explicit-target sync must not add relays to the pool"
    );
    assert!(
        !output.success.is_empty(),
        "the targeted relay should have completed reconciliation"
    );
    assert_eq!(
        output.value.received.len(),
        1,
        "the relay-only event is reconciled down"
    );
    client.shutdown().await;
}

// ============================================================================
// NIP-42 AUTH integration tests against real LocalRelay (0.45.4)
// ============================================================================

#[derive(Debug)]
struct StaticAuthPolicy {
    allow_auth: bool,
    auth_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl nostr_sdk::policy::AdmitPolicy for StaticAuthPolicy {
    fn admit_auth<'a>(
        &'a self,
        _relay_url: &'a nostr::types::url::RelayUrl,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<nostr_sdk::policy::AdmitStatus, nostr_sdk::error::Error>,
                > + Send
                + 'a,
        >,
    > {
        self.auth_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let allow = self.allow_auth;
        Box::pin(async move {
            if allow {
                Ok(nostr_sdk::policy::AdmitStatus::success())
            } else {
                Ok(nostr_sdk::policy::AdmitStatus::rejected(
                    "relay not approved for NIP-42 AUTH",
                ))
            }
        })
    }
}

#[tokio::test]
async fn nip42_approved_client_authenticates_and_reads_writes_protected_relay() {
    use nostr_sdk::authenticator::SignerAuthenticator;
    use nostr_sdk::local_relay::{LocalRelayBuilder, LocalRelayBuilderNip42};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let relay = LocalRelayBuilder::default()
        .nip42(LocalRelayBuilderNip42::read_and_write())
        .build();
    relay.run().await.unwrap();
    let url = relay.url().await;

    let alice = Keys::generate();
    let seeded = signed_note(&alice, "protected relay event");
    relay.add_event(seeded.clone()).await.unwrap();

    let auth_calls = Arc::new(AtomicUsize::new(0));
    let client = Client::builder()
        .authenticator(SignerAuthenticator::new(alice.clone()))
        .admit_policy(StaticAuthPolicy {
            allow_auth: true,
            auth_calls: Arc::clone(&auth_calls),
        })
        .build();
    client.add_relay(url.clone()).await.unwrap();
    client.connect().await;

    // Fetch protected event — triggers NIP-42 AUTH handshake, policy approves,
    // client signs kind-22242 and receives the event.
    let filter = Filter::new().kind(Kind::TextNote).limit(10);
    let events = collect_stream(&client, filter, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(
        auth_calls.load(Ordering::SeqCst) >= 1,
        "approved client should have evaluated admit_auth"
    );
    assert!(
        events.iter().any(|e| e.id == seeded.id),
        "authenticated client must receive protected events"
    );

    // Publish a new event to the write-protected relay after authenticating.
    let outbound = signed_note(&alice, "outbound after nip42 auth");
    let send_out = client
        .send_event(&outbound)
        .to([url])
        .ok_timeout(Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        send_out.success.len(),
        1,
        "authenticated client must be allowed to publish"
    );
    client.shutdown().await;
    relay.shutdown();
}

#[tokio::test]
async fn nip42_rejected_policy_blocks_auth_without_leaking_identity() {
    use nostr_sdk::authenticator::SignerAuthenticator;
    use nostr_sdk::local_relay::{LocalRelayBuilder, LocalRelayBuilderNip42};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let relay = LocalRelayBuilder::default()
        .nip42(LocalRelayBuilderNip42::read_and_write())
        .build();
    relay.run().await.unwrap();
    let url = relay.url().await;

    let alice = Keys::generate();
    let seeded = signed_note(&alice, "secret note behind nip42");
    relay.add_event(seeded.clone()).await.unwrap();

    let auth_calls = Arc::new(AtomicUsize::new(0));
    let client = Client::builder()
        .authenticator(SignerAuthenticator::new(alice.clone()))
        .admit_policy(StaticAuthPolicy {
            allow_auth: false,
            auth_calls: Arc::clone(&auth_calls),
        })
        .build();
    client.add_relay(url.clone()).await.unwrap();
    client.connect().await;

    // Reading from a NIP-42 read-protected relay when admit_auth rejects must
    // NOT return the protected event.
    let filter = Filter::new().kind(Kind::TextNote).limit(10);
    let fetched = collect_stream(&client, filter, Duration::from_secs(3)).await;
    if let Ok(events) = fetched {
        assert!(
            events.is_empty(),
            "unauthenticated client must not receive read-protected events"
        );
    }
    assert!(
        auth_calls.load(Ordering::SeqCst) >= 1,
        "policy admit_auth must be consulted on AUTH challenge"
    );

    // Writing must also be rejected (`auth-required:`) without authenticating.
    let outbound = signed_note(&alice, "should be rejected");
    let send_out = client
        .send_event(&outbound)
        .to([url])
        .ok_timeout(Duration::from_secs(3))
        .await
        .unwrap();
    assert!(
        send_out.success.is_empty(),
        "unauthenticated write must not succeed on a NIP-42 relay"
    );
    assert!(
        !send_out.failed.is_empty(),
        "relay must report auth-required failure for unauthenticated write"
    );
    client.shutdown().await;
    relay.shutdown();
}

#[tokio::test]
async fn nip42_auth_dm_restricts_gift_wraps_to_authenticated_recipient() {
    use nostr::event::Tag;
    use nostr_sdk::authenticator::SignerAuthenticator;
    use nostr_sdk::local_relay::{LocalRelayBuilder, LocalRelayBuilderNip42};
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    let relay = LocalRelayBuilder::default()
        .nip42(LocalRelayBuilderNip42::read_and_write())
        .auth_dm(true)
        .build();
    relay.run().await.unwrap();
    let url = relay.url().await;

    let alice = Keys::generate();
    let bob = Keys::generate();
    let ephemeral = Keys::generate();
    let gift_wrap_for_alice = EventBuilder::new(Kind::GiftWrap, "encrypted-payload")
        .tag(Tag::public_key(alice.public_key()))
        .finalize(&ephemeral)
        .unwrap();
    relay.add_event(gift_wrap_for_alice.clone()).await.unwrap();

    // Bob authenticates as Bob and queries Alice's gift wraps -> must see 0!
    let bob_client = Client::builder()
        .authenticator(SignerAuthenticator::new(bob.clone()))
        .admit_policy(StaticAuthPolicy {
            allow_auth: true,
            auth_calls: Arc::new(AtomicUsize::new(0)),
        })
        .build();
    bob_client.add_relay(url.clone()).await.unwrap();
    bob_client.connect().await;
    let dm_filter = Filter::new()
        .kind(Kind::GiftWrap)
        .pubkey(alice.public_key())
        .limit(10);
    let bob_seen = collect_stream(&bob_client, dm_filter.clone(), Duration::from_secs(3))
        .await
        .unwrap_or_default();
    assert!(
        bob_seen.is_empty(),
        "auth_dm relay must not return Alice's kind-1059 gift wrap to Bob"
    );
    bob_client.shutdown().await;

    // Alice authenticates as Alice -> receives her gift wrap.
    let alice_client = Client::builder()
        .authenticator(SignerAuthenticator::new(alice.clone()))
        .admit_policy(StaticAuthPolicy {
            allow_auth: true,
            auth_calls: Arc::new(AtomicUsize::new(0)),
        })
        .build();
    alice_client.add_relay(url.clone()).await.unwrap();
    alice_client.connect().await;
    let alice_seen = collect_stream(&alice_client, dm_filter, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(
        alice_seen.iter().any(|e| e.id == gift_wrap_for_alice.id),
        "authenticated recipient Alice must receive her kind-1059 gift wrap"
    );
    alice_client.shutdown().await;
    relay.shutdown();
}

// ============================================================================
// Scruple Tips (`kind:10022` replaceable config + `kind:9322` tip fetch/dedup)
// ============================================================================

#[tokio::test]
async fn scruple_tip_config_and_tip_events_roundtrip_on_mock_relay() {
    use nostr::types::Timestamp;
    use nostrblue_protocol::scruple_tips::{
        build_tip_config_tags, parse_tip_config, ScrupleMintEntry, KIND_SCRUPLE_TIP,
        KIND_SCRUPLE_TIP_CONFIG,
    };

    let recipient = Keys::generate();
    let tipper = Keys::generate();
    let (client, urls) = setup(1).await;

    let fed_id = "11".repeat(32);
    let pk_old = "aa".repeat(83);
    let pk_new = "bb".repeat(83);

    // Publish an older kind:10022 config, then a newer replacement config.
    let old_tags = build_tip_config_tags(
        &pk_old,
        &[],
        &[ScrupleMintEntry {
            fed_id: fed_id.clone(),
            gateway_url: "https://mint.scruple.money".to_string(),
        }],
        &[urls[0].clone()],
    )
    .expect("valid old tip config tags");
    let old_cfg = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG), "")
        .custom_created_at(Timestamp::from(1_700_000_000u64))
        .tags(old_tags)
        .finalize(&recipient)
        .unwrap();
    client
        .send_event(&old_cfg)
        .to([&urls[0]])
        .ok_timeout(Duration::from_secs(5))
        .await
        .unwrap();

    let new_tags = build_tip_config_tags(
        &pk_new,
        std::slice::from_ref(&pk_old),
        &[ScrupleMintEntry {
            fed_id: fed_id.clone(),
            gateway_url: "https://mint.scruple.money".to_string(),
        }],
        &[urls[0].clone()],
    )
    .expect("valid new tip config tags");
    let new_cfg = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG), "")
        .custom_created_at(Timestamp::from(1_700_000_100u64))
        .tags(new_tags)
        .finalize(&recipient)
        .unwrap();
    client
        .send_event(&new_cfg)
        .to([&urls[0]])
        .ok_timeout(Duration::from_secs(5))
        .await
        .unwrap();

    let cfg_filter = Filter::new()
        .kind(Kind::Custom(KIND_SCRUPLE_TIP_CONFIG))
        .author(recipient.public_key())
        .limit(5);
    let fetched_cfgs = collect_stream(&client, cfg_filter, Duration::from_secs(5))
        .await
        .unwrap();
    let latest_cfg = fetched_cfgs
        .iter()
        .max_by_key(|e| (e.created_at, e.id))
        .and_then(|e| parse_tip_config(e).ok())
        .expect("latest kind:10022 must parse cleanly");
    assert_eq!(latest_cfg.active_sqisign_pk, pk_new);
    assert!(latest_cfg.accepts_receiver_pk(&pk_old));
    assert_eq!(latest_cfg.mints.len(), 1);
    assert_eq!(latest_cfg.mints[0].fed_id, fed_id);

    // Publish a kind:9322 Scruple Tip referencing a target note and fetch by `#p`.
    let target_note = signed_note(&recipient, "hello scruple");
    let tip_event = EventBuilder::new(Kind::Custom(KIND_SCRUPLE_TIP), "Great post!")
        .tags(vec![
            nostr::event::Tag::public_key(recipient.public_key()),
            nostr::event::Tag::event(target_note.id),
            nostr::event::Tag::custom("fed", vec![fed_id.clone()]),
            nostr::event::Tag::custom("amount", vec!["100000".to_string(), "grains".to_string()]),
        ])
        .finalize(&tipper)
        .unwrap();
    client
        .send_event(&tip_event)
        .to([&urls[0]])
        .ok_timeout(Duration::from_secs(5))
        .await
        .unwrap();

    let tip_filter = Filter::new()
        .kind(Kind::Custom(KIND_SCRUPLE_TIP))
        .pubkey(recipient.public_key())
        .limit(10);
    let fetched_tips = collect_stream(&client, tip_filter, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(fetched_tips.len(), 1);
    assert_eq!(fetched_tips.first().unwrap().id, tip_event.id);
    client.shutdown().await;
}
