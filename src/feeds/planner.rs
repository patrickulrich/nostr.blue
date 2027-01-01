//! Declarative feed relay planner & custom-feed loader.
//!
//! Translates a [`FeedDefinition`] (or `HomeContentTypes`) into volume-separated
//! kind-leg filters + explicit relay targets (reactive outbox for authors,
//! connected READ relays for global/hashtag/geohash, and GOSSIP-tracked relays
//! for explicit relay sources), powering both Home Custom Feeds and the Custom
//! Feed Creator live preview.

use nostrblue_protocol::CompactSortExt;
use crate::feeds::classify::{
    classify_events_dynamic, classify_events_dynamic_preserving_order, DynamicFeedRules,
};
use crate::feeds::definition::{FeedDefinition, FeedSortOrder, FeedSource};
use crate::feeds::types::FeedItem;
use crate::stores::{auth_store, nostr_client};
use nostr::event::{Event, EventId, Kind};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::PublicKey;
use nostr::types::url::RelayUrl;
use nostr::types::Timestamp;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Resolved NIP-90 `kind:5300` DVM feed source clause.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedDvmSource {
    pub pubkey: String,
    pub d_tag: Option<String>,
    pub relays: Vec<String>,
}

/// Resolved author/hashtag/geohash/relay/DVM requirements for a [`FeedDefinition`].
#[derive(Clone, Debug, Default)]
pub struct ResolvedFeedSources {
    pub authors: Vec<PublicKey>,
    pub has_author_source: bool,
    pub has_global_source: bool,
    pub has_tag_source: bool,
    pub hashtags: Vec<String>,
    pub geohashes: Vec<String>,
    pub explicit_relays: Vec<String>,
    pub dvms: Vec<ResolvedDvmSource>,
    pub is_primary_following: bool,
}

/// Independent network pools to execute in parallel union for a custom feed.
///
/// Author, Global, Explicit Relay, and DVM pools combine as a union, while Hashtags
/// and Geohashes narrow every pool. Pure tag/geohash feeds (without explicit
/// authors, relays, or DVMs) run on the connected READ relay (`global`) pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannedSourcePools {
    pub run_explicit_relays: bool,
    pub run_author_outbox: bool,
    pub run_global_read: bool,
    pub run_dvm: bool,
}

impl PlannedSourcePools {
    pub fn is_empty(&self) -> bool {
        !self.run_explicit_relays && !self.run_author_outbox && !self.run_global_read && !self.run_dvm
    }
}

/// Pure pool planner determining which independent source pools should run.
pub fn plan_source_pools(resolved: &ResolvedFeedSources) -> PlannedSourcePools {
    let run_explicit_relays = !resolved.explicit_relays.is_empty();
    let run_author_outbox = !resolved.authors.is_empty();
    let run_dvm = !resolved.dvms.is_empty();
    let has_tags = !resolved.hashtags.is_empty() || !resolved.geohashes.is_empty();
    let run_global_read = resolved.has_global_source
        || (!run_explicit_relays && !resolved.has_author_source && !run_dvm && has_tags);
    PlannedSourcePools {
        run_explicit_relays,
        run_author_outbox,
        run_global_read,
        run_dvm,
    }
}

/// Initial `since` window (seconds) for open broadcast custom feeds so
/// high-volume notes/reposts don't scan unbounded relay history on Page 1.
const OPEN_FEED_SOCIAL_WINDOW_SECS: u64 = 7 * 86_400;
const OPEN_FEED_MEDIA_WINDOW_SECS: u64 = 30 * 86_400;

fn is_high_volume_social_leg(kinds: &[Kind]) -> bool {
    kinds.iter().any(|k| {
        matches!(
            *k,
            Kind::TextNote | Kind::Repost | Kind::GenericRepost | Kind::Comment
        )
    })
}

/// Output of one custom-feed page fetch.
#[derive(Clone, Debug, Default)]
pub struct CustomFeedPage {
    pub items: Vec<FeedItem>,
    /// Pre-filter raw event count from relays/DB (used for pagination density).
    pub raw_count: usize,
    pub raw_floor: Option<u64>,
    pub added_relays: Vec<String>,
}

/// Output of [`build_custom_feed_live_targets`], carrying resolved live
/// `InterestSet` hashtags alongside the per-relay subscription targets.
#[derive(Clone, Debug, Default)]
pub struct CustomFeedLiveTargets {
    pub targets: Vec<(RelayUrl, Vec<Filter>)>,
    pub added_relays: Vec<String>,
    pub resolved_hashtags: Vec<String>,
}

/// Maximum candidate items hydrated from relays before slicing an initial
/// Engagement-sorted custom feed page.
const ENGAGEMENT_CANDIDATE_HYDRATION_CAP: usize = 50;

/// Deduplicate replaceable (`10000..20000`) and addressable (`30000..40000`)
/// NIP-51 list events by canonical coordinate, retaining ONLY the newest
/// event per coordinate under NIP-01 `(created_at, Reverse(id))` tie-breaking.
fn dedup_nip51_list_events(events: Vec<Event>) -> Vec<Event> {
    use std::cmp::Reverse;
    use std::collections::HashMap;

    let mut newest_by_coord: HashMap<(u16, PublicKey, String), Event> = HashMap::new();
    for ev in events {
        let kind_u16 = ev.kind.as_u16();
        let coord_d = if ev.kind.is_addressable() {
            crate::utils::event::tag_value(&ev, "d").unwrap_or_default()
        } else {
            // Replaceable kinds (e.g. kind 10015) occupy a single slot per (kind, pubkey).
            String::new()
        };
        let key = (kind_u16, ev.pubkey, coord_d);
        let replace = match newest_by_coord.get(&key) {
            None => true,
            Some(prev) => (ev.created_at, Reverse(ev.id)) > (prev.created_at, Reverse(prev.id)),
        };
        if replace {
            newest_by_coord.insert(key, ev);
        }
    }
    newest_by_coord.into_values().collect()
}

/// Resolve all [`FeedSource`] clauses in `def` into concrete authors, hashtags,
/// geohashes, and explicit relay URLs.
pub async fn resolve_feed_sources(def: &FeedDefinition) -> ResolvedFeedSources {
    let mut out = ResolvedFeedSources {
        hashtags: def.collected_hashtags(),
        geohashes: def.geohash_prefixes(),
        explicit_relays: def.explicit_relay_urls(),
        ..Default::default()
    };
    let mut author_set: HashSet<PublicKey> = HashSet::new();

    if def.sources.is_empty() {
        out.has_global_source = true;
        return out;
    }

    let mut need_people_list_ids: Vec<String> = Vec::new();
    let mut need_interest_set_ids: Vec<String> = Vec::new();
    let mut need_interest_list = false;

    for source in &def.sources {
        match source {
            FeedSource::Following => {
                out.has_author_source = true;
                out.is_primary_following = true;
                if let Some(pk) = auth_store::get_pubkey()
                    && let Ok(contacts) = nostr_client::fetch_contacts(pk).await
                {
                    for c in contacts {
                        if let Ok(author) = PublicKey::parse(&c) {
                            author_set.insert(author);
                        }
                    }
                }
            }
            FeedSource::Global => {
                out.has_global_source = true;
            }
            FeedSource::PeopleList { identifier, .. } => {
                out.has_author_source = true;
                if !identifier.is_empty() {
                    need_people_list_ids.push(identifier.clone());
                }
            }
            FeedSource::InterestSet { identifier, .. } => {
                out.has_tag_source = true;
                // Always resolve live NIP-51 10015/30015 lists so edits to the
                // underlying interest set take effect immediately while preserving
                // any stored fallback hashtags seeded in `out.hashtags`.
                if identifier.is_empty() {
                    need_interest_list = true;
                } else {
                    need_interest_set_ids.push(identifier.clone());
                }
            }
            FeedSource::Authors { pubkeys } => {
                out.has_author_source = true;
                for raw in pubkeys {
                    if let Ok(author) = PublicKey::parse(raw.trim()) {
                        author_set.insert(author);
                    }
                }
            }
            FeedSource::Hashtags { .. } | FeedSource::Geohash { .. } => {
                out.has_tag_source = true;
            }
            FeedSource::Relay { .. } | FeedSource::RelaySet { .. } => {}
            FeedSource::Dvm {
                pubkey,
                d_tag,
                relays,
                ..
            } => {
                let trimmed = pubkey.trim();
                if !trimmed.is_empty() {
                    out.dvms.push(ResolvedDvmSource {
                        pubkey: trimmed.to_string(),
                        d_tag: d_tag.clone(),
                        relays: relays.clone(),
                    });
                }
            }
        }
    }

    // Resolve any PeopleList (30000) or InterestSet (10015/30015) references from
    // the signed-in user's NIP-51 list events.
    if (!need_people_list_ids.is_empty() || !need_interest_set_ids.is_empty() || need_interest_list)
        && let Some(pk_str) = auth_store::get_pubkey()
        && let Ok(owner_pk) = PublicKey::parse(&pk_str)
    {
        let mut kinds = Vec::new();
        if !need_people_list_ids.is_empty() {
            kinds.push(Kind::from(crate::utils::list_kinds::NAMED_PEOPLE));
        }
        if !need_interest_set_ids.is_empty() || need_interest_list {
            kinds.push(Kind::from(crate::utils::list_kinds::INTEREST_LIST));
            kinds.push(Kind::from(crate::utils::list_kinds::INTEREST_SET));
        }
        let filter = Filter::new().author(owner_pk).kinds(kinds);
        let raw_events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(6))
            .await
            .unwrap_or_default();
        let events = dedup_nip51_list_events(raw_events);
        for ev in events {
            let kind_u16 = ev.kind.as_u16();
            let d_tag = crate::utils::event::tag_value(&ev, "d").unwrap_or_default();
            if kind_u16 == crate::utils::list_kinds::NAMED_PEOPLE
                && need_people_list_ids.contains(&d_tag)
                && let Ok(members) =
                    crate::utils::list_encryption::get_all_list_members(&ev).await
            {
                author_set.extend(members);
            }
            let matches_interest_list = kind_u16 == crate::utils::list_kinds::INTEREST_LIST
                && (need_interest_list || need_interest_set_ids.contains(&d_tag));
            let matches_interest_set = kind_u16 == crate::utils::list_kinds::INTEREST_SET
                && need_interest_set_ids.contains(&d_tag);
            if matches_interest_list || matches_interest_set {
                for tag in ev.tags.iter() {
                    if tag.kind() == "t"
                        && let Some(val) = tag.content()
                    {
                        let norm = val.trim().trim_start_matches('#').to_lowercase();
                        if !norm.is_empty() && !out.hashtags.contains(&norm) {
                            out.hashtags.push(norm);
                        }
                    }
                }
            }
        }
    }

    out.authors = author_set.into_iter().collect();
    out
}

/// Build volume-separated kind-leg filters for one pool (`include_authors`
/// scopes the leg to `resolved.authors`; open/relay pools leave authors unset).
pub fn build_pool_leg_filters(
    def: &FeedDefinition,
    resolved: &ResolvedFeedSources,
    include_authors: bool,
    apply_open_since_window: bool,
    now_secs: u64,
    until: Option<u64>,
    limit: usize,
) -> Vec<Filter> {
    let legs = def.content_types.kind_legs();
    let per_leg_limit = if legs.len() > 1 {
        limit.clamp(12, 35)
    } else {
        limit
    };
    legs.into_iter()
        .map(|kinds| {
            let social_leg = is_high_volume_social_leg(&kinds);
            let mut f = Filter::new().kinds(kinds).limit(per_leg_limit);
            if include_authors && !resolved.authors.is_empty() {
                f = f.authors(resolved.authors.clone());
            }
            if !resolved.hashtags.is_empty() {
                f = f.hashtags(resolved.hashtags.clone());
            }
            if !resolved.geohashes.is_empty() {
                f = f.custom_tags(SingleLetterTag::LOWERCASE_G, resolved.geohashes.clone());
            }
            if let Some(until_ts) = until {
                f = f.until(Timestamp::from(until_ts));
            } else if apply_open_since_window && now_secs > 0 {
                let window = if social_leg {
                    OPEN_FEED_SOCIAL_WINDOW_SECS
                } else {
                    OPEN_FEED_MEDIA_WINDOW_SECS
                };
                f = f.since(Timestamp::from(now_secs.saturating_sub(window)));
            }
            f
        })
        .collect()
}

/// Fetch one page of a [`FeedDefinition`]: DB-first + parallel multi-source
/// union across volume-separated kind legs + open-feed broadcast spam gate +
/// filtered NIP-18 repost hydration (with multi-reposter bundling) +
/// [`DynamicFeedRules`] classification + local DB engagement count seed +
/// configured sort order.
pub async fn fetch_custom_feed_page(
    def: &FeedDefinition,
    until: Option<u64>,
    limit: usize,
) -> Result<CustomFeedPage, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let resolved = resolve_feed_sources(def).await;
    let pools = plan_source_pools(&resolved);

    if pools.is_empty() {
        return Ok(CustomFeedPage::default());
    }

    let now_secs = crate::platform::timestamp::now_secs();
    let is_open_broadcast = def.is_open_broadcast();

    let author_leg_filters = if pools.run_author_outbox {
        build_pool_leg_filters(def, &resolved, true, false, now_secs, until, limit)
    } else {
        Vec::new()
    };
    let open_leg_filters = if pools.run_explicit_relays || pools.run_global_read {
        build_pool_leg_filters(
            def,
            &resolved,
            false,
            is_open_broadcast,
            now_secs,
            until,
            limit,
        )
    } else {
        Vec::new()
    };

    if author_leg_filters.is_empty() && open_leg_filters.is_empty() && !pools.run_dvm {
        return Ok(CustomFeedPage::default());
    }

    let mut merged_events: Vec<Event> = Vec::new();
    let mut seen: HashSet<EventId> = HashSet::new();
    let mut added_relays: Vec<String> = Vec::new();

    // 1. Instant local DB seed across all active pool kind legs.
    let mut db_filters = Vec::with_capacity(author_leg_filters.len() + open_leg_filters.len());
    db_filters.extend(author_leg_filters.iter().cloned());
    db_filters.extend(open_leg_filters.iter().cloned());
    if !db_filters.is_empty()
        && let Ok(db_events) = nostr_client::query_db_multi(db_filters).await
    {
        for ev in db_events {
            if seen.insert(ev.id) {
                merged_events.push(ev);
            }
        }
    }

    // 2. Execute all active independent source pools concurrently (union):
    //    - Explicit relays (GOSSIP-tracked)
    //    - Author outbox (per-relay author subset across kind legs)
    //    - Global / tag-only connected READ relays (concurrent kind legs)
    let explicit_fut = async {
        if !pools.run_explicit_relays {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut newly_added = Vec::new();
        let members: HashSet<RelayUrl> = client.relays().all().await.into_keys().collect();
        let diff = crate::stores::relay::room_relays::diff_pool_membership(
            &resolved.explicit_relays,
            &members,
        );
        for url in &diff.to_add {
            if let Ok(true) = client
                .add_relay(url.clone())
                .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
                .await
            {
                newly_added.push(url.to_string());
            }
        }
        for url in &diff.targets {
            let _ = client.connect_relay(url.clone()).await;
        }
        let targets: Vec<(RelayUrl, Vec<Filter>)> = diff
            .targets
            .into_iter()
            .map(|url| (url, open_leg_filters.clone()))
            .collect();
        if targets.is_empty() {
            return Ok((Vec::new(), newly_added));
        }
        match nostr_client::fetch_events_quorum_targeted(
            &client,
            targets,
            Duration::from_secs(10),
            400,
            Duration::from_millis(800),
        )
        .await
        {
            Ok(events) => Ok((events, newly_added)),
            Err(e) => Err((e, newly_added)),
        }
    };

    let author_fut = async {
        if !pools.run_author_outbox {
            return Ok(Vec::new());
        }
        let plan = crate::stores::relay::coverage::plan_and_connect_outbox_relays(
            &client,
            &resolved.authors,
            resolved.is_primary_following,
        )
        .await;
        let targets: Vec<(RelayUrl, Vec<Filter>)> = if !plan.relay_authors.is_empty() {
            let relay_count = plan.relay_authors.len();
            let per_relay_limit = crate::routes::home::adaptive_per_relay_limit(
                relay_count,
                until.is_some(),
            );
            plan.relay_authors
                .into_iter()
                .map(|(url, assigned)| {
                    let per_relay_filters: Vec<Filter> = author_leg_filters
                        .iter()
                        .map(|base| {
                            let mut f = base.clone();
                            f.authors = Some(assigned.iter().copied().collect());
                            f.limit = Some(per_relay_limit);
                            f
                        })
                        .collect();
                    (url, per_relay_filters)
                })
                .collect()
        } else {
            nostr_client::connected_read_relay_urls(&client, "custom_feed_fallback")
                .await
                .into_iter()
                .map(|url| (url, author_leg_filters.clone()))
                .collect()
        };
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        nostr_client::fetch_events_quorum_targeted(
            &client,
            targets,
            Duration::from_secs(10),
            400,
            Duration::from_millis(800),
        )
        .await
    };

    let global_fut = async {
        if !pools.run_global_read {
            return Ok(Vec::new());
        }
        let leg_futs = open_leg_filters.iter().cloned().map(|filter| {
            nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
        });
        let leg_results = futures::future::join_all(leg_futs).await;
        let mut events = Vec::new();
        let mut last_err = None;
        for res in leg_results {
            match res {
                Ok(batch) => events.extend(batch),
                Err(e) => last_err = Some(e),
            }
        }
        if events.is_empty()
            && let Some(e) = last_err
        {
            return Err(e);
        }
        Ok(events)
    };

    let dvm_fut = async {
        // NIP-90 `kind:5300` returns a single ranked snapshot; skip re-running
        // on backward pagination (`until.is_some()`) so DVM-only feeds settle cleanly.
        if !pools.run_dvm || until.is_some() {
            return Ok(Vec::new());
        }
        let mut events = Vec::new();
        let mut last_err = None;
        for dvm in &resolved.dvms {
            match crate::routes::home::dvm_loader::fetch_dvm_source_events(
                &dvm.pubkey,
                dvm.d_tag.as_deref(),
                &dvm.relays,
                def.content_types,
            )
            .await
            {
                Ok(batch) => events.extend(batch),
                Err(e) => last_err = Some(e),
            }
        }
        if events.is_empty()
            && let Some(e) = last_err
        {
            return Err(e);
        }
        Ok(events)
    };

    let (explicit_res, author_res, global_res, dvm_res) =
        futures::future::join4(explicit_fut, author_fut, global_fut, dvm_fut).await;

    let mut last_err: Option<String> = None;

    match explicit_res {
        Ok((events, newly_added)) => {
            added_relays.extend(newly_added);
            for ev in events {
                if seen.insert(ev.id) {
                    merged_events.push(ev);
                }
            }
        }
        Err((e, newly_added)) => {
            added_relays.extend(newly_added);
            log::warn!("Custom feed explicit-relay fetch error: {e}");
            last_err = Some(e);
        }
    }

    match author_res {
        Ok(events) => {
            for ev in events {
                if seen.insert(ev.id) {
                    merged_events.push(ev);
                }
            }
        }
        Err(e) => {
            log::warn!("Custom feed author-outbox fetch error: {e}");
            last_err = Some(e);
        }
    }

    match global_res {
        Ok(events) => {
            for ev in events {
                if seen.insert(ev.id) {
                    merged_events.push(ev);
                }
            }
        }
        Err(e) => {
            log::warn!("Custom feed global/tag fetch error: {e}");
            last_err = Some(e);
        }
    }

    let mut dvm_rank: HashMap<EventId, usize> = HashMap::new();
    match dvm_res {
        Ok(events) => {
            for (rank, ev) in events.into_iter().enumerate() {
                dvm_rank.entry(ev.id).or_insert(rank);
                if crate::utils::repost::is_repost(&ev)
                    && let Ok(orig) = crate::utils::repost::extract_reposted_event(&ev)
                {
                    dvm_rank.entry(orig.id).or_insert(rank);
                }
                if seen.insert(ev.id) {
                    merged_events.push(ev);
                }
            }
        }
        Err(e) => {
            log::warn!("Custom feed DVM fetch error: {e}");
            last_err = Some(e);
        }
    }

    if merged_events.is_empty()
        && let Some(e) = last_err
    {
        for url in &added_relays {
            let _ = client.remove_relay(url.as_str()).force().await;
        }
        return Err(e);
    }

    let raw_count = merged_events.len();
    let raw_floor = merged_events.iter().map(|e| e.created_at.as_secs()).min();

    // Broadcast spam gate for open custom feeds (Global, Relay, tag-only).
    if is_open_broadcast {
        merged_events.retain(|ev| {
            let pk = ev.pubkey.to_hex();
            let trusted = nostr_client::is_following_cached(&pk)
                || crate::stores::social::wot_store::is_known_or_trusted(&pk);
            !crate::stores::social::content_policy::check_broadcast_spam(ev, trusted).is_spam()
        });
    }

    let rules = DynamicFeedRules::from_definition_and_hashtags(def, resolved.hashtags.clone());

    // Hydrate NIP-18 e-tag-only reposts when reposts are enabled, enforcing
    // `DynamicFeedRules` and preserving multi-reposter bundling (`Composite`).
    let candidates = if def.content_types.reposts {
        crate::feeds::repost_hydration::select_hydration_candidates(&merged_events)
    } else {
        Vec::new()
    };
    let preserve_dvm_rank = !dvm_rank.is_empty() && def.sort_order != FeedSortOrder::Engagement;
    let initial_items = if preserve_dvm_rank {
        classify_events_dynamic_preserving_order(merged_events, &rules)
    } else {
        classify_events_dynamic(merged_events, &rules)
    };
    let mut feed_list = crate::feeds::FeedList::from_items(initial_items);
    if !candidates.is_empty() {
        let mut hydrated = crate::feeds::repost_hydration::hydrate_repost_batch_filtered(
            candidates,
            Some(&rules),
        )
        .await;
        if is_open_broadcast {
            hydrated.retain(|item| {
                let ev = item.event();
                let pk = ev.pubkey.to_hex();
                let trusted = nostr_client::is_following_cached(&pk)
                    || crate::stores::social::wot_store::is_known_or_trusted(&pk);
                !crate::stores::social::content_policy::check_broadcast_spam(ev, trusted).is_spam()
            });
        }
        feed_list.insert_batch(hydrated);
    }

    let mut items = feed_list.into_items();

    // Seed local DB + bounded network interaction counts across a wider candidate
    // pool before Engagement sorting so initial Page-1 and Custom Feed Creator
    // previews rank by real engagement instead of falling back to chronological.
    if def.sort_order == FeedSortOrder::Engagement && !items.is_empty() {
        let event_ids: Vec<EventId> = items
            .iter()
            .take(ENGAGEMENT_CANDIDATE_HYDRATION_CAP)
            .map(|i| i.event().id)
            .collect();
        let local_counts = crate::services::aggregation::fetch_local_db_counts(&event_ids).await;
        if !local_counts.is_empty() {
            crate::hooks::merge_global_interactions_batch(&local_counts);
        }
        if let Ok(net_counts) =
            crate::services::aggregation::flush_paginated_interaction_counts(
                event_ids,
                Duration::from_secs(4),
            )
            .await
            && !net_counts.is_empty()
        {
            crate::hooks::merge_global_interactions_batch(&net_counts);
        }
    }

    if preserve_dvm_rank {
        apply_dvm_rank_order(&mut items, &dvm_rank);
    } else {
        sort_custom_feed_items(&mut items, def.sort_order);
    }

    Ok(CustomFeedPage {
        items,
        raw_count,
        raw_floor,
        added_relays,
    })
}

/// Preserve NIP-90 DVM-supplied rank order for ranked items while keeping any
/// non-DVM items ordered chronologically after them.
pub fn apply_dvm_rank_order(items: &mut [FeedItem], dvm_rank: &HashMap<EventId, usize>) {
    items.sort_compact_by(|a, b| {
        let ra = dvm_rank.get(&a.event().id).copied().unwrap_or(usize::MAX);
        let rb = dvm_rank.get(&b.event().id).copied().unwrap_or(usize::MAX);
        ra.cmp(&rb)
            .then_with(|| crate::feeds::ordering::cmp_feed_items(a, b))
    });
}

/// Sort classified items according to the custom feed's configured sort order.
pub fn sort_custom_feed_items(items: &mut [FeedItem], sort_order: FeedSortOrder) {
    match sort_order {
        FeedSortOrder::Chronological => {
            crate::feeds::ordering::sort_feed_items(items);
        }
        FeedSortOrder::Engagement => {
            items.sort_compact_by(|a, b| {
                let score = |item: &FeedItem| -> u64 {
                    let id_hex = item.event().id.to_hex();
                    let counts =
                        crate::hooks::use_global_interaction::peek_global_interaction(&id_hex);
                    counts
                        .map(|c| {
                            (c.likes as u64)
                                .saturating_add((c.reposts as u64).saturating_mul(2))
                                .saturating_add((c.replies as u64).saturating_mul(2))
                                .saturating_add((c.zaps as u64).saturating_mul(3))
                                .saturating_add(c.zap_amount_sats / 100)
                        })
                        .unwrap_or(0)
                };
                score(b)
                    .cmp(&score(a))
                    .then_with(|| crate::feeds::ordering::cmp_feed_items(a, b))
            });
        }
    }
}

/// Build per-relay cursored realtime targets for a [`FeedDefinition`] so custom
/// feeds pinned to Home automatically receive live `"X new posts"` updates.
///
/// Mirrors the exact same multi-source pool union and volume-separated
/// `kind_legs()` split used by [`fetch_custom_feed_page`].
pub async fn build_custom_feed_live_targets(
    client: &Arc<nostr_sdk::client::Client>,
    def: &FeedDefinition,
    holder_id: &str,
    fallback_since: Timestamp,
) -> CustomFeedLiveTargets {
    let resolved = resolve_feed_sources(def).await;
    let pools = plan_source_pools(&resolved);
    if pools.is_empty() {
        return CustomFeedLiveTargets {
            targets: Vec::new(),
            added_relays: Vec::new(),
            resolved_hashtags: resolved.hashtags,
        };
    }

    let leg_bases: Vec<Filter> = def
        .content_types
        .kind_legs()
        .into_iter()
        .map(|kinds| {
            let mut f = Filter::new().kinds(kinds);
            if !resolved.hashtags.is_empty() {
                f = f.hashtags(resolved.hashtags.clone());
            }
            if !resolved.geohashes.is_empty() {
                f = f.custom_tags(SingleLetterTag::LOWERCASE_G, resolved.geohashes.clone());
            }
            f
        })
        .collect();

    let mut added_relays = Vec::new();
    let mut per_relay_base: Vec<(RelayUrl, Filter)> = Vec::new();

    if pools.run_explicit_relays {
        let members: HashSet<RelayUrl> = client.relays().all().await.into_keys().collect();
        let diff = crate::stores::relay::room_relays::diff_pool_membership(
            &resolved.explicit_relays,
            &members,
        );
        for url in &diff.to_add {
            if let Ok(true) = client
                .add_relay(url.clone())
                .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
                .await
            {
                added_relays.push(url.to_string());
            }
        }
        for url in &diff.targets {
            let _ = client.connect_relay(url.clone()).await;
        }
        for url in diff.targets {
            for base in &leg_bases {
                per_relay_base.push((url.clone(), base.clone()));
            }
        }
    }

    if pools.run_author_outbox {
        let plan = crate::stores::relay::coverage::plan_and_connect_outbox_relays(
            client,
            &resolved.authors,
            resolved.is_primary_following,
        )
        .await;
        if !plan.relay_authors.is_empty() {
            for (url, assigned) in plan.relay_authors {
                for base in &leg_bases {
                    per_relay_base.push((url.clone(), base.clone().authors(assigned.clone())));
                }
            }
        } else {
            for url in
                nostr_client::connected_read_relay_urls(client, "custom_feed_live_fallback").await
            {
                for base in &leg_bases {
                    per_relay_base
                        .push((url.clone(), base.clone().authors(resolved.authors.clone())));
                }
            }
        }
    }

    if pools.run_global_read {
        for url in nostr_client::connected_read_relay_urls(client, "custom_feed_live_global").await
        {
            for base in &leg_bases {
                per_relay_base.push((url.clone(), base.clone()));
            }
        }
    }

    let targets = crate::stores::sub_assembler::build_per_relay_cursored_targets(
        holder_id,
        per_relay_base,
        Some(fallback_since),
    );
    CustomFeedLiveTargets {
        targets,
        added_relays,
        resolved_hashtags: resolved.hashtags,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feeds::definition::HomeContentTypes;
    use crate::services::aggregation::InteractionCounts;
    use nostr::event::EventBuilder;
    use nostr::key::Keys;

    #[test]
    fn plan_source_pools_unions_independent_sources() {
        let pk = Keys::generate().public_key();
        // Following + explicit relay -> both outbox AND explicit relay run in union
        let resolved = ResolvedFeedSources {
            authors: vec![pk],
            has_author_source: true,
            explicit_relays: vec!["wss://relay.example.com".to_string()],
            ..Default::default()
        };
        assert_eq!(
            plan_source_pools(&resolved),
            PlannedSourcePools {
                run_explicit_relays: true,
                run_author_outbox: true,
                run_global_read: false,
                run_dvm: false,
            }
        );

        // Hashtag-only -> runs connected READ pool
        let tag_only = ResolvedFeedSources {
            has_tag_source: true,
            hashtags: vec!["bitcoin".to_string()],
            ..Default::default()
        };
        assert_eq!(
            plan_source_pools(&tag_only),
            PlannedSourcePools {
                run_explicit_relays: false,
                run_author_outbox: false,
                run_global_read: true,
                run_dvm: false,
            }
        );

        // Following + hashtag -> author outbox ONLY (narrowed by hashtag), NOT global
        let following_tag = ResolvedFeedSources {
            authors: vec![pk],
            has_author_source: true,
            has_tag_source: true,
            hashtags: vec!["bitcoin".to_string()],
            ..Default::default()
        };
        assert_eq!(
            plan_source_pools(&following_tag),
            PlannedSourcePools {
                run_explicit_relays: false,
                run_author_outbox: true,
                run_global_read: false,
                run_dvm: false,
            }
        );

        // DVM + hashtag -> DVM pool ONLY, NOT global
        let dvm_tag = ResolvedFeedSources {
            dvms: vec![ResolvedDvmSource {
                pubkey: pk.to_hex(),
                d_tag: Some("trending".to_string()),
                relays: Vec::new(),
            }],
            has_tag_source: true,
            hashtags: vec!["nostr".to_string()],
            ..Default::default()
        };
        assert_eq!(
            plan_source_pools(&dvm_tag),
            PlannedSourcePools {
                run_explicit_relays: false,
                run_author_outbox: false,
                run_global_read: false,
                run_dvm: true,
            }
        );

        // Empty author source with no fallback -> empty pools
        let empty_authors = ResolvedFeedSources {
            has_author_source: true,
            ..Default::default()
        };
        assert!(plan_source_pools(&empty_authors).is_empty());
    }

    #[test]
    fn build_pool_leg_filters_applies_open_since_windows_per_kind_leg() {
        let def = FeedDefinition {
            sources: vec![FeedSource::Global],
            content_types: HomeContentTypes {
                photos: true,
                ..HomeContentTypes::default()
            },
            ..Default::default()
        };
        let resolved = ResolvedFeedSources {
            has_global_source: true,
            ..Default::default()
        };
        let now = 2_000_000_000u64;
        let filters = build_pool_leg_filters(&def, &resolved, false, true, now, None, 50);
        assert_eq!(filters.len(), 2);
        assert_eq!(
            filters[0].since,
            Some(Timestamp::from(now - OPEN_FEED_SOCIAL_WINDOW_SECS))
        );
        assert_eq!(
            filters[1].since,
            Some(Timestamp::from(now - OPEN_FEED_MEDIA_WINDOW_SECS))
        );

        // Pagination (`until = Some(...)`) disables the initial `since` clamp.
        let paged = build_pool_leg_filters(&def, &resolved, false, true, now, Some(now - 10), 50);
        assert!(paged.iter().all(|f| f.since.is_none()));
    }

    #[test]
    fn engagement_sort_ranks_by_score_with_deterministic_tiebreak() {
        use dioxus::prelude::*;
        use nostr::event::FinalizeEvent;
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let keys = Keys::generate();
        let ev_old_hot = EventBuilder::new(Kind::TextNote, "hot")
            .custom_created_at(Timestamp::from(1_700_000_000))
            .finalize(&keys)
            .unwrap();
        let ev_new_cold = EventBuilder::new(Kind::TextNote, "cold")
            .custom_created_at(Timestamp::from(1_700_000_500))
            .finalize(&keys)
            .unwrap();
        let ev_mid_cold = EventBuilder::new(Kind::TextNote, "mid")
            .custom_created_at(Timestamp::from(1_700_000_250))
            .finalize(&keys)
            .unwrap();

        let mut counts = std::collections::HashMap::new();
        counts.insert(
            ev_old_hot.id.to_hex(),
            InteractionCounts {
                likes: 10,
                reposts: 3,
                ..Default::default()
            },
        );
        crate::hooks::merge_global_interactions_batch(&counts);

        let mut items = vec![
            FeedItem::original(ev_mid_cold.clone()),
            FeedItem::original(ev_old_hot.clone()),
            FeedItem::original(ev_new_cold.clone()),
        ];
        sort_custom_feed_items(&mut items, FeedSortOrder::Engagement);
        assert_eq!(items[0].event().id, ev_old_hot.id);
        assert_eq!(items[1].event().id, ev_new_cold.id);
        assert_eq!(items[2].event().id, ev_mid_cold.id);
    }

    #[test]
    fn cache_fingerprint_changes_when_query_settings_change() {
        let base = FeedDefinition {
            id: "test".to_string(),
            name: "Alpha".to_string(),
            sources: vec![FeedSource::Following],
            ..Default::default()
        };
        let mut renamed = base.clone();
        renamed.name = "Beta".to_string();
        assert_eq!(base.cache_fingerprint(), renamed.cache_fingerprint());

        let mut wot = base.clone();
        wot.wot_only = true;
        assert_ne!(base.cache_fingerprint(), wot.cache_fingerprint());

        let mut eng = base.clone();
        eng.sort_order = FeedSortOrder::Engagement;
        assert_ne!(base.cache_fingerprint(), eng.cache_fingerprint());
    }

    #[test]
    fn dedup_nip51_list_events_keeps_only_newest_per_coordinate_with_nip01_tiebreak() {
        use nostr::event::{FinalizeEvent, Tag};
        let owner = Keys::generate();
        let peer_old = Keys::generate().public_key();
        let peer_new = Keys::generate().public_key();
        let peer_other_list = Keys::generate().public_key();

        // Addressable kind 30000 with same `d="friends"` at t=100 vs t=200.
        let old_people = EventBuilder::new(Kind::from(crate::utils::list_kinds::NAMED_PEOPLE), "")
            .custom_created_at(Timestamp::from(100))
            .tags(vec![Tag::identifier("friends"), Tag::public_key(peer_old)])
            .finalize(&owner)
            .unwrap();
        let new_people = EventBuilder::new(Kind::from(crate::utils::list_kinds::NAMED_PEOPLE), "")
            .custom_created_at(Timestamp::from(200))
            .tags(vec![Tag::identifier("friends"), Tag::public_key(peer_new)])
            .finalize(&owner)
            .unwrap();
        // Different `d="work"` coordinate must survive alongside `"friends"`.
        let other_people =
            EventBuilder::new(Kind::from(crate::utils::list_kinds::NAMED_PEOPLE), "")
                .custom_created_at(Timestamp::from(150))
                .tags(vec![
                    Tag::identifier("work"),
                    Tag::public_key(peer_other_list),
                ])
                .finalize(&owner)
                .unwrap();

        // Replaceable kind 10015 (INTEREST_LIST): equal-timestamp tiebreak keeps lowest event id.
        let interest_a = EventBuilder::new(Kind::from(crate::utils::list_kinds::INTEREST_LIST), "a")
            .custom_created_at(Timestamp::from(300))
            .tag(Tag::hashtag("rust"))
            .finalize(&owner)
            .unwrap();
        let interest_b = EventBuilder::new(Kind::from(crate::utils::list_kinds::INTEREST_LIST), "b")
            .custom_created_at(Timestamp::from(300))
            .tag(Tag::hashtag("nostr"))
            .finalize(&owner)
            .unwrap();
        let expected_interest_id = interest_a.id.min(interest_b.id);

        let deduped = dedup_nip51_list_events(vec![
            old_people.clone(),
            new_people.clone(),
            other_people.clone(),
            interest_a,
            interest_b,
        ]);

        assert_eq!(deduped.len(), 3);
        let ids: HashSet<EventId> = deduped.iter().map(|e| e.id).collect();
        assert!(ids.contains(&new_people.id), "newest 30000:friends must survive");
        assert!(!ids.contains(&old_people.id), "stale 30000:friends must be dropped");
        assert!(ids.contains(&other_people.id), "distinct 30000:work must survive");
        assert!(
            ids.contains(&expected_interest_id),
            "equal-timestamp replaceable 10015 must keep lowest event id per NIP-01"
        );
    }

    #[test]
    fn custom_feed_rules_from_resolved_sources_keep_live_interest_set_hashtags() {
        use nostr::event::{FinalizeEvent, Tag};

        let def = FeedDefinition {
            id: "live-interest".to_string(),
            name: "Live Interest".to_string(),
            sources: vec![
                FeedSource::InterestSet {
                    identifier: "dev".to_string(),
                    name: "Dev".to_string(),
                    hashtags: vec!["rust".to_string()],
                },
                FeedSource::Hashtags {
                    tags: vec!["bitcoin".to_string()],
                },
            ],
            ..Default::default()
        };
        let resolved = ResolvedFeedSources {
            hashtags: vec![
                "rust".to_string(),
                "bitcoin".to_string(),
                "nostr".to_string(),
            ],
            has_tag_source: true,
            ..Default::default()
        };

        let keys = Keys::generate();
        let live_ev = EventBuilder::new(Kind::TextNote, "hello #nostr")
            .tag(Tag::hashtag("nostr"))
            .finalize(&keys)
            .unwrap();
        let rules = DynamicFeedRules::from_definition_and_hashtags(&def, resolved.hashtags.clone());
        let kept = classify_events_dynamic(vec![live_ev.clone()], &rules);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].event().id, live_ev.id);
    }

    #[test]
    fn apply_dvm_rank_order_preserves_non_chronological_dvm_ranking() {
        use nostr::event::FinalizeEvent;
        let keys = Keys::generate();
        let oldest_top = EventBuilder::new(Kind::TextNote, "rank 0 (oldest)")
            .custom_created_at(Timestamp::from(100))
            .finalize(&keys)
            .unwrap();
        let newest_second = EventBuilder::new(Kind::TextNote, "rank 1 (newest)")
            .custom_created_at(Timestamp::from(500))
            .finalize(&keys)
            .unwrap();
        let mid_third = EventBuilder::new(Kind::TextNote, "rank 2 (mid)")
            .custom_created_at(Timestamp::from(300))
            .finalize(&keys)
            .unwrap();
        let unranked = EventBuilder::new(Kind::TextNote, "unranked (very new)")
            .custom_created_at(Timestamp::from(900))
            .finalize(&keys)
            .unwrap();

        let mut dvm_rank = HashMap::new();
        dvm_rank.insert(oldest_top.id, 0);
        dvm_rank.insert(newest_second.id, 1);
        dvm_rank.insert(mid_third.id, 2);

        let mut items = vec![
            FeedItem::original(unranked.clone()),
            FeedItem::original(newest_second.clone()),
            FeedItem::original(mid_third.clone()),
            FeedItem::original(oldest_top.clone()),
        ];
        apply_dvm_rank_order(&mut items, &dvm_rank);
        let ids: Vec<EventId> = items.iter().map(|i| i.event().id).collect();
        assert_eq!(
            ids,
            vec![oldest_top.id, newest_second.id, mid_third.id, unranked.id]
        );
    }
}
