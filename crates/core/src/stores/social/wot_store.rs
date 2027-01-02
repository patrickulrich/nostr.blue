//! Local per-account 2-hop Web-of-Trust index, NIP-85 Trusted Assertion overlay,
//! and follow-authored NIP-56 report index.
//!
//! Built from locally cached kind-3 contact lists (with bounded, gossip-storm-free
//! background relay hydration), kind-10040/30382 NIP-85 signed assertions
//! (including on-demand targeted profile lookup), and kind-1984 reports authored
//! by direct follows.

use nostrblue_protocol::CompactSortExt;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use nostr::event::{Event, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::types::Timestamp;
use nostrblue_protocol::nip85::{
    self, KIND_TRUSTED_PROVIDERS, KIND_USER_ASSERTION, TrustedProvider, UserAssertion,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

/// Guardrail: massive direct follow lists lose WoT signal and bloat 2nd-hop memory.
/// Above this threshold we skip 2nd-hop expansion and rely on direct follows + NIP-85.
pub const MAX_FOLLOWS: usize = 2_500;

/// Guardrail: cap p-tags ingested from any single follow's kind-3 event to bound
/// CPU and memory against hostile mega-contact lists.
pub const MAX_FOLLOWS_PER_EVENT: usize = 2_000;

/// Maximum distinct mutual-follower pubkeys stored per target for avatar stacks.
const MAX_STORED_MUTUALS_PER_TARGET: usize = 64;

/// Maximum direct follows queried during a background Phase-2 relay hydration pass.
const MAX_RELAY_HYDRATE_FOLLOWS: usize = 450;

/// Authors per chunk when fetching follow kind-3 / kind-1984 events.
const RELAY_HYDRATE_CHUNK_SIZE: usize = 150;

/// Minimum interval (seconds) between automatic background WoT relay hydrations.
const RELAY_HYDRATE_COOLDOWN_SECS: u64 = 30 * 60;

/// Lookback window (seconds) for follow-authored NIP-56 report hydration (90 days).
const FOLLOW_REPORTS_LOOKBACK_SECS: u64 = 90 * 86_400;

/// A follow-authored NIP-56 report recorded against an event or pubkey.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowReport {
    pub reporter_pubkey: String,
    pub report_type: String,
}

/// Merged NIP-85 Kind `30382` assertion metrics across all trusted providers for one target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Nip85UserSummary {
    pub rank: Option<u8>,
    pub followers: Option<u64>,
    pub first_created_at: Option<u64>,
    pub reports_cnt_recd: Option<u64>,
    pub provider_count: u16,
    pub last_updated_at: u64,
}

/// Unified Web-of-Trust classification for a pubkey from the active viewer's perspective.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustVerdict {
    /// Viewer is logged out or has neither follows nor NIP-85 providers configured.
    /// Callers MUST NOT label anyone "Outside network" or hide content while inactive.
    Inactive,
    SelfUser,
    DirectFollow {
        mutual_count: u32,
        nip85_rank: Option<u8>,
    },
    SecondHop {
        mutual_count: u32,
        score: u8,
        nip85_rank: Option<u8>,
    },
    Nip85Trusted {
        rank: u8,
    },
    BelowThreshold {
        rank: u8,
    },
    OutsideNetwork,
}

impl TrustVerdict {
    /// `None` when inactive, `Some(true)` when in network, `Some(false)` when outside.
    pub fn is_known(&self) -> Option<bool> {
        match self {
            Self::Inactive => None,
            Self::SelfUser
            | Self::DirectFollow { .. }
            | Self::SecondHop { .. }
            | Self::Nip85Trusted { .. } => Some(true),
            Self::BelowThreshold { .. } | Self::OutsideNetwork => Some(false),
        }
    }

    #[cfg(test)]
    pub fn is_outside(&self) -> bool {
        self.is_known() == Some(false)
    }

    pub fn is_active(&self) -> bool {
        !matches!(self, Self::Inactive)
    }
}

/// Per-pubkey O(1) reactive Web-of-Trust snapshot stored in [`WOT_TRUST_REGISTRY`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WotTrustSnapshot {
    /// Local hop distance: `0` = self, `1` = direct follow, `2` = 2nd-hop, `None` = out of local graph.
    pub distance: Option<u8>,
    /// Blended local + NIP-85 score (`0..=100`).
    pub score: u8,
    /// Number of direct follows who also follow this pubkey.
    pub mutual_count: u32,
    /// Up to 5 sample direct-follow pubkeys who follow this pubkey (for avatar stacks).
    pub mutual_sample: Vec<String>,
    /// Merged NIP-85 Kind `30382` assertion metrics from user-trusted providers, if any.
    pub nip85: Option<Nip85UserSummary>,
    /// Whether the active viewer has an active WoT graph (follows or NIP-85 providers).
    pub active_graph: bool,
}

impl WotTrustSnapshot {
    pub fn verdict(&self, min_score: u8) -> TrustVerdict {
        if !self.active_graph {
            return TrustVerdict::Inactive;
        }
        let nip85_rank = self.nip85.as_ref().and_then(|n| n.rank);
        match self.distance {
            Some(0) => TrustVerdict::SelfUser,
            Some(1) => TrustVerdict::DirectFollow {
                mutual_count: self.mutual_count,
                nip85_rank,
            },
            Some(2) => {
                // Respect explicit NIP-85 rank == 0 assertions and `min_score`
                // on 2nd-hop follows rather than blindly overriding them.
                if nip85_rank == Some(0) {
                    TrustVerdict::BelowThreshold { rank: 0 }
                } else if self.score < min_score {
                    TrustVerdict::BelowThreshold {
                        rank: nip85_rank.unwrap_or(self.score),
                    }
                } else {
                    TrustVerdict::SecondHop {
                        mutual_count: self.mutual_count,
                        score: self.score,
                        nip85_rank,
                    }
                }
            }
            _ => match nip85_rank {
                Some(rank) if rank >= min_score => TrustVerdict::Nip85Trusted { rank },
                Some(rank) => TrustVerdict::BelowThreshold { rank },
                None => TrustVerdict::OutsideNetwork,
            },
        }
    }
}

#[derive(Clone, Debug, Default)]
struct WotIndex {
    self_pubkey: Option<String>,
    /// Direct follows (hop 1).
    follows: HashSet<String>,
    /// Total distinct direct follows who follow each target pubkey (covers both 1st- and 2nd-hop targets).
    followed_by_counts: HashMap<String, u32>,
    /// Bounded sample of direct-follow pubkeys who follow each target pubkey.
    followed_by_sample: HashMap<String, Vec<String>>,
    /// Newest kind-3 event timestamp already ingested per direct-follow author (for incremental merges).
    ingested_follow_lists: HashMap<String, (u64, nostr::event::EventId)>,
    /// NIP-85 trusted providers declared in user's kind-10040.
    trusted_providers: Vec<TrustedProvider>,
    /// Raw newest kind-30382 assertion per `(target_pubkey, provider_pubkey)`.
    nip85_raw: HashMap<(String, String), (u64, nostr::event::EventId, UserAssertion)>,
    /// Merged NIP-85 user assertion summary per `target_pubkey`.
    nip85_user_summaries: HashMap<String, Nip85UserSummary>,
    /// Follow-authored NIP-56 reports indexed by target event hex id.
    event_reports: HashMap<String, Vec<FollowReport>>,
    /// Follow-authored NIP-56 reports indexed by target pubkey hex.
    pubkey_reports: HashMap<String, Vec<FollowReport>>,
}

impl WotIndex {
    fn is_graph_active(&self) -> bool {
        self.self_pubkey.is_some()
            && (!self.follows.is_empty()
                || self
                    .trusted_providers
                    .iter()
                    .any(|p| p.assertion_kind == KIND_USER_ASSERTION))
    }

    fn distance(&self, pubkey_hex: &str) -> Option<u8> {
        if self.self_pubkey.as_deref() == Some(pubkey_hex) {
            return Some(0);
        }
        if self.follows.contains(pubkey_hex) {
            return Some(1);
        }
        if self.followed_by_counts.contains_key(pubkey_hex) {
            return Some(2);
        }
        None
    }

    fn score(&self, pubkey_hex: &str) -> u8 {
        let local = match self.distance(pubkey_hex) {
            Some(0) => 100,
            Some(1) => 85,
            Some(2) => {
                let mutuals = *self.followed_by_counts.get(pubkey_hex).unwrap_or(&1);
                (25 + mutuals.min(10) * 5).min(75) as u8
            }
            _ => 0,
        };
        let provider_rank = self
            .nip85_user_summaries
            .get(pubkey_hex)
            .and_then(|s| s.rank);
        if let Some(rank) = provider_rank {
            if local == 0 {
                rank
            } else {
                // Blend local graph (70%) + trusted NIP-85 assertion (30%).
                (((local as u16) * 7 + (rank as u16) * 3) / 10).min(100) as u8
            }
        } else {
            local
        }
    }

    fn is_known(&self, pubkey_hex: &str, min_score: u8) -> bool {
        let nip85_rank = self
            .nip85_user_summaries
            .get(pubkey_hex)
            .and_then(|s| s.rank);
        match self.distance(pubkey_hex) {
            Some(0 | 1) => true,
            Some(2) => {
                if nip85_rank == Some(0) {
                    return false;
                }
                self.score(pubkey_hex) >= min_score
            }
            _ => nip85_rank.is_some_and(|rank| rank >= min_score),
        }
    }

    fn mutual_followers_of(&self, pubkey_hex: &str, limit: usize) -> (Vec<String>, usize) {
        let total = *self.followed_by_counts.get(pubkey_hex).unwrap_or(&0) as usize;
        if total == 0 || limit == 0 {
            return (Vec::new(), total);
        }
        let sample = self
            .followed_by_sample
            .get(pubkey_hex)
            .map(|v| v.iter().take(limit).cloned().collect())
            .unwrap_or_default();
        (sample, total)
    }

    fn snapshot_for(&self, pubkey_hex: &str) -> WotTrustSnapshot {
        let mutual_count = *self.followed_by_counts.get(pubkey_hex).unwrap_or(&0);
        let mutual_sample = self
            .followed_by_sample
            .get(pubkey_hex)
            .map(|v| v.iter().take(5).cloned().collect())
            .unwrap_or_default();
        WotTrustSnapshot {
            distance: self.distance(pubkey_hex),
            score: self.score(pubkey_hex),
            mutual_count,
            mutual_sample,
            nip85: self.nip85_user_summaries.get(pubkey_hex).cloned(),
            active_graph: self.is_graph_active(),
        }
    }

    fn ingest_follow_contacts(&mut self, follow_contacts: &[Event]) {
        self.followed_by_counts.clear();
        self.followed_by_sample.clear();
        self.ingested_follow_lists.clear();
        if self.follows.len() > MAX_FOLLOWS {
            return;
        }
        // Kind 3 is replaceable: keep only the newest contact list per follow
        // author so stale snapshots cannot inflate mutual counts.
        let mut newest_by_author: HashMap<String, &Event> = HashMap::new();
        for ev in follow_contacts {
            if ev.kind != Kind::ContactList {
                continue;
            }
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
        // Sort authors deterministically so avatar-stack samples are stable across reloads.
        let mut sorted: Vec<(String, &Event)> = newest_by_author.into_iter().collect();
        sorted.sort_compact_by(|a, b| a.0.cmp(&b.0));

        for (author, ev) in sorted {
            self.ingested_follow_lists
                .insert(author.clone(), (ev.created_at.as_secs(), ev.id));
            let mut seen_in_list = HashSet::new();
            let mut ingested_for_author = 0usize;
            for pk in ev.tags.public_keys() {
                if ingested_for_author >= MAX_FOLLOWS_PER_EVENT {
                    break;
                }
                let hex = pk.to_hex();
                if self.self_pubkey.as_deref() == Some(hex.as_str()) || hex == author {
                    continue;
                }
                if seen_in_list.insert(hex.clone()) {
                    ingested_for_author += 1;
                    *self.followed_by_counts.entry(hex.clone()).or_insert(0) += 1;
                    let sample = self.followed_by_sample.entry(hex).or_default();
                    if sample.len() < MAX_STORED_MUTUALS_PER_TARGET {
                        sample.push(author.clone());
                    }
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

    fn allowed_user_assertion_providers(&self) -> HashSet<&str> {
        self.trusted_providers
            .iter()
            .filter(|p| p.assertion_kind == KIND_USER_ASSERTION)
            .map(|p| p.provider_pubkey.as_str())
            .collect()
    }

    fn allowed_providers_for_metric(&self, metric: &str) -> HashSet<String> {
        self.trusted_providers
            .iter()
            .filter(|p| {
                p.assertion_kind == KIND_USER_ASSERTION
                    && (p.metric_tag == metric || p.metric_tag.is_empty())
            })
            .map(|p| p.provider_pubkey.clone())
            .collect()
    }

    fn merge_user_assertions(&mut self, assertions: &[Event]) -> HashSet<String> {
        let mut touched = HashSet::new();
        let allowed_all: HashSet<String> = self
            .allowed_user_assertion_providers()
            .into_iter()
            .map(str::to_string)
            .collect();
        if allowed_all.is_empty() {
            return touched;
        }
        for ev in assertions {
            let Some(parsed) = nip85::parse_user_assertion(ev) else {
                continue;
            };
            if !allowed_all.contains(&parsed.provider_pubkey) {
                continue;
            }
            let target = parsed.target_pubkey.clone();
            let key = (target.clone(), parsed.provider_pubkey.clone());
            let should_insert = match self.nip85_raw.get(&key) {
                None => true,
                Some((cur_ts, cur_id, _)) => {
                    parsed.created_at > *cur_ts
                        || (parsed.created_at == *cur_ts && ev.id < *cur_id)
                }
            };
            if should_insert {
                self.nip85_raw
                    .insert(key, (parsed.created_at, ev.id, parsed));
                touched.insert(target);
            }
        }
        if !touched.is_empty() {
            self.recompute_nip85_summaries(&touched);
        }
        touched
    }

    fn ingest_user_assertions(&mut self, assertions: &[Event]) {
        self.nip85_raw.clear();
        self.nip85_user_summaries.clear();
        let _ = self.merge_user_assertions(assertions);
    }

    fn recompute_nip85_summaries(&mut self, targets: &HashSet<String>) {
        let rank_providers = self.allowed_providers_for_metric("rank");
        let followers_providers = self.allowed_providers_for_metric("followers");
        let first_created_providers = self.allowed_providers_for_metric("first_created_at");
        let reports_providers = self.allowed_providers_for_metric("reports_cnt_recd");
        for target in targets {
            let mut rank_sum = 0u32;
            let mut rank_cnt = 0u32;
            let mut followers: Option<u64> = None;
            let mut first_created_at: Option<u64> = None;
            let mut reports_cnt_recd: Option<u64> = None;
            let mut provider_count = 0u16;
            let mut last_updated_at = 0u64;

            for ((t, provider), (ts, _id, parsed)) in &self.nip85_raw {
                if t != target {
                    continue;
                }
                let mut contributed = false;
                if rank_providers.contains(provider)
                    && let Some(r) = parsed.rank
                {
                    rank_sum += u32::from(r);
                    rank_cnt += 1;
                    contributed = true;
                }
                if followers_providers.contains(provider)
                    && let Some(f) = parsed.followers
                {
                    followers = Some(followers.map_or(f, |cur| cur.max(f)));
                    contributed = true;
                }
                if first_created_providers.contains(provider)
                    && let Some(fc) = parsed.first_created_at
                {
                    first_created_at = Some(first_created_at.map_or(fc, |cur| cur.min(fc)));
                    contributed = true;
                }
                if reports_providers.contains(provider)
                    && let Some(rc) = parsed.reports_cnt_recd
                {
                    reports_cnt_recd = Some(reports_cnt_recd.map_or(rc, |cur| cur.max(rc)));
                    contributed = true;
                }
                if contributed {
                    provider_count = provider_count.saturating_add(1);
                    last_updated_at = last_updated_at.max(*ts);
                }
            }
            if provider_count > 0 {
                self.nip85_user_summaries.insert(
                    target.clone(),
                    Nip85UserSummary {
                        rank: (rank_cnt > 0).then(|| (rank_sum / rank_cnt) as u8),
                        followers,
                        first_created_at,
                        reports_cnt_recd,
                        provider_count,
                        last_updated_at,
                    },
                );
            } else {
                self.nip85_user_summaries.remove(target);
            }
        }
    }
}

static WOT_INDEX: OnceLock<RwLock<WotIndex>> = OnceLock::new();
static LAST_RELAY_HYDRATE_SECS: AtomicU64 = AtomicU64::new(0);

/// Monotonic version counter bumped whenever the local WoT / follow-report
/// index updates, so Dioxus views (e.g. `/dms` Known/Requests tabs) re-render.
pub static WOT_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

/// O(1) per-pubkey reactive store of Web-of-Trust snapshots (distance, score,
/// mutual sample, and NIP-85 metrics). Preferred over `WOT_VERSION` in cards
/// and profile headers so single-profile updates never re-render unrelated items.
pub static WOT_TRUST_REGISTRY: GlobalEntityStore<String, WotTrustSnapshot> =
    Global::new(|| EntityMap::new(4_096));

/// O(1) per-event reactive store of follow-authored NIP-56 event reports.
pub static WOT_EVENT_REPORTS: GlobalEntityStore<String, Vec<FollowReport>> =
    Global::new(|| EntityMap::new(2_048));

/// O(1) per-pubkey reactive store of follow-authored NIP-56 profile reports.
pub static WOT_PUBKEY_REPORTS: GlobalEntityStore<String, Vec<FollowReport>> =
    Global::new(|| EntityMap::new(2_048));

fn index() -> &'static RwLock<WotIndex> {
    WOT_INDEX.get_or_init(|| RwLock::new(WotIndex::default()))
}

/// Configured minimum WoT score threshold (`SETTINGS.wot_min_score`, default 25).
pub fn configured_min_score() -> u8 {
    if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::ui::settings_store::SETTINGS
            .peek()
            .wot_min_score
    } else {
        25
    }
}

/// Summary statistics and 25-bucket score distribution over the active local
/// Web-of-Trust graph + cached NIP-85 assertions (powers the `/settings/trust`
/// live threshold histogram).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WotGraphSummary {
    pub active: bool,
    pub direct_follows: usize,
    pub second_hop_accounts: usize,
    pub nip85_providers: usize,
    pub nip85_scored_accounts: usize,
    /// 25 buckets spanning scores `0..=100` (each bucket holds 4 score points;
    /// bucket 24 holds `96..=100`).
    pub score_histogram: [u32; 25],
    pub total_scored_accounts: usize,
}

impl WotGraphSummary {
    /// Count of distinct accounts in the local/NIP-85 index whose score is `>= min_score`.
    pub fn count_at_least(&self, min_score: u8) -> u32 {
        let mut total = 0u32;
        for (idx, &count) in self.score_histogram.iter().enumerate() {
            let bucket_max = if idx == 24 {
                100u8
            } else {
                ((idx as u8) * 4).saturating_add(3)
            };
            if bucket_max >= min_score {
                total = total.saturating_add(count);
            }
        }
        total
    }
}

/// Snapshot the local WoT graph counts and score histogram for Settings UI.
pub fn trust_graph_summary() -> WotGraphSummary {
    if dioxus::core::Runtime::try_current().is_some() {
        let _ver = *WOT_VERSION.read();
    }
    let guard = index().read().unwrap_or_else(|e| e.into_inner());
    let mut summary = WotGraphSummary {
        active: guard.is_graph_active(),
        direct_follows: guard.follows.len(),
        second_hop_accounts: guard.followed_by_counts.len(),
        nip85_providers: guard.trusted_providers.len(),
        nip85_scored_accounts: guard.nip85_user_summaries.len(),
        score_histogram: [0; 25],
        total_scored_accounts: 0,
    };
    let mut seen: HashSet<&str> = HashSet::with_capacity(
        guard.follows.len()
            + guard.followed_by_counts.len()
            + guard.nip85_user_summaries.len(),
    );
    for pk in guard
        .follows
        .iter()
        .map(String::as_str)
        .chain(guard.followed_by_counts.keys().map(String::as_str))
        .chain(guard.nip85_user_summaries.keys().map(String::as_str))
    {
        if guard.self_pubkey.as_deref() == Some(pk) || !seen.insert(pk) {
            continue;
        }
        let s = guard.score(pk);
        if s == 0 {
            continue;
        }
        let bucket = usize::from(s / 4).min(24);
        summary.score_histogram[bucket] = summary.score_histogram[bucket].saturating_add(1);
        summary.total_scored_accounts = summary.total_scored_accounts.saturating_add(1);
    }
    summary
}

/// Notify reactive WoT consumers that `SETTINGS.wot_min_score` changed.
pub fn notify_threshold_changed() {
    invalidate_trust_registry();
    if dioxus::core::Runtime::try_current().is_some() {
        let next = WOT_VERSION.peek().wrapping_add(1);
        *WOT_VERSION.write() = next;
    }
}

fn sync_reports_to_registries(idx: &WotIndex) {
    if dioxus::core::Runtime::try_current().is_none() {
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

fn invalidate_trust_registry() {
    if dioxus::core::Runtime::try_current().is_some() {
        // Clearing dirties the root selector recursively so every mounted
        // `get_trust_snapshot_tracked` subscriber refreshes cleanly from the
        // new `WOT_INDEX` without storing 50k+ 2nd-hop entries in the LRU.
        WOT_TRUST_REGISTRY.resolve().clear_entries();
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
    if dioxus::core::Runtime::try_current().is_some() {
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
    LAST_RELAY_HYDRATE_SECS.store(0, Ordering::Release);
    *index().write().unwrap_or_else(|e| e.into_inner()) = WotIndex::default();
    if dioxus::core::Runtime::try_current().is_some() {
        WOT_TRUST_REGISTRY.resolve().clear_entries();
        WOT_EVENT_REPORTS.resolve().clear_entries();
        WOT_PUBKEY_REPORTS.resolve().clear_entries();
        *WOT_VERSION.write() = 0;
    }
}

/// Return blended local WoT + NIP-85 trust score in `0..=100`.
pub fn wot_score(pubkey_hex: &str) -> u8 {
    let key = pubkey_hex.to_ascii_lowercase();
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .score(&key)
}

/// Return up to `limit` sample direct-follow pubkeys who follow `pubkey_hex`
/// alongside the total count of direct follows who follow them.
pub fn mutual_followers_of(pubkey_hex: &str, limit: usize) -> (Vec<String>, usize) {
    let key = pubkey_hex.to_ascii_lowercase();
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .mutual_followers_of(&key, limit)
}

/// Return an O(1) reactive [`WotTrustSnapshot`] for `pubkey_hex`.
/// Subscribes strictly to `pubkey_hex`'s key in [`WOT_TRUST_REGISTRY`].
pub fn get_trust_snapshot_tracked(pubkey_hex: &str) -> WotTrustSnapshot {
    let key = pubkey_hex.to_ascii_lowercase();
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(snap) = WOT_TRUST_REGISTRY.resolve().get_tracked(&key)
    {
        return snap;
    }
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .snapshot_for(&key)
}

/// Return a non-reactive [`WotTrustSnapshot`] for `pubkey_hex`.
#[allow(dead_code)]
pub fn get_trust_snapshot(pubkey_hex: &str) -> WotTrustSnapshot {
    let key = pubkey_hex.to_ascii_lowercase();
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .snapshot_for(&key)
}

/// Evaluate the unified [`TrustVerdict`] for `pubkey_hex` using O(1) reactive tracking.
pub fn explain_trust_tracked(pubkey_hex: &str) -> TrustVerdict {
    let snap = get_trust_snapshot_tracked(pubkey_hex);
    snap.verdict(configured_min_score())
}

/// True if the active viewer has an active WoT graph (follows or NIP-85 providers).
pub fn is_wot_active() -> bool {
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .is_graph_active()
}

/// True if `pubkey_hex` is self, a direct follow, a 2nd-hop follow, or carries
/// a trusted NIP-85 user rank >= `configured_min_score()`.
pub fn is_known_or_trusted(pubkey_hex: &str) -> bool {
    let key = pubkey_hex.to_ascii_lowercase();
    if nostr_client::is_following_cached(&key) {
        return true;
    }
    let min_score = configured_min_score();
    index()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .is_known(&key, min_score)
}

/// Return follow-authored NIP-56 reports targeting `event_id_hex`.
/// Subscribes O(1) to this event's key in [`WOT_EVENT_REPORTS`] when called
/// inside a Dioxus reactive scope.
pub fn follow_reports_for_event(event_id_hex: &str) -> Vec<FollowReport> {
    let key = event_id_hex.to_ascii_lowercase();
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(reports) = WOT_EVENT_REPORTS.resolve().get_tracked(&key)
    {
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
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(reports) = WOT_PUBKEY_REPORTS.resolve().get_tracked(&key)
    {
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

/// Whether `kind` is an economic-cost zap event that should never be collapsed
/// as outside-network spam.
pub fn is_zap_exempt_kind(kind: Kind) -> bool {
    kind == Kind::ZapReceipt || kind == Kind::Custom(9321)
}

/// Grouped segment returned by [`group_outside_network_runs`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrustGroupedSegment<T> {
    /// Visible item (known author, self, vouched participant, zap, or already revealed).
    Visible(T),
    /// One or more consecutive items from outside-network authors collapsed into a single pill.
    CollapsedOutside(Vec<T>),
}

/// Group consecutive outside-network items into collapsible runs while preserving
/// order and exempting self, direct follows, vouched participants (e.g. thread OP /
/// profile host), already-revealed IDs, and zap events.
///
/// When `wot_active` is `false`, every item is returned as [`TrustGroupedSegment::Visible`].
#[allow(dead_code, clippy::too_many_arguments)]
pub fn group_outside_network_runs<T, FId, FAuthor, FKind, FOutside>(
    items: Vec<T>,
    wot_active: bool,
    revealed_ids: &HashSet<String>,
    vouched_pubkeys: &HashSet<String>,
    item_id: FId,
    item_author: FAuthor,
    item_kind: FKind,
    is_outside: FOutside,
) -> Vec<TrustGroupedSegment<T>>
where
    FId: Fn(&T) -> String,
    FAuthor: Fn(&T) -> String,
    FKind: Fn(&T) -> Kind,
    FOutside: Fn(&str) -> bool,
{
    if !wot_active {
        return items.into_iter().map(TrustGroupedSegment::Visible).collect();
    }
    let mut out = Vec::with_capacity(items.len());
    let mut run: Vec<T> = Vec::new();
    for item in items {
        let id = item_id(&item);
        let author = item_author(&item).to_ascii_lowercase();
        let exempt = revealed_ids.contains(&id)
            || vouched_pubkeys.contains(&author)
            || is_zap_exempt_kind(item_kind(&item));
        if !exempt && is_outside(&author) {
            run.push(item);
        } else {
            if !run.is_empty() {
                out.push(TrustGroupedSegment::CollapsedOutside(std::mem::take(
                    &mut run,
                )));
            }
            out.push(TrustGroupedSegment::Visible(item));
        }
    }
    if !run.is_empty() {
        out.push(TrustGroupedSegment::CollapsedOutside(run));
    }
    out
}

/// Rebuild the local 2-hop WoT graph, NIP-85 assertions, and follow-authored
/// NIP-56 reports strictly from the local SDK database (zero relay spam),
/// then schedule a bounded, gossip-storm-free Phase-2 relay hydration pass.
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
        && let Some(latest) = events.into_iter().max_by_key(|e| e.created_at)
    {
        for pk in latest.tags.public_keys() {
            let hex = pk.to_hex();
            if hex != my_hex && follows.insert(hex) {
                follow_pks.push(pk);
            }
        }
    }
    if follows.is_empty()
        && let Ok(fetched) = nostr_client::fetch_contacts(my_hex.clone()).await
    {
        for hex in fetched {
            if hex != my_hex
                && follows.insert(hex.clone())
                && let Ok(pk) = PublicKey::parse(&hex)
            {
                follow_pks.push(pk);
            }
        }
    }

    // 2. Load 2nd-hop kind-3 lists & kind-1984 reports authored by direct follows (local DB only).
    let mut second_hop_events = Vec::new();
    let mut report_events = Vec::new();
    if !follow_pks.is_empty() && follow_pks.len() <= MAX_FOLLOWS {
        let capped: Vec<PublicKey> = follow_pks.iter().take(MAX_RELAY_HYDRATE_FOLLOWS).copied().collect();
        let f_contacts = Filter::new()
            .authors(capped.clone())
            .kind(Kind::ContactList)
            .limit(capped.len());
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
    } else if !follow_pks.is_empty() {
        // Even above MAX_FOLLOWS, still ingest own + top-300 follow reports from local DB.
        let mut report_authors: Vec<PublicKey> = follow_pks.iter().take(300).copied().collect();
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
        {
            match signer
                .as_nostr_signer()
                .nip44_decrypt(&my_pk, &latest.content)
                .await
            {
                Ok(plaintext) => {
                    let private_tags = nip85::parse_private_kind_10040_tags(&plaintext);
                    for p in nip85::parse_trusted_providers(&private_tags) {
                        if !providers.contains(&p) {
                            providers.push(p);
                        }
                    }
                }
                Err(e) => {
                    log::warn!(
                        "Failed to decrypt private NIP-85 kind-10040 trusted providers: {e}"
                    );
                }
            }
        }
    }
    let mut user_assertions = Vec::new();
    let mut seen_assertion_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let mut seen_provider_pks: HashSet<PublicKey> = HashSet::new();
    let provider_pks: Vec<PublicKey> = providers
        .iter()
        .filter(|p| p.assertion_kind == KIND_USER_ASSERTION)
        .filter_map(|p| PublicKey::parse(&p.provider_pubkey).ok())
        .filter(|pk| seen_provider_pks.insert(*pk))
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
        // Always refresh kind-30382 assertions from relays (never let a single
        // stale DB row permanently suppress network updates).
        {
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
                ephemeral.cleanup().await;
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
    invalidate_trust_registry();
    if dioxus::core::Runtime::try_current().is_some() {
        WOT_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }

    // Trigger bounded, gossip-storm-free Phase-2 relay hydration in the background
    // so fresh logins and Web WASM sessions populate 2nd-hop mutuals & follow reports.
    crate::platform::spawn::spawn_forever_catch_unwind("wot_relay_hydrate", async move {
        hydrate_wot_from_relays(session_gen).await;
    });
}

/// Phase-2 background hydration of missing follow kind-3 contact lists and
/// recent follow-authored kind-1984 NIP-56 reports.
///
/// Uses chunked **DISCOVERY indexers** (`fetch_events_from_indexers`) +
/// **connected READ relays** (`fetch_events_from_connected_relays_background_with_client`),
/// deliberately bypassing gossip `FetchTarget::Auto` so 300+ follow authors never
/// trigger an ephemeral relay fan-out storm.
async fn hydrate_wot_from_relays(session_gen: u64) {
    if !auth_store::session_current(session_gen) {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    let prev = LAST_RELAY_HYDRATE_SECS.load(Ordering::Acquire);
    if prev > 0 && now.saturating_sub(prev) < RELAY_HYDRATE_COOLDOWN_SECS {
        return;
    }
    if LAST_RELAY_HYDRATE_SECS
        .compare_exchange(prev, now, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    crate::stores::relay::wait_for_user_relays(Duration::from_secs(10), "wot_relay_hydrate").await;
    if !auth_store::session_current(session_gen) {
        return;
    }
    let Some(client) = nostr_client::get_client() else {
        return;
    };

    let (my_hex, capped_follow_pks, missing_contact_pks, all_report_pks, skip_second_hop) = {
        let guard = index().read().unwrap_or_else(|e| e.into_inner());
        let Some(me) = guard.self_pubkey.clone() else {
            return;
        };
        let skip = guard.follows.len() > MAX_FOLLOWS;
        let mut sorted_follows: Vec<String> = guard.follows.iter().cloned().collect();
        sorted_follows.sort();
        let capped: Vec<String> = sorted_follows
            .into_iter()
            .take(MAX_RELAY_HYDRATE_FOLLOWS)
            .collect();
        let capped_pks: Vec<PublicKey> = capped
            .iter()
            .filter_map(|pk| PublicKey::from_hex(pk).ok())
            .collect();
        let missing: Vec<PublicKey> = if skip {
            Vec::new()
        } else {
            capped
                .iter()
                .filter(|pk| !guard.ingested_follow_lists.contains_key(*pk))
                .filter_map(|pk| PublicKey::from_hex(pk).ok())
                .collect()
        };
        let mut report_pks = capped_pks.clone();
        if let Ok(me_pk) = PublicKey::from_hex(&me) {
            report_pks.push(me_pk);
        }
        (me, capped_pks, missing, report_pks, skip)
    };

    let mut fetched_contacts_count = 0usize;
    let mut fetched_reports: Vec<Event> = Vec::new();

    // 1. Fetch missing follow kind-3 lists from DISCOVERY indexers + connected READ relays.
    if !skip_second_hop && !missing_contact_pks.is_empty() {
        for chunk in missing_contact_pks.chunks(RELAY_HYDRATE_CHUNK_SIZE) {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let filter = Filter::new()
                .authors(chunk.iter().copied())
                .kind(Kind::ContactList);
            let (idx_res, conn_res) = futures::join!(
                crate::stores::relay::nip65::fetch_events_from_indexers(
                    &client,
                    filter.clone(),
                    Duration::from_secs(6),
                ),
                nostr_client::fetch_events_from_connected_relays_background_with_client(
                    &client,
                    filter,
                    Duration::from_secs(6),
                ),
            );
            if let Ok(evts) = idx_res {
                fetched_contacts_count += evts.len();
            }
            if let Ok(evts) = conn_res {
                fetched_contacts_count += evts.len();
            }
        }
    }

    // 2. Fetch recent follow-authored kind-1984 reports from connected READ relays.
    if !all_report_pks.is_empty() {
        let since = Timestamp::from(now.saturating_sub(FOLLOW_REPORTS_LOOKBACK_SECS));
        for chunk in all_report_pks.chunks(RELAY_HYDRATE_CHUNK_SIZE) {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let filter = Filter::new()
                .authors(chunk.iter().copied())
                .kind(Kind::Reporting)
                .since(since)
                .limit(200);
            if let Ok(evts) =
                nostr_client::fetch_events_from_connected_relays_background_with_client(
                    &client,
                    filter,
                    Duration::from_secs(6),
                )
                .await
            {
                fetched_reports.extend(evts);
            }
        }
    }

    if !auth_store::session_current(session_gen) {
        return;
    }
    if fetched_contacts_count == 0 && fetched_reports.is_empty() {
        return;
    }

    // Re-read the full persisted kind-3 + kind-1984 set from the local SDK DB
    // (which already ingested all verified events fetched above) so newest-wins
    // folding is exact.
    let db = client.database();
    {
        let guard = index().read().unwrap_or_else(|e| e.into_inner());
        if guard.self_pubkey.as_deref() != Some(my_hex.as_str()) {
            return;
        }
    }
    let follow_pks = capped_follow_pks;
    let mut db_contacts = Vec::new();
    if !skip_second_hop && !follow_pks.is_empty() {
        let f_contacts = Filter::new()
            .authors(follow_pks.clone())
            .kind(Kind::ContactList)
            .limit(follow_pks.len());
        if let Ok(events) = db.query(f_contacts).await {
            db_contacts.extend(events);
        }
    }
    let mut db_reports = fetched_reports;
    if !all_report_pks.is_empty() {
        let f_reports = Filter::new()
            .authors(all_report_pks)
            .kind(Kind::Reporting)
            .limit(500);
        if let Ok(events) = db.query(f_reports).await {
            db_reports.extend(events);
        }
    }

    if !auth_store::session_current(session_gen) {
        return;
    }
    {
        let mut guard = index().write().unwrap_or_else(|e| e.into_inner());
        if guard.self_pubkey.as_deref() != Some(my_hex.as_str()) {
            return;
        }
        if !db_contacts.is_empty() {
            guard.ingest_follow_contacts(&db_contacts);
        }
        if !db_reports.is_empty() {
            guard.ingest_follow_reports(&db_reports);
        }
        sync_reports_to_registries(&guard);
    }
    invalidate_trust_registry();
    if dioxus::core::Runtime::try_current().is_some() {
        WOT_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }
}

/// On-demand targeted NIP-85 Kind `30382` assertion lookup for a specific profile.
///
/// Queries the local SDK DB first, then issues a single targeted REQ
/// (`Filter::new().kind(30382).authors(providers).identifier(pubkey_hex)`) to
/// the user's Kind-`10040` provider relay hints via guarded ephemeral relays.
/// Merges into `WOT_INDEX` and updates ONLY `pubkey_hex` in [`WOT_TRUST_REGISTRY`].
pub async fn fetch_user_assertion_for_pubkey(pubkey_hex: String) -> Option<Nip85UserSummary> {
    let target = pubkey_hex.trim().to_ascii_lowercase();
    if target.len() != 64 {
        return None;
    }
    let session_gen = auth_store::session_generation();
    let (provider_pks, hint_urls, existing) = {
        let guard = index().read().unwrap_or_else(|e| e.into_inner());
        let pks: Vec<PublicKey> = guard
            .trusted_providers
            .iter()
            .filter(|p| p.assertion_kind == KIND_USER_ASSERTION)
            .filter_map(|p| PublicKey::from_hex(&p.provider_pubkey).ok())
            .collect();
        let mut hints = Vec::new();
        for p in guard
            .trusted_providers
            .iter()
            .filter(|p| p.assertion_kind == KIND_USER_ASSERTION)
        {
            if let Some(ref hint) = p.relay_hint {
                let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(hint);
                if crate::stores::relay::coverage::is_connectable_relay_url(&upgraded)
                    && !hints.contains(&upgraded)
                {
                    hints.push(upgraded);
                    if hints.len() >= 4 {
                        break;
                    }
                }
            }
        }
        (pks, hints, guard.nip85_user_summaries.get(&target).cloned())
    };
    if provider_pks.is_empty() {
        return existing;
    }
    let Some(client) = nostr_client::get_client() else {
        return existing;
    };

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_USER_ASSERTION))
        .authors(provider_pks.clone())
        .identifier(target.clone())
        .limit(provider_pks.len().max(1));

    let mut fetched: Vec<Event> = Vec::new();
    let mut seen_ids: HashSet<nostr::event::EventId> = HashSet::new();

    if let Ok(db_events) = client.database().query(filter.clone()).await {
        for ev in db_events {
            if seen_ids.insert(ev.id) {
                fetched.push(ev);
            }
        }
    }

    if !hint_urls.is_empty() {
        let ephemeral =
            crate::stores::relay::coverage::connect_ephemeral_relays_guarded(&client, &hint_urls)
                .await;
        let targets: Vec<_> = ephemeral
            .connected
            .iter()
            .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
            .map(|u| (u, vec![filter.clone()]))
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
                if seen_ids.insert(ev.id) {
                    fetched.push(ev);
                }
            }
        }
        drop(ephemeral);
    }

    if fetched.is_empty()
        && let Ok(events) = nostr_client::fetch_events_from_connected_relays_background_with_client(
            &client,
            filter,
            Duration::from_secs(4),
        )
        .await
    {
        for ev in events {
            if seen_ids.insert(ev.id) {
                fetched.push(ev);
            }
        }
    }

    if !auth_store::session_current(session_gen) {
        return None;
    }

    let (summary, snap) = {
        let mut guard = index().write().unwrap_or_else(|e| e.into_inner());
        let touched = guard.merge_user_assertions(&fetched);
        let summary = guard.nip85_user_summaries.get(&target).cloned();
        let snap = if touched.contains(&target) {
            Some(guard.snapshot_for(&target))
        } else {
            None
        };
        (summary, snap)
    };

    if let Some(snap) = snap
        && dioxus::core::Runtime::try_current().is_some()
    {
        WOT_TRUST_REGISTRY.resolve().insert_entry(target, snap);
    }
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    #[test]
    fn computes_two_hop_wot_mutuals_and_filters_reports_to_follows_only() {
        let me = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let carol = Keys::generate();
        let stranger = Keys::generate();
        let target_eid = "c".repeat(64);

        let mut idx = WotIndex {
            self_pubkey: Some(me.public_key().to_hex()),
            follows: HashSet::from([alice.public_key().to_hex(), carol.public_key().to_hex()]),
            ..Default::default()
        };

        // Alice follows Bob (2nd-hop) AND Carol (1st-hop mutual).
        let alice_contacts = EventBuilder::new(Kind::ContactList, "")
            .tags(vec![
                Tag::public_key(bob.public_key()),
                Tag::public_key(carol.public_key()),
            ])
            .finalize(&alice)
            .unwrap();
        idx.ingest_follow_contacts(&[alice_contacts]);

        assert_eq!(idx.distance(&me.public_key().to_hex()), Some(0));
        assert_eq!(idx.distance(&alice.public_key().to_hex()), Some(1));
        assert_eq!(idx.distance(&carol.public_key().to_hex()), Some(1));
        assert_eq!(idx.distance(&bob.public_key().to_hex()), Some(2));
        assert_eq!(idx.distance(&stranger.public_key().to_hex()), None);
        assert!(idx.is_known(&bob.public_key().to_hex(), 25));
        assert!(!idx.is_known(&stranger.public_key().to_hex(), 25));

        // Mutual followers work for BOTH 2nd-hop (Bob) and 1st-hop (Carol).
        let (bob_mutuals, bob_total) = idx.mutual_followers_of(&bob.public_key().to_hex(), 3);
        assert_eq!(bob_total, 1);
        assert_eq!(bob_mutuals, vec![alice.public_key().to_hex()]);
        let (carol_mutuals, carol_total) = idx.mutual_followers_of(&carol.public_key().to_hex(), 3);
        assert_eq!(carol_total, 1);
        assert_eq!(carol_mutuals, vec![alice.public_key().to_hex()]);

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
    fn verdict_is_inactive_when_graph_empty_and_honors_threshold() {
        let empty = WotIndex::default();
        let snap = empty.snapshot_for(&"a".repeat(64));
        assert_eq!(snap.verdict(25), TrustVerdict::Inactive);
        assert_eq!(snap.verdict(25).is_known(), None);
        assert!(!snap.verdict(25).is_outside());

        let provider = Keys::generate();
        let target = Keys::generate();
        let low = EventBuilder::new(Kind::Custom(KIND_USER_ASSERTION), "")
            .tags(vec![
                Tag::identifier(target.public_key().to_hex()),
                Tag::custom("rank", ["20"]),
                Tag::custom("followers", ["420"]),
            ])
            .finalize(&provider)
            .unwrap();
        let mut idx = WotIndex {
            self_pubkey: Some("b".repeat(64)),
            trusted_providers: vec![TrustedProvider {
                assertion_kind: KIND_USER_ASSERTION,
                metric_tag: "rank".to_string(),
                provider_pubkey: provider.public_key().to_hex(),
                relay_hint: None,
            }],
            ..Default::default()
        };
        idx.ingest_user_assertions(&[low]);
        let snap = idx.snapshot_for(&target.public_key().to_hex());
        // Provider was only delegated `rank`, so `followers` must not be trusted yet.
        assert_eq!(snap.nip85.as_ref().and_then(|n| n.followers), None);
        assert_eq!(snap.verdict(25), TrustVerdict::BelowThreshold { rank: 20 });
        assert!(snap.verdict(25).is_outside());
        assert_eq!(snap.verdict(15), TrustVerdict::Nip85Trusted { rank: 20 });
        assert_eq!(snap.verdict(15).is_known(), Some(true));

        // Once `followers` is explicitly delegated to the provider, it is reflected.
        idx.trusted_providers.push(TrustedProvider {
            assertion_kind: KIND_USER_ASSERTION,
            metric_tag: "followers".to_string(),
            provider_pubkey: provider.public_key().to_hex(),
            relay_hint: None,
        });
        let targets = HashSet::from([target.public_key().to_hex()]);
        idx.recompute_nip85_summaries(&targets);
        let snap = idx.snapshot_for(&target.public_key().to_hex());
        assert_eq!(snap.nip85.as_ref().and_then(|n| n.followers), Some(420));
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
            idx1.nip85_user_summaries
                .get(&target.public_key().to_hex())
                .and_then(|s| s.rank),
            Some(expected_rank)
        );
        assert_eq!(idx1.nip85_user_summaries, idx2.nip85_user_summaries);
    }

    #[test]
    fn group_outside_network_runs_collapses_strangers_and_exempts_vouched_and_zaps() {
        #[derive(Clone, Debug, PartialEq, Eq)]
        struct Item {
            id: &'static str,
            author: &'static str,
            kind: Kind,
        }
        let items = vec![
            Item { id: "1", author: "alice", kind: Kind::TextNote },
            Item { id: "2", author: "stranger_a", kind: Kind::TextNote },
            Item { id: "3", author: "stranger_b", kind: Kind::TextNote },
            Item { id: "4", author: "stranger_zapper", kind: Kind::ZapReceipt },
            Item { id: "5", author: "stranger_c", kind: Kind::TextNote },
            Item { id: "6", author: "vouched_op", kind: Kind::TextNote },
        ];
        let revealed = HashSet::new();
        let vouched = HashSet::from(["vouched_op".to_string()]);
        let grouped = group_outside_network_runs(
            items.clone(),
            true,
            &revealed,
            &vouched,
            |i| i.id.to_string(),
            |i| i.author.to_string(),
            |i| i.kind,
            |author| author != "alice",
        );
        assert_eq!(
            grouped,
            vec![
                TrustGroupedSegment::Visible(items[0].clone()),
                TrustGroupedSegment::CollapsedOutside(vec![items[1].clone(), items[2].clone()]),
                TrustGroupedSegment::Visible(items[3].clone()),
                TrustGroupedSegment::CollapsedOutside(vec![items[4].clone()]),
                TrustGroupedSegment::Visible(items[5].clone()),
            ]
        );
    }
}
