//! Local per-account 2-hop Web-of-Trust index, NIP-85 Trusted Assertion overlay,
//! and follow-authored NIP-56 report index.
//!
//! Built strictly from locally cached kind-3 contact lists, kind-10040/30382
//! NIP-85 assertions, and kind-1984 reports authored by direct follows — zero
//! third-party tracking API calls required.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use nostr::event::{Event, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_protocol::nip85::{
    self, KIND_TRUSTED_PROVIDERS, KIND_USER_ASSERTION, TrustedProvider,
};
use std::collections::{HashMap, HashSet};
use std::sync::{OnceLock, RwLock};

/// A follow-authored NIP-56 report recorded against an event or pubkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowReport {
    pub reporter_pubkey: String,
    pub report_type: String,
}

#[derive(Clone, Debug, Default)]
struct WotIndex {
    self_pubkey: Option<String>,
    /// Direct follows (hop 1).
    follows: HashSet<String>,
    /// Second-hop follows -> number of distinct direct follows who follow them.
    second_hop_counts: HashMap<String, u32>,
    /// NIP-85 trusted providers declared in user's kind-10040.
    trusted_providers: Vec<TrustedProvider>,
    /// NIP-85 user rank assertions (0..=100) from trusted providers: `target_pubkey -> rank`.
    nip85_user_ranks: HashMap<String, u8>,
    /// Follow-authored NIP-56 reports indexed by target event hex id.
    event_reports: HashMap<String, Vec<FollowReport>>,
    /// Follow-authored NIP-56 reports indexed by target pubkey hex.
    pubkey_reports: HashMap<String, Vec<FollowReport>>,
}

impl WotIndex {
    fn distance(&self, pubkey_hex: &str) -> Option<u8> {
        if self.self_pubkey.as_deref() == Some(pubkey_hex) {
            return Some(0);
        }
        if self.follows.contains(pubkey_hex) {
            return Some(1);
        }
        if self.second_hop_counts.contains_key(pubkey_hex) {
            return Some(2);
        }
        None
    }

    fn score(&self, pubkey_hex: &str) -> u8 {
        let local = match self.distance(pubkey_hex) {
            Some(0) => 100,
            Some(1) => 85,
            Some(2) => {
                let mutuals = *self.second_hop_counts.get(pubkey_hex).unwrap_or(&1);
                (25 + mutuals.min(10) * 5).min(75) as u8
            }
            _ => 0,
        };
        if let Some(&provider_rank) = self.nip85_user_ranks.get(pubkey_hex) {
            if local == 0 {
                provider_rank
            } else {
                // Blend local graph (70%) + trusted NIP-85 assertion (30%).
                (((local as u16) * 7 + (provider_rank as u16) * 3) / 10).min(100) as u8
            }
        } else {
            local
        }
    }

    fn is_known(&self, pubkey_hex: &str) -> bool {
        self.distance(pubkey_hex).is_some()
            || self
                .nip85_user_ranks
                .get(pubkey_hex)
                .is_some_and(|&rank| rank >= 25)
    }

    fn ingest_follow_contacts(&mut self, follow_contacts: &[Event]) {
        self.second_hop_counts.clear();
        // Kind 3 is replaceable: keep only the newest contact list per follow
        // author so stale snapshots cannot inflate 2nd-hop counts.
        let mut newest_by_author: HashMap<String, &Event> = HashMap::new();
        for ev in follow_contacts {
            let author = ev.pubkey.to_hex();
            if !self.follows.contains(&author) {
                continue;
            }
            let replace = newest_by_author.get(&author).is_none_or(|cur| {
                ev.created_at > cur.created_at
                    || (ev.created_at == cur.created_at && ev.id < cur.id)
            });
            if replace {
                newest_by_author.insert(author, ev);
            }
        }
        for ev in newest_by_author.into_values() {
            let mut seen_in_list = HashSet::new();
            for pk in ev.tags.public_keys() {
                let hex = pk.to_hex();
                if self.self_pubkey.as_deref() == Some(hex.as_str()) || self.follows.contains(&hex)
                {
                    continue;
                }
                if seen_in_list.insert(hex.clone()) {
                    *self.second_hop_counts.entry(hex).or_insert(0) += 1;
                }
            }
        }
    }

    fn ingest_single_report(&mut self, ev: &Event) -> (Vec<String>, Vec<String>) {
        let mut touched_events = Vec::new();
        let mut touched_pubkeys = Vec::new();
        if ev.kind != Kind::Reporting {
            return (touched_events, touched_pubkeys);
        }
        let reporter = ev.pubkey.to_hex();
        let is_trusted_reporter = self.self_pubkey.as_deref() == Some(reporter.as_str())
            || self.follows.contains(&reporter);
        if !is_trusted_reporter {
            return (touched_events, touched_pubkeys);
        }
        // Per NIP-56, an event report carries an `e` tag alongside an
        // unmarked `p` tag identifying the reported note's author. Do not
        // misattribute an unmarked `p` tag on an event report as a separate
        // profile-level `"other"` report.
        let has_event_tag = ev.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("e")
                && s.get(1).is_some_and(|v| v.trim().len() == 64)
        });
        for tag in ev.tags.iter() {
            let slice = tag.as_slice();
            let Some(kind) = slice.first().map(String::as_str) else {
                continue;
            };
            let Some(target) = slice.get(1).map(|s| s.trim().to_ascii_lowercase()) else {
                continue;
            };
            let explicit_report_type = slice
                .get(2)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            match kind {
                "e" if target.len() == 64 => {
                    let report_type =
                        explicit_report_type.unwrap_or_else(|| "other".to_string());
                    let list = self.event_reports.entry(target.clone()).or_default();
                    if !list.iter().any(|r| r.reporter_pubkey == reporter) {
                        list.push(FollowReport {
                            reporter_pubkey: reporter.clone(),
                            report_type,
                        });
                        touched_events.push(target);
                    }
                }
                "p" if target.len() == 64 => {
                    if has_event_tag && explicit_report_type.is_none() {
                        continue;
                    }
                    let report_type =
                        explicit_report_type.unwrap_or_else(|| "other".to_string());
                    let list = self.pubkey_reports.entry(target.clone()).or_default();
                    if !list.iter().any(|r| r.reporter_pubkey == reporter) {
                        list.push(FollowReport {
                            reporter_pubkey: reporter.clone(),
                            report_type,
                        });
                        touched_pubkeys.push(target);
                    }
                }
                _ => {}
            }
        }
        (touched_events, touched_pubkeys)
    }

    fn ingest_follow_reports(&mut self, report_events: &[Event]) {
        self.event_reports.clear();
        self.pubkey_reports.clear();
        for ev in report_events {
            let _ = self.ingest_single_report(ev);
        }
    }

    fn ingest_user_assertions(&mut self, assertions: &[Event]) {
        let allowed_providers: HashSet<&str> = self
            .trusted_providers
            .iter()
            .filter(|p| p.assertion_kind == KIND_USER_ASSERTION && p.metric_tag == "rank")
            .map(|p| p.provider_pubkey.as_str())
            .collect();
        if allowed_providers.is_empty() {
            return;
        }
        // Track newest rank per `(target_pubkey, provider_pubkey)` using NIP-01
        // `(created_at, Reverse(event_id))` tiebreak and average across all
        // trusted providers rather than letting one provider overwrite others.
        let mut newest_per_provider: HashMap<(String, String), (u64, nostr::event::EventId, u8)> =
            HashMap::new();
        for ev in assertions {
            let Some(parsed) = nip85::parse_user_assertion(ev) else {
                continue;
            };
            if !allowed_providers.contains(parsed.provider_pubkey.as_str()) {
                continue;
            }
            let Some(rank) = parsed.rank else {
                continue;
            };
            let key = (parsed.target_pubkey, parsed.provider_pubkey);
            match newest_per_provider.entry(key) {
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert((parsed.created_at, ev.id, rank));
                }
                std::collections::hash_map::Entry::Occupied(mut o) => {
                    let (cur_ts, cur_id, _) = *o.get();
                    if parsed.created_at > cur_ts
                        || (parsed.created_at == cur_ts && ev.id < cur_id)
                    {
                        o.insert((parsed.created_at, ev.id, rank));
                    }
                }
            }
        }
        let mut sums: HashMap<String, (u32, u32)> = HashMap::new();
        for ((target, _provider), (_ts, _id, rank)) in newest_per_provider {
            let acc = sums.entry(target).or_insert((0, 0));
            acc.0 += u32::from(rank);
            acc.1 += 1;
        }
        self.nip85_user_ranks = sums
            .into_iter()
            .filter_map(|(k, (sum, cnt))| (cnt > 0).then(|| (k, (sum / cnt) as u8)))
            .collect();
    }
}

static WOT_INDEX: OnceLock<RwLock<WotIndex>> = OnceLock::new();

/// Monotonic version counter bumped whenever the local WoT / follow-report
/// index updates, so Dioxus views (e.g. `/dms` Known/Requests tabs) re-render.
pub static WOT_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

/// O(1) per-event reactive store of follow-authored NIP-56 event reports.
pub static WOT_EVENT_REPORTS: GlobalEntityStore<String, Vec<FollowReport>> =
    Global::new(|| EntityMap::new(2_048));

/// O(1) per-pubkey reactive store of follow-authored NIP-56 profile reports.
pub static WOT_PUBKEY_REPORTS: GlobalEntityStore<String, Vec<FollowReport>> =
    Global::new(|| EntityMap::new(2_048));

fn index() -> &'static RwLock<WotIndex> {
    WOT_INDEX.get_or_init(|| RwLock::new(WotIndex::default()))
}

fn sync_reports_to_registries(idx: &WotIndex) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let ev_store = WOT_EVENT_REPORTS.resolve();
    ev_store.clear_entries();
    for (k, v) in &idx.event_reports {
        ev_store.insert_entry(k.clone(), v.clone());
    }
    let pk_store = WOT_PUBKEY_REPORTS.resolve();
    pk_store.clear_entries();
    for (k, v) in &idx.pubkey_reports {
        pk_store.insert_entry(k.clone(), v.clone());
    }
}

/// Incrementally ingest a single live NIP-56 report event from `event_cache`
/// into `WOT_INDEX` and the O(1) per-key report registries.
pub fn ingest_live_report(event: &Event) {
    let (touched_events, touched_pubkeys, event_updates, pubkey_updates) = {
        let mut guard = index().write().unwrap_or_else(|e| e.into_inner());
        let (te, tp) = guard.ingest_single_report(event);
        let ev_up: Vec<(String, Vec<FollowReport>)> = te
            .iter()
            .filter_map(|k| guard.event_reports.get(k).map(|v| (k.clone(), v.clone())))
            .collect();
        let pk_up: Vec<(String, Vec<FollowReport>)> = tp
            .iter()
            .filter_map(|k| guard.pubkey_reports.get(k).map(|v| (k.clone(), v.clone())))
            .collect();
        (te, tp, ev_up, pk_up)
    };
    if touched_events.is_empty() && touched_pubkeys.is_empty() {
        return;
    }
    if dioxus_core::Runtime::try_current().is_some() {
        let ev_store = WOT_EVENT_REPORTS.resolve();
        for (k, v) in event_updates {
            ev_store.insert_entry(k, v);
        }
        let pk_store = WOT_PUBKEY_REPORTS.resolve();
        for (k, v) in pubkey_updates {
            pk_store.insert_entry(k, v);
        }
    }
}

/// Clear all per-account WoT, NIP-85, and follow-report state (called on logout).
pub fn clear_wot_state() {
    *index().write().unwrap_or_else(|e| e.into_inner()) = WotIndex::default();
    if dioxus_core::Runtime::try_current().is_some() {
        WOT_EVENT_REPORTS.resolve().clear_entries();
        WOT_PUBKEY_REPORTS.resolve().clear_entries();
        *WOT_VERSION.write() = 0;
    }
}

/// Return local hop distance (`0` = self, `1` = follow, `2` = 2nd-hop, `None` = out-of-network).
#[allow(dead_code)]
pub fn wot_distance(pubkey_hex: &str) -> Option<u8> {
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .distance(pubkey_hex)
}

/// Return blended local WoT + NIP-85 trust score in `0..=100`.
pub fn wot_score(pubkey_hex: &str) -> u8 {
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .score(pubkey_hex)
}

/// True if `pubkey_hex` is self, a direct follow, a 2nd-hop follow, or carries
/// a trusted NIP-85 user rank >= 25.
pub fn is_known_or_trusted(pubkey_hex: &str) -> bool {
    if nostr_client::is_following_cached(pubkey_hex) {
        return true;
    }
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .is_known(pubkey_hex)
}

/// Return follow-authored NIP-56 reports targeting `event_id_hex`.
/// Subscribes O(1) to this event's key in [`WOT_EVENT_REPORTS`] when called
/// inside a Dioxus reactive scope.
pub fn follow_reports_for_event(event_id_hex: &str) -> Vec<FollowReport> {
    let key = event_id_hex.to_ascii_lowercase();
    if dioxus_core::Runtime::try_current().is_some()
        && let Some(reports) = WOT_EVENT_REPORTS.resolve().get_tracked(&key) {
            return reports;
        }
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .event_reports
        .get(&key)
        .cloned()
        .unwrap_or_default()
}

/// Return follow-authored NIP-56 reports targeting `pubkey_hex`.
/// Subscribes O(1) to this pubkey's key in [`WOT_PUBKEY_REPORTS`] when called
/// inside a Dioxus reactive scope.
pub fn follow_reports_for_pubkey(pubkey_hex: &str) -> Vec<FollowReport> {
    let key = pubkey_hex.to_ascii_lowercase();
    if dioxus_core::Runtime::try_current().is_some()
        && let Some(reports) = WOT_PUBKEY_REPORTS.resolve().get_tracked(&key) {
            return reports;
        }
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .pubkey_reports
        .get(&key)
        .cloned()
        .unwrap_or_default()
}

/// Rebuild the local 2-hop WoT graph, NIP-85 assertions, and follow-authored
/// NIP-56 reports strictly from the local SDK database (zero relay spam).
pub async fn refresh_local_wot_from_db() {
    let session_gen = auth_store::session_generation();
    let Some(my_hex) = auth_store::get_pubkey() else {
        clear_wot_state();
        return;
    };
    let Ok(my_pk) = PublicKey::parse(&my_hex) else {
        return;
    };
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    let db = client.database();

    // 1. Load user's direct follows from cached kind-3 contact list, falling
    //    back to a single `fetch_contacts` lookup when the user landed directly
    //    on `/dms` or another deep-linked route before Home loaded contacts.
    let mut follows = HashSet::new();
    let mut follow_pks = Vec::new();
    let own_contacts_filter = Filter::new()
        .author(my_pk)
        .kind(Kind::ContactList)
        .limit(1);
    if let Ok(events) = db.query(own_contacts_filter).await
        && let Some(latest) = events.into_iter().max_by_key(|e| e.created_at) {
            for pk in latest.tags.public_keys() {
                let hex = pk.to_hex();
                if hex != my_hex && follows.insert(hex) {
                    follow_pks.push(pk);
                }
            }
        }
    if follows.is_empty()
        && let Ok(fetched) = nostr_client::fetch_contacts(my_hex.clone()).await {
            for hex in fetched {
                if hex != my_hex && follows.insert(hex.clone())
                    && let Ok(pk) = PublicKey::parse(&hex) {
                        follow_pks.push(pk);
                    }
            }
        }

    // 2. Load 2nd-hop kind-3 lists & kind-1984 reports authored by direct follows (local DB only).
    let mut second_hop_events = Vec::new();
    let mut report_events = Vec::new();
    if !follow_pks.is_empty() {
        let capped: Vec<PublicKey> = follow_pks.iter().take(300).copied().collect();
        let f_contacts = Filter::new()
            .authors(capped.clone())
            .kind(Kind::ContactList)
            .limit(300);
        if let Ok(events) = db.query(f_contacts).await {
            second_hop_events.extend(events);
        }
        let mut report_authors = capped;
        report_authors.push(my_pk);
        let f_reports = Filter::new()
            .authors(report_authors)
            .kind(Kind::Reporting)
            .limit(500);
        if let Ok(events) = db.query(f_reports).await {
            report_events.extend(events);
        }
    }

    // 3. Load user's NIP-85 kind-10040 provider list & kind-30382 assertions
    //    (local DB first, falling back to a bounded relay fetch when absent).
    let mut providers = Vec::new();
    let f_providers = Filter::new()
        .author(my_pk)
        .kind(Kind::Custom(KIND_TRUSTED_PROVIDERS))
        .limit(5);
    let mut latest_10040: Option<Event> = db
        .query(f_providers.clone())
        .await
        .ok()
        .and_then(|events| {
            events
                .into_iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
        });
    if latest_10040.is_none()
        && let Ok(events) = nostr_client::fetch(f_providers, nostr_client::FetchProfile::Fast).await
    {
        latest_10040 = events
            .into_iter()
            .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)));
    }
    if let Some(latest) = latest_10040 {
        providers = nip85::parse_trusted_providers(latest.tags.as_slice());
        // Decrypt NIP-44 private kind-10040 provider delegations when present.
        if !latest.content.trim().is_empty()
            && let Some(signer) = crate::stores::signer::CURRENT_SIGNER.peek().clone()
            && let Ok(plaintext) = signer
                .as_nostr_signer()
                .nip44_decrypt(&my_pk, &latest.content)
                .await
        {
            let private_tags = nip85::parse_private_kind_10040_tags(&plaintext);
            for p in nip85::parse_trusted_providers(&private_tags) {
                if !providers.contains(&p) {
                    providers.push(p);
                }
            }
        }
    }
    let mut user_assertions = Vec::new();
    let mut seen_assertion_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let provider_pks: Vec<PublicKey> = providers
        .iter()
        .filter(|p| p.assertion_kind == KIND_USER_ASSERTION)
        .filter_map(|p| PublicKey::parse(&p.provider_pubkey).ok())
        .collect();
    if !provider_pks.is_empty() {
        let f_assertions = Filter::new()
            .authors(provider_pks)
            .kind(Kind::Custom(KIND_USER_ASSERTION))
            .limit(1000);
        if let Ok(events) = db.query(f_assertions.clone()).await {
            for ev in events {
                if seen_assertion_ids.insert(ev.id) {
                    user_assertions.push(ev);
                }
            }
        }
        if user_assertions.is_empty() {
            // Query provider `relay_hint`s (via guarded GOSSIP ephemeral relays)
            // alongside `FetchTarget::Auto`.
            let mut hint_urls: Vec<String> = Vec::new();
            for p in providers
                .iter()
                .filter(|p| p.assertion_kind == KIND_USER_ASSERTION)
            {
                if let Some(ref hint) = p.relay_hint {
                    let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(hint);
                    if crate::stores::relay::coverage::is_connectable_relay_url(&upgraded)
                        && !hint_urls.contains(&upgraded)
                    {
                        hint_urls.push(upgraded);
                        if hint_urls.len() >= 6 {
                            break;
                        }
                    }
                }
            }
            if !hint_urls.is_empty() {
                let ephemeral =
                    crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
                        &client, &hint_urls,
                    )
                    .await;
                let targets: Vec<_> = ephemeral
                    .connected
                    .iter()
                    .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
                    .map(|u| (u, vec![f_assertions.clone()]))
                    .collect();
                if !targets.is_empty()
                    && let Ok(events) = nostr_client::fetch_with_client(
                        &client,
                        nostr_client::FetchTarget::Targeted(targets),
                        nostr_client::FetchProfile::Ui,
                    )
                    .await
                {
                    for ev in events {
                        if seen_assertion_ids.insert(ev.id) {
                            user_assertions.push(ev);
                        }
                    }
                }
                drop(ephemeral);
            }
            if let Ok(events) =
                nostr_client::fetch(f_assertions, nostr_client::FetchProfile::Ui).await
            {
                for ev in events {
                    if seen_assertion_ids.insert(ev.id) {
                        user_assertions.push(ev);
                    }
                }
            }
        }
    }

    if !auth_store::session_current(session_gen) {
        return;
    }

    let mut next = WotIndex {
        self_pubkey: Some(my_hex),
        follows,
        trusted_providers: providers,
        ..Default::default()
    };
    next.ingest_follow_contacts(&second_hop_events);
    next.ingest_follow_reports(&report_events);
    next.ingest_user_assertions(&user_assertions);
    sync_reports_to_registries(&next);
    *index().write().unwrap_or_else(|e| e.into_inner()) = next;
    let next_ver = WOT_VERSION.peek().wrapping_add(1);
    *WOT_VERSION.write() = next_ver;
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    #[test]
    fn computes_two_hop_wot_and_filters_reports_to_follows_only() {
        let me = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let stranger = Keys::generate();
        let target_eid = "c".repeat(64);

        let mut idx = WotIndex {
            self_pubkey: Some(me.public_key().to_hex()),
            follows: HashSet::from([alice.public_key().to_hex()]),
            ..Default::default()
        };

        // Alice follows Bob -> Bob becomes hop 2.
        let alice_contacts = EventBuilder::new(Kind::ContactList, "")
            .tags(vec![Tag::public_key(bob.public_key())])
            .finalize(&alice)
            .unwrap();
        idx.ingest_follow_contacts(&[alice_contacts]);

        assert_eq!(idx.distance(&me.public_key().to_hex()), Some(0));
        assert_eq!(idx.distance(&alice.public_key().to_hex()), Some(1));
        assert_eq!(idx.distance(&bob.public_key().to_hex()), Some(2));
        assert_eq!(idx.distance(&stranger.public_key().to_hex()), None);
        assert!(idx.is_known(&bob.public_key().to_hex()));
        assert!(!idx.is_known(&stranger.public_key().to_hex()));

        // Alice (followed) reports target_eid -> recorded; stranger's report -> ignored.
        let alice_report = EventBuilder::new(Kind::Reporting, "")
            .tags(vec![Tag::custom(
                "e",
                vec![target_eid.clone(), "spam".to_string()],
            )])
            .finalize(&alice)
            .unwrap();
        let stranger_report = EventBuilder::new(Kind::Reporting, "")
            .tags(vec![Tag::custom(
                "e",
                vec![target_eid.clone(), "impersonation".to_string()],
            )])
            .finalize(&stranger)
            .unwrap();
        idx.ingest_follow_reports(&[alice_report, stranger_report]);

        let reports = idx.event_reports.get(&target_eid).expect("report recorded");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].reporter_pubkey, alice.public_key().to_hex());
        assert_eq!(reports[0].report_type, "spam");
    }

    #[test]
    fn ingest_user_assertions_tiebreaks_same_timestamp_by_lowest_event_id() {
        let provider = Keys::generate();
        let target = Keys::generate();
        let ts = nostr::types::Timestamp::from(1_700_000_000);

        let a1 = EventBuilder::new(Kind::Custom(KIND_USER_ASSERTION), "")
            .custom_created_at(ts)
            .tags(vec![
                Tag::identifier(target.public_key().to_hex()),
                Tag::custom("rank", ["20"]),
            ])
            .finalize(&provider)
            .unwrap();
        let a2 = EventBuilder::new(Kind::Custom(KIND_USER_ASSERTION), "")
            .custom_created_at(ts)
            .tags(vec![
                Tag::identifier(target.public_key().to_hex()),
                Tag::custom("rank", ["90"]),
            ])
            .finalize(&provider)
            .unwrap();
        let expected_rank = if a1.id < a2.id { 20u8 } else { 90u8 };

        let make_idx = || WotIndex {
            trusted_providers: vec![TrustedProvider {
                assertion_kind: KIND_USER_ASSERTION,
                metric_tag: "rank".to_string(),
                provider_pubkey: provider.public_key().to_hex(),
                relay_hint: None,
            }],
            ..Default::default()
        };

        let mut idx1 = make_idx();
        idx1.ingest_user_assertions(&[a1.clone(), a2.clone()]);
        let mut idx2 = make_idx();
        idx2.ingest_user_assertions(&[a2, a1]);
        assert_eq!(
            idx1.nip85_user_ranks.get(&target.public_key().to_hex()),
            Some(&expected_rank)
        );
        assert_eq!(idx1.nip85_user_ranks, idx2.nip85_user_ranks);
    }
}
