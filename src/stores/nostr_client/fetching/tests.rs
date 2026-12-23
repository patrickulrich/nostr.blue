use crate::stores::nostr_client::eose::fetch_quorum_threshold;

#[test]
fn quorum_eose_threshold_is_half_rounded_up() {
    assert_eq!(fetch_quorum_threshold(0), 1);
    assert_eq!(fetch_quorum_threshold(1), 1);
    assert_eq!(fetch_quorum_threshold(2), 1);
    assert_eq!(fetch_quorum_threshold(3), 2);
    assert_eq!(fetch_quorum_threshold(5), 3);
    assert_eq!(fetch_quorum_threshold(10), 5);
    assert_eq!(fetch_quorum_threshold(15), 8);
}

// ---- R9: quorum-EOSE termination (pure helpers) ----

mod quorum_termination {
    use super::super::{closed_completes_relay, quorum_break, quorum_reachable};
    use nostr::types::url::RelayUrl;
    use std::collections::HashSet;

    fn url(s: &str) -> RelayUrl {
        RelayUrl::parse(s).unwrap()
    }

    /// (3) Zero reached relays: `fetch_quorum_threshold(0)` is 1 and no
    /// relay exists to answer it, so the fetch can only park until the
    /// timeout. The caller must exit instead.
    #[test]
    fn zero_targets_is_unreachable() {
        assert!(!quorum_reachable(0, 0));
        assert!(quorum_reachable(1, 0));
        assert!(quorum_reachable(3, 2));
        // Every reached relay answered: nothing is left to wait for.
        assert!(!quorum_reachable(3, 3));
        assert!(!quorum_reachable(1, 1));
        assert!(!quorum_reachable(2, 5), "answered can only exceed target through miscounting; treated as done");
    }

    /// (2) A CLOSED completes its relay exactly once, and never
    /// double-counts a relay that already EOSE'd (or vice versa).
    #[test]
    fn closed_completes_relay_once() {
        let mut answered = HashSet::new();
        let a = url("wss://a.example");
        let b = url("wss://b.example");
        assert!(closed_completes_relay(&a, &mut answered));
        assert!(!closed_completes_relay(&a, &mut answered), "duplicate CLOSED is ignored");
        // b EOSE'd first, then (after a NIP-42 resubscribe) CLOSED: still one.
        assert!(answered.insert(b.to_string()));
        assert!(!closed_completes_relay(&b, &mut answered));
        assert_eq!(answered.len(), 2);
    }

    #[test]
    fn break_requires_quorum_and_floor() {
        // target 3 → threshold 2; 2s empty-result guard.
        assert!(!quorum_break(1, 3, 2, true, false, 10_000), "quorum unmet");
        assert!(!quorum_break(2, 3, 2, false, true, 10_000), "floor not elapsed");
        // Quorum met, one relay still streaming: the empty guard applies.
        assert!(!quorum_break(2, 3, 2, true, false, 1_999));
        assert!(quorum_break(2, 3, 2, true, false, 2_000));
        assert!(quorum_break(2, 3, 2, true, true, 0));
    }

    /// Every reached relay answered (EOSE ∪ CLOSED): nothing more can
    /// arrive, so the fetch exits immediately without waiting for either the
    /// 2s empty-result guard or the min-collect floor.
    #[test]
    fn all_answered_exits_without_the_empty_guard() {
        assert!(quorum_break(3, 3, 2, true, false, 0));
        assert!(quorum_break(1, 1, 1, true, false, 0));
        // A refusing relay alone is a complete answer when it was the only
        // target — the "one relay CLOSED holds the fetch" regression.
        assert!(quorum_break(1, 1, 1, true, false, 0));
        // Even before the min-collect floor, once every reached relay answered,
        // waiting further is pure dead air.
        assert!(quorum_break(3, 3, 2, false, false, 0));
        // Partial quorum before the floor MUST still wait.
        assert!(!quorum_break(2, 3, 2, false, true, 10_000));
    }

    /// A single CLOSED among three targets does not by itself end the
    /// fetch (threshold 2): the other two still get their chance.
    #[test]
    fn single_closed_does_not_end_a_three_relay_fetch() {
        assert!(!quorum_break(1, 3, 2, true, false, 10_000));
        // CLOSED + one EOSE = quorum.
        assert!(quorum_break(2, 3, 2, true, false, 2_000));
    }
}

// ---- R9: termination against mock relays (native-only: `local-relay`) ----

// Native-only twice over: `local-relay` is native, and the `web`
// feature (the host `cargo test` default) routes sleeps through
// wasm-bindgen imports. Runs under the desktop/mobile test targets.
#[cfg(all(not(target_arch = "wasm32"), not(feature = "web")))]
mod quorum_termination_mock {
    use super::super::{fetch_events_quorum_multi, fetch_newest_with_quorum};
    use nostr::filter::Filter;
    use nostr_sdk::client::Client;
    use nostr_sdk::local_relay::{
        LocalRelay, LocalRelayBuilder, QueryPolicy, QueryPolicyResult,
    };
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    /// Answers every REQ with `CLOSED <id> "error: ..."` — the shape of a
    /// relay refusing the subscription (blocked / rate-limited).
    #[derive(Debug)]
    struct RefuseAllQueries;

    impl QueryPolicy for RefuseAllQueries {
        fn admit_query<'a>(
            &'a self,
            _query: &'a mut Filter,
            _addr: &'a std::net::SocketAddr,
        ) -> Pin<Box<dyn Future<Output = QueryPolicyResult> + Send + 'a>> {
            Box::pin(async {
                QueryPolicyResult::reject(
                    nostr::message::MachineReadablePrefix::Error,
                    "too many subscriptions",
                )
            })
        }
    }

    /// Never answers a REQ: the fetch parks on its deadline, which is
    /// what a cancellation test needs.
    #[derive(Debug)]
    struct NeverAnswers;

    impl QueryPolicy for NeverAnswers {
        fn admit_query<'a>(
            &'a self,
            _query: &'a mut Filter,
            _addr: &'a std::net::SocketAddr,
        ) -> Pin<Box<dyn Future<Output = QueryPolicyResult> + Send + 'a>> {
            Box::pin(std::future::pending())
        }
    }

    async fn refusing_relay_client() -> Client {
        let relay = LocalRelay::builder().query_policy(RefuseAllQueries).build();
        relay.run().await.unwrap();
        let client = Client::default();
        client
            .add_relay(relay.url().await)
            .and_connect()
            .await
            .unwrap();
        client
    }

    /// Poll the relay's live subscription count until `pred` holds (for
    /// at most ~5s); returns whether it ever did.
    async fn wait_subscriptions(
        relay: &nostr_sdk::relay::Relay,
        pred: impl Fn(usize) -> bool,
    ) -> bool {
        for _ in 0..250 {
            if pred(relay.subscriptions().await.len()) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        pred(relay.subscriptions().await.len())
    }

    /// (3) A REQ that reached no relay returns immediately instead of
    /// parking for the whole timeout on an unreachable threshold. Here the
    /// only READ relay refuses the queue (`Banned`): the SDK still returns
    /// `Ok` with an empty `success` set, so `target == 0`, threshold 1,
    /// and nobody ever to answer it.
    #[tokio::test]
    async fn no_reached_relay_returns_empty_immediately() {
        let relay = LocalRelay::builder().build();
        relay.run().await.unwrap();
        let url = relay.url().await;
        let client = Client::default();
        // Member of the pool (READ capability) but never operational.
        client.add_relay(url.clone()).await.unwrap();
        client.relays().await.get(&url).cloned().unwrap().ban();

        let started = universal_time::Instant::now();
        let events = fetch_events_quorum_multi(
            &client,
            vec![Filter::new().kind(nostr::event::Kind::TextNote)],
            Duration::from_secs(10),
            10,
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert!(events.is_empty());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "must not wait for the timeout ({:?})",
            started.elapsed()
        );
    }

    /// (2) A relay that refuses the REQ is done answering: with it as the
    /// only target the fetch completes at once (threshold 1 is met by the
    /// CLOSED) instead of holding until the deadline.
    #[tokio::test]
    async fn closed_relay_completes_the_fetch() {
        let client = refusing_relay_client().await;
        let started = universal_time::Instant::now();
        let events = fetch_events_quorum_multi(
            &client,
            vec![Filter::new().kind(nostr::event::Kind::TextNote)],
            Duration::from_secs(10),
            10,
            Duration::ZERO,
        )
        .await
        .unwrap();
        assert!(events.is_empty());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "CLOSED must end the fetch before the deadline ({:?})",
            started.elapsed()
        );
    }

    /// (1) Dropping the fetch future mid-flight closes the REQ: the SDK
    /// side forgets the subscription (the CLOSE is what the normal path
    /// would have sent).
    #[tokio::test]
    async fn dropping_the_fetch_closes_the_req() {
        let relay = LocalRelay::builder().query_policy(NeverAnswers).build();
        relay.run().await.unwrap();
        let url = relay.url().await;
        let client = Client::default();
        client.add_relay(url.clone()).and_connect().await.unwrap();
        let relay_handle = client.relays().await.get(&url).cloned().unwrap();

        let fetch_client = client.clone();
        let fetch = tokio::spawn(async move {
            fetch_events_quorum_multi(
                &fetch_client,
                vec![Filter::new().kind(nostr::event::Kind::TextNote)],
                // Long deadline: only the cancellation below can end it.
                Duration::from_secs(30),
                10,
                Duration::ZERO,
            )
            .await
        });

        // The REQ is registered on the relay ...
        assert!(
            wait_subscriptions(&relay_handle, |n| n == 1).await,
            "subscription was never registered"
        );
        // ... and is still open shortly before the drop (the relay never answers).
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(relay_handle.subscriptions().await.len(), 1);

        fetch.abort();
        assert!(fetch.await.is_err(), "task was cancelled");

        // Drop guard fired: the CLOSE removed the subscription.
        assert!(
            wait_subscriptions(&relay_handle, |n| n == 0).await,
            "REQ still open after the fetch future was dropped: {:?}",
            relay_handle.subscriptions().await
        );
    }

    /// A preference-blob load cancelled mid-flight (a route unmount) is
    /// dropped the same way; its REQ must not stay open either.
    #[tokio::test]
    async fn dropping_the_newest_fetch_closes_the_req() {
        let relay = LocalRelay::builder().query_policy(NeverAnswers).build();
        relay.run().await.unwrap();
        let url = relay.url().await;
        let client = Client::default();
        client.add_relay(url.clone()).and_connect().await.unwrap();
        let relay_handle = client.relays().await.get(&url).cloned().unwrap();

        let fetch_client = client.clone();
        let fetch = tokio::spawn(async move {
            fetch_newest_with_quorum(
                &fetch_client,
                Filter::new().kind(nostr::event::Kind::Custom(30078)),
                Duration::from_secs(30),
            )
            .await
        });
        assert!(
            wait_subscriptions(&relay_handle, |n| n == 1).await,
            "subscription was never registered"
        );
        fetch.abort();
        assert!(fetch.await.is_err(), "task was cancelled");
        assert!(
            wait_subscriptions(&relay_handle, |n| n == 0).await,
            "REQ still open after the newest fetch was dropped: {:?}",
            relay_handle.subscriptions().await
        );
    }

    /// Two relays, two versions of one addressable event: one relay still
    /// holds an older version (it missed the replacement). The fetch must
    /// answer the newer `created_at`, whichever relay answered first —
    /// returning the stale one would let the next save overwrite the
    /// newer event with state derived from the older one.
    #[tokio::test]
    async fn newest_fetch_answers_the_newest_version_across_relays() {
        use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
        use nostr::types::time::Timestamp;
        use nostr_sdk::prelude::Keys;

        let stale = LocalRelay::builder().build();
        let fresh = LocalRelay::builder().build();
        stale.run().await.unwrap();
        fresh.run().await.unwrap();
        let stale_url = stale.url().await;
        let fresh_url = fresh.url().await;
        let client = Client::default();
        client
            .add_relay(stale_url.clone())
            .and_connect()
            .await
            .unwrap();
        client
            .add_relay(fresh_url.clone())
            .and_connect()
            .await
            .unwrap();

        let keys = Keys::generate();
        let version = |content: &str, created_at: u64| {
            // An addressable event is only valid with its `d` tag: a
            // relay rejects one without it.
            EventBuilder::new(Kind::Custom(30078), content)
                .tags([Tag::identifier("nostr.blue/test")])
                .custom_created_at(Timestamp::from(created_at))
                .finalize(&keys)
                .unwrap()
        };
        let older = version("older", 1_700_000_000);
        let newer = version("newer", 1_700_000_100);
        // Only the stale relay ever saw the older version, and only the
        // fresh relay the replacement (an addressable event replaces the
        // older version on a relay that sees both).
        for (event, url) in [(&older, &stale_url), (&newer, &fresh_url)] {
            let sent = client.send_event(event).to(vec![url.clone()]).await.unwrap();
            assert_eq!(sent.success.len(), 1, "the relay must accept the fixture event");
        }

        let filter = Filter::new()
            .author(keys.public_key())
            .kind(Kind::Custom(30078))
            .identifier("nostr.blue/test")
            .limit(1);
        let got = fetch_newest_with_quorum(&client, filter, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(
            got.as_ref().map(|e| e.content.as_str()),
            Some("newer"),
            "the newest version must win across relays"
        );
        // Every reached relay answered (two of two): both REQs are closed.
        for url in [&stale_url, &fresh_url] {
            let handle = client.relays().await.get(url).cloned().unwrap();
            assert_eq!(handle.subscriptions().await.len(), 0, "REQ closed on {url}");
        }
    }
}

// ---- Newest replaceable event: exit policy (pure helpers) ----

mod newest_replaceable {
    use super::super::{newest_quorum_reached, newest_quorum_threshold,
                       NEWEST_MIN_COLLECT_WINDOW};
    use std::time::Duration;

    const AT_FLOOR: Duration = NEWEST_MIN_COLLECT_WINDOW;
    const BEFORE_FLOOR: Duration = Duration::from_millis(100);

    #[test]
    fn three_fast_empty_relays_do_not_end_the_fetch() {
        // 10 relays reached, threshold 3. Three EOSE within 100 ms must NOT
        // end the fetch (the relay holding the newest version may still
        // answer)...
        assert!(!newest_quorum_reached(3, 10, BEFORE_FLOOR));
        // ...but the same quorum does once the min-collect window elapsed.
        assert!(newest_quorum_reached(3, 10, AT_FLOOR));
    }

    #[test]
    fn every_relay_answering_ends_immediately() {
        // Nothing left to wait for — the floor does not apply.
        assert!(newest_quorum_reached(10, 10, BEFORE_FLOOR));
        assert!(newest_quorum_reached(1, 1, Duration::ZERO));
    }

    #[test]
    fn quorum_below_the_floor_never_ends_even_after_the_window() {
        // 2 of 10 answered after 5s: below the floor of
        // NEWEST_MIN_EOSE_RELAYS.
        assert!(!newest_quorum_reached(2, 10, Duration::from_secs(5)));
        // Two relays reached, one answered: the policy threshold would
        // be 2, and the floor keeps a single relay from ever being a
        // quorum.
        assert!(!newest_quorum_reached(1, 2, Duration::from_secs(5)));
    }

    #[test]
    fn zero_reached_never_quorums() {
        assert!(!newest_quorum_reached(0, 0, Duration::from_secs(5)));
    }

    #[test]
    fn threshold_follows_the_unified_liveness_policy() {
        assert_eq!(newest_quorum_threshold(10), 3);
        assert_eq!(newest_quorum_threshold(100), 30);
        assert_eq!(newest_quorum_threshold(2), 2);
        assert_eq!(newest_quorum_threshold(1), 1);
    }

    /// The two collectors deliberately disagree: a first event must not
    /// end a newest-version fetch on its own.
    #[test]
    fn an_event_does_not_short_circuit_the_newest_fetch() {
        // `quorum_break` (the everything-fetch) stops at the first event
        // once floored; the newest-version policy has no event arm at all.
        use super::super::{quorum_break, NEWEST_MIN_EOSE_RELAYS};
        assert!(quorum_break(3, 10, 3, true, true, 0));
        let _ = NEWEST_MIN_EOSE_RELAYS;
        // Same shape for the newest fetch: 3 of 10 answered inside the
        // window → keep collecting, whatever has arrived.
        assert!(!newest_quorum_reached(3, 10, BEFORE_FLOOR));
    }
}

// ---- The one cancellation guard both collectors share ----

mod unsubscribe_guard {
    use super::super::UnsubscribeOnDrop;
    use nostr_sdk::client::Client;
    use nostr_sdk::prelude::SubscriptionId;

    #[test]
    fn is_armed_until_the_owner_disarms_it() {
        // Only the armed state is observable without a relay (an armed
        // drop schedules a CLOSE via `spawn_detached`); what matters is
        // that the happy-path `disarm` leaves nothing for `drop` to do,
        // and that a guard starts armed.
        let client = Client::new();
        let guard = UnsubscribeOnDrop::new(&client, SubscriptionId::new("probe"));
        assert!(guard.armed());
        let mut guard = guard;
        guard.disarm();
        assert!(!guard.armed());
        drop(guard); // disarmed: nothing scheduled
    }
}

mod count_backfill_targeting {
    use super::super::intersect_ranked_with_connected;
    use std::collections::HashSet;

    fn set(urls: &[&str]) -> HashSet<String> {
        urls.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn preserves_rank_order_and_drops_unconnected() {
        let ranked = vec![
            "wss://a.example".to_string(),
            "wss://b.example".to_string(),
            "wss://c.example".to_string(),
        ];
        // b and c are connected; a (top-ranked) is not in the pool.
        let connected = set(&["wss://b.example", "wss://c.example"]);
        let got = intersect_ranked_with_connected(&ranked, &connected, 3);
        assert_eq!(
            got,
            vec!["wss://b.example".to_string(), "wss://c.example".to_string()]
        );
    }

    #[test]
    fn caps_at_max() {
        let ranked: Vec<String> = (1..=5)
            .map(|i| format!("wss://relay{i}.example"))
            .collect();
        let connected: HashSet<String> = ranked.iter().cloned().collect();
        let got = intersect_ranked_with_connected(&ranked, &connected, 3);
        assert_eq!(got.len(), 3);
        // Rank order: the first three ranked candidates win.
        assert_eq!(got[0], "wss://relay1.example");
        assert_eq!(got[2], "wss://relay3.example");
    }

    #[test]
    fn empty_inputs_yield_empty() {
        assert!(intersect_ranked_with_connected(&[], &set(&["wss://x"]), 3).is_empty());
        assert!(intersect_ranked_with_connected(
            &["wss://x".to_string()],
            &HashSet::new(),
            3
        )
        .is_empty());
        // max == 0 selects nothing.
        assert!(intersect_ranked_with_connected(
            &["wss://x".to_string()],
            &set(&["wss://x"]),
            0
        )
        .is_empty());
    }
}
