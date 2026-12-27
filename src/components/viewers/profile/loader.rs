use nostrblue_protocol::CompactSortExt;
use super::types::{
    dedupe_articles_by_address, LoadOutcome, MediaSubTab, ProfilePacksData, ProfileRelaysData,
    ProfileTab, ZapSubTab,
};
use crate::platform::timestamp::now_secs;
use crate::stores::stories_store::{self, StoryGroup, StoryPost};
use crate::stores::{auth_store, edit_cache, nostr_client, packs_store, profiles};
use crate::utils::article_meta::get_published_at;
use crate::utils::stories as story_wire;
use crate::utils::video_kinds::{horizontal_kinds, vertical_kinds};
use nostr::event::{Event as NostrEvent, EventId};
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const MUTUAL_KINDS: [Kind; 4] = [
    Kind::TextNote,
    Kind::Comment,
    Kind::LongFormTextNote,
    Kind::Custom(9802), // NIP-84 Highlight
];

/// Build a filter for the given tab type.
pub fn build_tab_filter(
    public_key: PublicKey,
    tab: &ProfileTab,
    until: Option<u64>,
    limit: usize,
) -> Filter {
    let mut filter = match tab {
        ProfileTab::Posts => Filter::new()
            .author(public_key)
            .kinds(vec![
                Kind::TextNote,
                Kind::Repost,
                Kind::GenericRepost,
                Kind::Comment,
                Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT),
            ])
            .limit(limit),
        ProfileTab::Replies => Filter::new()
            .author(public_key)
            .kinds(vec![Kind::TextNote, Kind::Comment])
            .limit(limit),
        ProfileTab::Mutual => Filter::new()
            .author(public_key)
            .kinds(MUTUAL_KINDS.to_vec())
            .limit(limit),
        ProfileTab::Articles => Filter::new()
            .author(public_key)
            .kind(Kind::LongFormTextNote)
            .limit(limit),
        ProfileTab::Events => Filter::new()
            .author(public_key)
            .kinds(vec![
                Kind::Custom(nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT),
                Kind::Custom(nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT),
                Kind::Custom(nostrblue_protocol::nip52::KIND_CALENDAR),
                Kind::Custom(nostrblue_protocol::nip52::KIND_AVAILABILITY_TEMPLATE),
            ])
            .limit(limit),
        ProfileTab::Media(MediaSubTab::Photos) => Filter::new()
            .author(public_key)
            .kind(Kind::Custom(20))
            .limit(limit),
        ProfileTab::Media(MediaSubTab::Videos) => Filter::new()
            .author(public_key)
            .kinds(horizontal_kinds())
            .limit(limit),
        ProfileTab::Media(MediaSubTab::Verts) => Filter::new()
            .author(public_key)
            .kinds(vertical_kinds())
            .limit(limit),
        ProfileTab::Likes => Filter::new()
            .author(public_key)
            .kind(Kind::Reaction)
            .limit(limit),
        ProfileTab::Zaps(ZapSubTab::Received) => Filter::new()
            .kind(Kind::ZapReceipt)
            .pubkey(public_key)
            .limit(limit),
        ProfileTab::Zaps(ZapSubTab::Sent) => Filter::new()
            .kind(Kind::ZapReceipt)
            .custom_tag(SingleLetterTag::from_char('P').unwrap(), public_key)
            .limit(limit),
        ProfileTab::Sites => Filter::new()
            .author(public_key)
            .kinds(
                nostrblue_protocol::nsite::DISCOVERABLE_SITE_KINDS
                    .iter()
                    .copied()
                    .map(Kind::from)
                    .collect::<Vec<_>>(),
            )
            .limit(limit),
        ProfileTab::Packs => Filter::new()
            .author(public_key)
            .kinds(vec![
                Kind::Custom(packs_store::STARTER_PACK_KIND),
                Kind::FollowSet,
            ])
            .limit(limit),
        ProfileTab::Relays => Filter::new()
            .author(public_key)
            .kinds(vec![
                Kind::RelayList,
                Kind::InboxRelays,
                Kind::Custom(crate::stores::media::blossom_store::KIND_USER_BLOSSOM_SERVERS),
            ])
            .limit(limit),
    };
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    filter
}

/// Returns `true` when an event belongs on the Profile `Posts` tab:
/// - NIP-18 reposts (`kind 6` and `kind 16`)
/// - `kind 1` notes that are NOT NIP-10 thread replies (quotes and mentions stay!)
/// - `kind 1111` NIP-73 topic root posts (not comment replies)
pub(crate) fn is_profile_post(event: &NostrEvent) -> bool {
    if crate::utils::repost::is_repost(event) {
        return true;
    }
    match event.kind {
        Kind::TextNote => !crate::utils::event::is_thread_reply(event),
        Kind::Comment => {
            crate::stores::topic_store::is_topic_post(event)
                && !crate::utils::event::is_thread_reply(event)
        }
        _ => false,
    }
}

/// Returns `true` when an event belongs on the Profile `Replies` tab:
/// - `kind 1` NIP-10 thread replies
/// - `kind 1111` comments / thread replies (excluding standalone NIP-73 topic roots)
pub(crate) fn is_profile_reply(event: &NostrEvent) -> bool {
    if crate::utils::repost::is_repost(event) {
        return false;
    }
    match event.kind {
        Kind::TextNote => crate::utils::event::is_thread_reply(event),
        Kind::Comment => {
            !(crate::stores::topic_store::is_topic_post(event)
                && !crate::utils::event::is_thread_reply(event))
        }
        _ => false,
    }
}

/// Filter and process events based on tab type.
pub fn process_tab_events(events: Vec<NostrEvent>, tab: &ProfileTab) -> Vec<NostrEvent> {
    match tab {
        ProfileTab::Posts => {
            let edit_kind = Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT);
            let (edits, display): (Vec<_>, Vec<_>) =
                events.into_iter().partition(|e| e.kind == edit_kind);
            if !edits.is_empty() {
                let event_map: HashMap<String, NostrEvent> = display
                    .iter()
                    .map(|e| (e.id.to_hex(), e.clone()))
                    .collect();
                edit_cache::apply_edits_to_event_map(&edits, &event_map);
            }
            display.into_iter().filter(is_profile_post).collect()
        }
        ProfileTab::Replies => events.into_iter().filter(is_profile_reply).collect(),
        ProfileTab::Articles | ProfileTab::Events | ProfileTab::Sites => {
            dedupe_articles_by_address(events)
        }
        // Active 24h stories render in the Living Hero Avatar + Photos Story
        // Frames strip, never duplicated inside the permanent photo/vert grids.
        ProfileTab::Media(MediaSubTab::Photos) | ProfileTab::Media(MediaSubTab::Verts) => {
            let mut events = events;
            crate::utils::stories::without_stories(&mut events);
            events
        }
        ProfileTab::Zaps(_) => events,
        _ => events,
    }
}

/// Merge a Likes page into existing Likes while strictly preserving newest-like-first
/// ordering (`reaction_times`) instead of overwriting with `event.created_at`.
pub(crate) fn merge_likes_preserving_order(
    existing_events: &[NostrEvent],
    existing_times: &HashMap<EventId, u64>,
    incoming_events: Vec<NostrEvent>,
    incoming_times: HashMap<EventId, u64>,
) -> (Vec<NostrEvent>, HashMap<EventId, u64>, usize) {
    let mut times = existing_times.clone();
    for (id, ts) in incoming_times {
        times
            .entry(id)
            .and_modify(|cur| *cur = (*cur).max(ts))
            .or_insert(ts);
    }
    let mut seen: HashSet<EventId> = existing_events.iter().map(|e| e.id).collect();
    let mut merged = existing_events.to_vec();
    let mut appended = 0usize;
    for ev in incoming_events {
        if seen.insert(ev.id) {
            merged.push(ev);
            appended += 1;
        }
    }
    merged.sort_compact_by(|a, b| {
        let ta = times.get(&a.id).copied().unwrap_or(0);
        let tb = times.get(&b.id).copied().unwrap_or(0);
        tb.cmp(&ta)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    (merged, times, appended)
}

pub async fn load_tab_events_db(
    pubkey: &str,
    tab: &ProfileTab,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    let public_key = crate::utils::nips::nip19::parse_pubkey(pubkey)
        .ok_or_else(|| format!("Invalid public key: {}", pubkey))?;
    if matches!(tab, ProfileTab::Likes) {
        return load_likes_db(public_key, until).await;
    }
    if matches!(tab, ProfileTab::Mutual) {
        let Some(viewer_pk) = auth_store::get_pubkey()
            .and_then(|s| crate::utils::nips::nip19::parse_pubkey(&s))
        else {
            return Ok(LoadOutcome {
                events: Vec::new(),
                reaction_times: HashMap::new(),
                oldest_cursor: None,
                relay_count: 0,
                reached_end: Some(true),
            });
        };
        return load_mutual_interactions_db(viewer_pk, public_key, until).await;
    }
    if matches!(tab, ProfileTab::Packs | ProfileTab::Relays) {
        return Ok(LoadOutcome {
            events: Vec::new(),
            reaction_times: HashMap::new(),
            oldest_cursor: None,
            relay_count: 0,
            reached_end: Some(true),
        });
    }
    let filter = build_tab_filter(public_key, tab, until, 100);
    let events = nostr_client::fetch_profile_events_db(filter).await?;
    // The cursor follows the raw tail's `created_at` (minus 1 for exclusive
    // NIP-01 `until`), so stories/edits filtered or sorted by `published_at`
    // below never corrupt backward pagination.
    let oldest_cursor = events
        .iter()
        .map(|e| e.created_at.as_secs())
        .min()
        .map(|ts| ts.saturating_sub(1));
    let mut processed = process_tab_events(events, tab);
    if matches!(tab, ProfileTab::Events) {
        crate::stores::calendar_store::cache_calendar_events(&processed);
    }
    if matches!(tab, ProfileTab::Articles) {
        processed.sort_compact_by_key(|e| std::cmp::Reverse(get_published_at(e)));
    } else {
        processed.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    }
    let mut seen_ids = HashSet::new();
    processed.retain(|e| seen_ids.insert(e.id));
    log::info!("DB Phase: loaded {} {:?} events", processed.len(), tab);
    Ok(LoadOutcome {
        events: processed,
        reaction_times: HashMap::new(),
        oldest_cursor,
        relay_count: 0,
        reached_end: None,
    })
}

/// One page of what a profile liked, newest like first: its reactions, then
/// the events they point at.
async fn load_likes<FR, FF, FutR, FutF>(
    public_key: PublicKey,
    until: Option<u64>,
    fetch_reactions: FR,
    fetch_liked: FF,
) -> std::result::Result<LoadOutcome, String>
where
    FR: Fn(Filter) -> FutR,
    FF: Fn(Filter) -> FutF,
    FutR: std::future::Future<Output = std::result::Result<Vec<NostrEvent>, String>>,
    FutF: std::future::Future<Output = std::result::Result<Vec<NostrEvent>, String>>,
{
    const REACTIONS_LIMIT: usize = 50;
    let mut filter = Filter::new()
        .author(public_key)
        .kind(Kind::Reaction)
        .limit(REACTIONS_LIMIT);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let reactions = fetch_reactions(filter).await?;
    let relay_count = reactions.len();
    let empty = |relay_count| LoadOutcome {
        events: Vec::new(),
        reaction_times: HashMap::new(),
        oldest_cursor: None,
        relay_count,
        reached_end: None,
    };
    if reactions.is_empty() {
        return Ok(empty(0));
    }
    // When each liked event was liked (keep newest reaction per target).
    let mut reaction_times: HashMap<EventId, u64> = HashMap::new();
    for reaction in &reactions {
        let ts = reaction.created_at.as_secs();
        for event_id in reaction.tags.event_ids() {
            reaction_times
                .entry(event_id)
                .and_modify(|cur| *cur = (*cur).max(ts))
                .or_insert(ts);
        }
    }
    if reaction_times.is_empty() {
        log::info!("No event IDs found in reactions");
        return Ok(empty(relay_count));
    }
    let liked_ids: Vec<EventId> = reaction_times.keys().copied().collect();
    let mut events = fetch_liked(Filter::new().ids(liked_ids).limit(500)).await?;
    // Newest like first.
    events.sort_compact_by(|a, b| {
        let ta = reaction_times.get(&a.id).copied().unwrap_or(0);
        let tb = reaction_times.get(&b.id).copied().unwrap_or(0);
        tb.cmp(&ta)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    log::info!("Loaded {} liked events", events.len());
    let oldest_cursor = reactions
        .iter()
        .map(|r| r.created_at.as_secs())
        .min()
        .map(|ts| ts.saturating_sub(1));
    Ok(LoadOutcome {
        events,
        reaction_times,
        oldest_cursor,
        relay_count,
        reached_end: None,
    })
}

/// The local database's copy of a profile's likes.
pub async fn load_likes_db(
    public_key: PublicKey,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    load_likes(
        public_key,
        until,
        nostr_client::fetch_profile_events_db,
        nostr_client::fetch_profile_events_db,
    )
    .await
}

/// A profile's likes from the relays.
pub async fn load_likes_relays(
    public_key: PublicKey,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    let pubkey = public_key.to_hex();
    load_likes(
        public_key,
        until,
        |filter| nostr_client::fetch_profile_events_targeted(&pubkey, filter, Duration::from_secs(10)),
        |filter| async move {
            const WINDOW: Duration = Duration::from_secs(10);
            let wanted: Vec<EventId> = filter.ids.iter().flatten().copied().collect();
            let mut found =
                nostr_client::fetch_events_from_connected_relays(filter.clone(), WINDOW).await?;
            let mut have: HashSet<EventId> = found.iter().map(|event| event.id).collect();
            let missing: Vec<EventId> = wanted.into_iter().filter(|id| !have.contains(id)).collect();
            if !missing.is_empty() {
                log::info!(
                    "Fetching {} missing liked events via gossip fallback",
                    missing.len()
                );
                let gossip = Filter::new().ids(missing).limit(100);
                match nostr_client::fetch_profile_events_from_relays(gossip, WINDOW).await {
                    Ok(events) => {
                        let before = found.len();
                        found.extend(events.into_iter().filter(|event| have.insert(event.id)));
                        log::info!("Recovered {} events via gossip", found.len() - before);
                    }
                    Err(e) => log::warn!("Gossip fallback failed for liked events: {}", e),
                }
            }
            Ok(found)
        },
    )
    .await
}

fn mutual_interaction_filters(
    viewer_pk: PublicKey,
    profile_pk: PublicKey,
    until: Option<u64>,
    limit: usize,
) -> (Filter, Filter) {
    let mut from_viewer = Filter::new()
        .author(viewer_pk)
        .pubkey(profile_pk)
        .kinds(MUTUAL_KINDS.to_vec())
        .limit(limit);
    let mut from_profile = Filter::new()
        .author(profile_pk)
        .pubkey(viewer_pk)
        .kinds(MUTUAL_KINDS.to_vec())
        .limit(limit);
    if let Some(until_ts) = until {
        let ts = Timestamp::from(until_ts);
        from_viewer = from_viewer.until(ts);
        from_profile = from_profile.until(ts);
    }
    (from_viewer, from_profile)
}

/// 2-way mutual interactions from the local SDK database.
pub async fn load_mutual_interactions_db(
    viewer_pk: PublicKey,
    profile_pk: PublicKey,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    let (from_viewer, from_profile) = mutual_interaction_filters(viewer_pk, profile_pk, until, 50);
    let (r1, r2) = futures::future::join(
        nostr_client::fetch_profile_events_db(from_viewer),
        nostr_client::fetch_profile_events_db(from_profile),
    )
    .await;
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    for ev in r1.unwrap_or_default().into_iter().chain(r2.unwrap_or_default()) {
        if seen.insert(ev.id) {
            merged.push(ev);
        }
    }
    merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    let oldest_cursor = merged
        .last()
        .map(|e| e.created_at.as_secs().saturating_sub(1));
    Ok(LoadOutcome {
        events: merged,
        reaction_times: HashMap::new(),
        oldest_cursor,
        relay_count: 0,
        reached_end: None,
    })
}

/// 2-way mutual interactions from relays: viewer's posts tagging profile +
/// profile's posts tagging viewer, deduplicated and chronologically merged.
pub async fn load_mutual_interactions_relays(
    viewer_pk: PublicKey,
    profile_pk: PublicKey,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    const LEG_LIMIT: usize = 50;
    let viewer_hex = viewer_pk.to_hex();
    let profile_hex = profile_pk.to_hex();
    let (from_viewer, from_profile) =
        mutual_interaction_filters(viewer_pk, profile_pk, until, LEG_LIMIT);
    let (r1, r2) = futures::future::join(
        nostr_client::fetch_profile_events_targeted(
            &viewer_hex,
            from_viewer,
            Duration::from_secs(10),
        ),
        nostr_client::fetch_profile_events_targeted(
            &profile_hex,
            from_profile,
            Duration::from_secs(10),
        ),
    )
    .await;
    let v_events = r1.unwrap_or_default();
    let p_events = r2.unwrap_or_default();
    let leg_max = v_events.len().max(p_events.len());
    let mut merged = Vec::new();
    let mut seen = HashSet::new();
    for ev in v_events.into_iter().chain(p_events) {
        if seen.insert(ev.id) {
            merged.push(ev);
        }
    }
    merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    let oldest_cursor = merged
        .last()
        .map(|e| e.created_at.as_secs().saturating_sub(1));
    Ok(LoadOutcome {
        events: merged,
        reaction_times: HashMap::new(),
        oldest_cursor,
        relay_count: leg_max,
        reached_end: Some(leg_max < LEG_LIMIT),
    })
}

/// Single shared 24h author-stories fetch powering both the Living Hero Avatar
/// `StoryRing` and the Media → Photos Story Frames strip.
pub async fn load_profile_active_stories(profile_pk: PublicKey) -> Option<StoryGroup> {
    let profile_hex = profile_pk.to_hex();
    let now = now_secs();
    let since = now.saturating_sub(story_wire::STORY_WINDOW_SECS);
    let labels: Vec<String> = story_wire::STORY_LABELS
        .iter()
        .map(|l| (*l).to_string())
        .collect();
    let filter = Filter::new()
        .author(profile_pk)
        .kinds([
            Kind::Custom(story_wire::KIND_PICTURE),
            Kind::Custom(story_wire::KIND_SHORT_VIDEO),
        ])
        .custom_tags(SingleLetterTag::UPPERCASE_L, labels)
        .since(Timestamp::from(since))
        .limit(30);

    let (db_events, relay_events) = futures::future::join(
        nostr_client::fetch_profile_events_db(filter.clone()),
        nostr_client::fetch_profile_events_targeted(&profile_hex, filter, Duration::from_secs(6)),
    )
    .await;

    let mut posts: Vec<StoryPost> = Vec::new();
    for ev in db_events
        .unwrap_or_default()
        .into_iter()
        .chain(relay_events.unwrap_or_default())
    {
        if let Some(post) = StoryPost::parse(&ev)
            && post.author == profile_hex
            && !post.is_expired(now)
        {
            posts.push(post);
        }
    }

    // Include any already-decrypted active Close Friends stories from this author.
    for priv_story in crate::stores::close_friends_store::snapshot_active_private_stories() {
        if priv_story.author == profile_hex {
            let post = StoryPost::from_private_rumor(&priv_story);
            if !post.is_expired(now) {
                posts.push(post);
            }
        }
    }

    stories_store::group_stories(posts)
        .into_iter()
        .find(|g| g.author == profile_hex && !g.stories.is_empty())
}

/// Fetch an author's published NIP-65 read/write relays (`10002`), NIP-17 DM
/// inbox relays (`10050`), and BUD-03 Blossom media servers (`10063`).
pub async fn load_profile_relays(profile_pk: PublicKey) -> ProfileRelaysData {
    let Some(client) = nostr_client::get_client() else {
        return ProfileRelaysData {
            loaded: true,
            ..Default::default()
        };
    };
    let (relay_meta, blossom_urls) = futures::future::join(
        crate::stores::relay::nip65::fetch_relay_list(profile_pk, client),
        crate::stores::media::blossom_uri::fetch_author_servers(&profile_pk),
    )
    .await;

    let mut read = Vec::new();
    let mut write = Vec::new();
    let mut dm = Vec::new();
    if let Ok(meta) = relay_meta {
        for cfg in meta.relays {
            if cfg.read && !read.contains(&cfg.url) {
                read.push(cfg.url.clone());
            }
            if cfg.write && !write.contains(&cfg.url) {
                write.push(cfg.url.clone());
            }
        }
        for url in meta.dm_relays {
            if !dm.contains(&url) {
                dm.push(url);
            }
        }
    }
    let mut blossom = Vec::new();
    for url in blossom_urls {
        let s = url.to_string();
        if !blossom.contains(&s) {
            blossom.push(s);
        }
    }
    ProfileRelaysData {
        read,
        write,
        dm,
        blossom,
        loaded: true,
    }
}

/// Returns `true` if a Kind-30000 People List event has at least one public `p` tag.
pub(crate) fn is_public_people_list(event: &NostrEvent) -> bool {
    event.kind == Kind::FollowSet
        && event.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(|v| v.as_str()) == Some("p")
                && s.get(1).and_then(|pk| PublicKey::from_hex(pk).ok()).is_some()
        })
}

/// Fetch an author's Kind-39089 Follow Packs and public Kind-30000 People Lists.
pub async fn load_profile_packs_and_lists(profile_pk: PublicKey) -> ProfilePacksData {
    let hex = profile_pk.to_hex();
    let lists_filter = Filter::new()
        .author(profile_pk)
        .kind(Kind::FollowSet)
        .limit(30);

    let (packs_res, lists_res) = futures::future::join(
        packs_store::fetch_packs_by_author(&hex, 30),
        nostr_client::fetch_profile_events_targeted(&hex, lists_filter, Duration::from_secs(8)),
    )
    .await;

    let packs = packs_res.unwrap_or_default();
    let mut lists = dedupe_articles_by_address(
        lists_res
            .unwrap_or_default()
            .into_iter()
            .filter(is_public_people_list)
            .collect(),
    );
    lists.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));

    // Prefetch first 5 member profiles of every pack and public list so avatar
    // stacks hydrate smoothly.
    let mut prefetch = HashSet::new();
    for pack in &packs {
        for m in pack.members.iter().take(5) {
            prefetch.insert(m.pubkey.clone());
        }
    }
    for list in &lists {
        for tag in list.tags.iter().filter(|t| {
            t.as_slice().first().map(|v| v.as_str()) == Some("p")
        }).take(5) {
            if let Some(pk) = tag.as_slice().get(1) {
                prefetch.insert(pk.clone());
            }
        }
    }
    if !prefetch.is_empty() {
        let pks: Vec<String> = prefetch.into_iter().collect();
        crate::platform::spawn::spawn_forever_catch_unwind("profile_packs_prefetch", async move {
            profiles::prefetch_profiles(pks).await;
        });
    }

    ProfilePacksData {
        packs,
        lists,
        loaded: true,
    }
}

pub async fn load_tab_events(
    pubkey: &str,
    tab: &ProfileTab,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    let public_key = crate::utils::nips::nip19::parse_pubkey(pubkey)
        .ok_or_else(|| format!("Invalid public key: {}", pubkey))?;
    let hex_pk = public_key.to_hex();
    const TARGET_COUNT: usize = 50;
    match tab {
        ProfileTab::Posts | ProfileTab::Replies => {
            load_notes_page(public_key, &hex_pk, tab, until).await
        }
        ProfileTab::Mutual => {
            let Some(viewer_pk) = auth_store::get_pubkey()
                .and_then(|s| crate::utils::nips::nip19::parse_pubkey(&s))
            else {
                return Ok(LoadOutcome {
                    events: Vec::new(),
                    reaction_times: HashMap::new(),
                    oldest_cursor: None,
                    relay_count: 0,
                    reached_end: Some(true),
                });
            };
            load_mutual_interactions_relays(viewer_pk, public_key, until).await
        }
        ProfileTab::Articles => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let events = nostr_client::fetch_profile_events_targeted(
                &hex_pk,
                filter,
                Duration::from_secs(10),
            )
            .await
            .map_err(|e| format!("Failed to fetch events: {}", e))?;
            let relay_count = events.len();
            // NIP-01 `until` filters on `created_at`, never `published_at`.
            let oldest_cursor = events
                .iter()
                .map(|e| e.created_at.as_secs())
                .min()
                .map(|ts| ts.saturating_sub(1));
            let mut deduplicated = dedupe_articles_by_address(events);
            deduplicated.sort_compact_by_key(|e| std::cmp::Reverse(get_published_at(e)));
            log::info!("Loaded {} articles (after dedup)", deduplicated.len());
            Ok(LoadOutcome {
                events: deduplicated,
                reaction_times: HashMap::new(),
                oldest_cursor,
                relay_count,
                reached_end: Some(relay_count < TARGET_COUNT),
            })
        }
        ProfileTab::Events => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let events = nostr_client::fetch_profile_events_targeted(
                &hex_pk,
                filter,
                Duration::from_secs(10),
            )
            .await
            .map_err(|e| format!("Failed to fetch events: {}", e))?;
            let relay_count = events.len();
            let oldest_cursor = events
                .iter()
                .map(|e| e.created_at.as_secs())
                .min()
                .map(|ts| ts.saturating_sub(1));
            let mut deduplicated = dedupe_articles_by_address(events);
            crate::stores::calendar_store::cache_calendar_events(&deduplicated);
            deduplicated.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
            Ok(LoadOutcome {
                events: deduplicated,
                reaction_times: HashMap::new(),
                oldest_cursor,
                relay_count,
                reached_end: Some(relay_count < TARGET_COUNT),
            })
        }
        ProfileTab::Media(MediaSubTab::Photos) => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let events = nostr_client::fetch_profile_events_targeted(
                &hex_pk,
                filter,
                Duration::from_secs(10),
            )
            .await
            .map_err(|e| format!("Failed to fetch events: {}", e))?;
            // Cursor and end verdict from the raw page; stories out of the grid.
            let relay_count = events.len();
            let mut event_vec: Vec<NostrEvent> = events.into_iter().collect();
            event_vec.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            let oldest_cursor = event_vec
                .last()
                .map(|e| e.created_at.as_secs().saturating_sub(1));
            let reached_end = event_vec.len() < TARGET_COUNT;
            crate::utils::stories::without_stories(&mut event_vec);
            log::info!("Loaded {} photos", event_vec.len());
            Ok(LoadOutcome {
                events: event_vec,
                reaction_times: HashMap::new(),
                oldest_cursor,
                relay_count,
                reached_end: Some(reached_end),
            })
        }
        ProfileTab::Media(sub @ (MediaSubTab::Videos | MediaSubTab::Verts)) => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let mut events = fetch_media_video_events_merged(&hex_pk, filter)
                .await
                .map_err(|e| format!("Failed to fetch events: {}", e))?;
            let relay_count = events.len();
            let oldest_cursor = events
                .last()
                .map(|e| e.created_at.as_secs().saturating_sub(1));
            let reached_end = match sub {
                MediaSubTab::Verts => Some(events.len() < TARGET_COUNT),
                MediaSubTab::Videos | MediaSubTab::Photos => None,
            };
            crate::utils::stories::without_stories(&mut events);
            Ok(LoadOutcome {
                events,
                reaction_times: HashMap::new(),
                oldest_cursor,
                relay_count,
                reached_end,
            })
        }
        ProfileTab::Likes => load_likes_relays(public_key, until).await,
        ProfileTab::Zaps(sub) => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let purpose = match sub {
                ZapSubTab::Received => crate::stores::relay::coverage::RelayPurpose::Read,
                ZapSubTab::Sent => crate::stores::relay::coverage::RelayPurpose::Write,
            };
            let events = nostr_client::fetch_profile_events_targeted_for(
                &hex_pk,
                purpose,
                filter,
                Duration::from_secs(10),
            )
            .await
            .map_err(|e| format!("Failed to fetch zaps: {}", e))?;
            let relay_count = events.len();
            let mut event_vec: Vec<NostrEvent> = events.into_iter().collect();
            event_vec.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            log::info!("Loaded {} zaps", event_vec.len());
            let oldest_cursor = event_vec
                .last()
                .map(|e| e.created_at.as_secs().saturating_sub(1));
            Ok(LoadOutcome {
                events: event_vec,
                reaction_times: HashMap::new(),
                oldest_cursor,
                relay_count,
                reached_end: None,
            })
        }
        ProfileTab::Sites => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let events = nostr_client::fetch_profile_events_targeted(
                &hex_pk,
                filter,
                Duration::from_secs(10),
            )
            .await
            .map_err(|e| format!("Failed to fetch sites: {}", e))?;
            let relay_count = events.len();
            let oldest_cursor = events
                .iter()
                .map(|e| e.created_at.as_secs())
                .min()
                .map(|ts| ts.saturating_sub(1));
            let mut deduped = dedupe_articles_by_address(events);
            deduped.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
            Ok(LoadOutcome {
                events: deduped,
                reaction_times: HashMap::new(),
                oldest_cursor,
                relay_count,
                reached_end: Some(relay_count < TARGET_COUNT),
            })
        }
        ProfileTab::Packs | ProfileTab::Relays => Ok(LoadOutcome {
            events: Vec::new(),
            reaction_times: HashMap::new(),
            oldest_cursor: None,
            relay_count: 0,
            reached_end: Some(true),
        }),
    }
}

/// One page of a profile's notes: its posts (reposts + non-reply notes + topic
/// roots, with NIP-41 edits applied) or its replies (`kind 1` replies + `kind
/// 1111` comments).
async fn load_notes_page(
    public_key: PublicKey,
    hex_pk: &str,
    tab: &ProfileTab,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    const TARGET_COUNT: usize = 50;
    const MAX_FETCH_LIMIT: usize = 500;
    let mut page: Vec<NostrEvent> = Vec::new();
    let mut current_until = until;
    let mut total_fetched = 0;
    let mut hit_end = false;
    let mut broadened = false;
    while page.len() < TARGET_COUNT && total_fetched < MAX_FETCH_LIMIT {
        let filter = build_tab_filter(public_key, tab, current_until, 100);
        let mut events = nostr_client::fetch_profile_events_targeted(
            hex_pk,
            filter.clone(),
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| format!("Failed to fetch events: {}", e))?;
        let mut events_len = events.len();
        if page.len() + events_len < TARGET_COUNT && !broadened {
            broadened = true;
            log::info!(
                "{tab:?} page left target short ({} + {} < {}) — sweeping connected pool once",
                page.len(),
                events_len,
                TARGET_COUNT
            );
            match nostr_client::fetch_events_from_connected_relays_background(
                filter,
                Duration::from_secs(10),
            )
            .await
            {
                Ok(pool_events) if !pool_events.is_empty() => {
                    events.extend(pool_events);
                    let mut seen = HashSet::new();
                    events.retain(|e| seen.insert(e.id));
                    events.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
                    events_len = events.len();
                }
                Ok(_) => {}
                Err(e) => log::warn!("Broaden pass failed: {}", e),
            }
        }
        if events_len == 0 {
            hit_end = true;
            break;
        }
        total_fetched += events_len;
        let oldest_event_ts = events.last().map(|e| e.created_at.as_secs());
        page.extend(process_tab_events(events, tab));
        if let Some(ts) = oldest_event_ts {
            if ts == 0 {
                hit_end = true;
                break;
            }
            current_until = Some(ts.saturating_sub(1));
        }
        if events_len < 100 {
            hit_end = true;
            break;
        }
    }
    page.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    let mut seen_ids = HashSet::new();
    page.retain(|e| seen_ids.insert(e.id));
    log::info!(
        "Loaded {} {tab:?} events (fetched {} total events, hit_end={})",
        page.len(),
        total_fetched,
        hit_end
    );
    let oldest_cursor = page
        .last()
        .map(|e| e.created_at.as_secs().saturating_sub(1));
    Ok(LoadOutcome {
        events: page,
        reaction_times: HashMap::new(),
        oldest_cursor,
        relay_count: if hit_end { 0 } else { total_fetched },
        reached_end: None,
    })
}

/// Fetch Media video-tab events (Videos/Verts) merging the author's NIP-65
/// write relays with the specialty video relay.
async fn fetch_media_video_events_merged(
    hex_pk: &str,
    filter: Filter,
) -> std::result::Result<Vec<NostrEvent>, String> {
    use futures::future::join;

    let np65_fut =
        nostr_client::fetch_profile_events_targeted(hex_pk, filter.clone(), Duration::from_secs(10));
    let video_fut = async {
        let client = nostr_client::get_client().ok_or("Client not initialized")?;
        crate::stores::relay::ensure_video_relay_connected_bounded(&client, Duration::from_secs(5))
            .await;
        crate::stores::relay::fetch_events_from_relays(
            &client,
            filter,
            vec![crate::stores::relay::specialty::urls::VIDEO.to_string()],
            Duration::from_secs(5),
        )
        .await
    };

    let (np65_res, video_res) = join(np65_fut, video_fut).await;

    let mut merged: Vec<NostrEvent> = Vec::new();
    let mut seen: HashSet<EventId> = HashSet::new();
    let mut first_err: Option<String> = None;
    let mut any_ok = false;

    match np65_res {
        Ok(events) => {
            any_ok = true;
            for event in events {
                if seen.insert(event.id) {
                    merged.push(event);
                }
            }
        }
        Err(e) => {
            log::warn!("NIP-65 video relay fetch failed: {}", e);
            first_err = Some(e);
        }
    }
    match video_res {
        Ok(video_events) => {
            any_ok = true;
            for event in video_events {
                if seen.insert(event.id) {
                    merged.push(event);
                }
            }
        }
        Err(e) => {
            log::warn!("Video specialty relay fetch failed: {}", e);
            if first_err.is_none() {
                first_err = Some(e);
            }
        }
    }
    if !any_ok {
        return Err(first_err.unwrap_or_else(|| "Video relay fetches failed".to_string()));
    }
    merged.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    Ok(merged)
}

/// Batch prefetch author metadata for all events.
pub async fn prefetch_author_metadata(events: &[NostrEvent]) {
    use crate::utils::profile_prefetch;
    profile_prefetch::prefetch_event_authors(events).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};

    #[test]
    fn posts_vs_replies_keeps_quotes_mentions_generic_reposts_and_topic_roots() {
        let keys = Keys::generate();
        let target = EventBuilder::new(Kind::TextNote, "quoted note")
            .finalize(&keys)
            .unwrap();

        // Quote/mention with marked `mention` `e` tag stays in Posts, not Replies.
        let mention_note = EventBuilder::new(Kind::TextNote, "check this out")
            .tag(Tag::parse(["e", &target.id.to_hex(), "", "mention"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(is_profile_post(&mention_note));
        assert!(!is_profile_reply(&mention_note));

        // NIP-18 `q` quote tag stays in Posts.
        let quote_note = EventBuilder::new(Kind::TextNote, "quoting")
            .tag(Tag::parse(["q", &target.id.to_hex()]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(is_profile_post(&quote_note));
        assert!(!is_profile_reply(&quote_note));

        // Real NIP-10 reply goes to Replies, not Posts.
        let reply_note = EventBuilder::new(Kind::TextNote, "replied")
            .tag(Tag::parse(["e", &target.id.to_hex(), "", "reply"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(!is_profile_post(&reply_note));
        assert!(is_profile_reply(&reply_note));

        // Kind-16 generic repost stays in Posts.
        let generic_repost = EventBuilder::new(Kind::GenericRepost, "")
            .tag(Tag::event(target.id))
            .finalize(&keys)
            .unwrap();
        assert!(is_profile_post(&generic_repost));
        assert!(!is_profile_reply(&generic_repost));

        // Kind-1111 NIP-73 topic root stays in Posts; Kind-1111 comment reply goes to Replies.
        let topic_root = EventBuilder::new(Kind::Comment, "topic start")
            .tag(Tag::parse(["I", "#nostr"]).unwrap())
            .tag(Tag::parse(["K", "#"]).unwrap())
            .tag(Tag::parse(["i", "#nostr"]).unwrap())
            .tag(Tag::parse(["k", "#"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(is_profile_post(&topic_root));
        assert!(!is_profile_reply(&topic_root));

        let comment_reply = EventBuilder::new(Kind::Comment, "comment on post")
            .tag(Tag::parse(["E", &target.id.to_hex()]).unwrap())
            .tag(Tag::parse(["e", &target.id.to_hex()]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(!is_profile_post(&comment_reply));
        assert!(is_profile_reply(&comment_reply));
    }

    #[test]
    fn merge_likes_preserves_reaction_timestamp_order() {
        let keys = Keys::generate();
        let old_note_liked_recently = EventBuilder::new(Kind::TextNote, "old note")
            .custom_created_at(Timestamp::from(1000))
            .finalize(&keys)
            .unwrap();
        let new_note_liked_earlier = EventBuilder::new(Kind::TextNote, "new note")
            .custom_created_at(Timestamp::from(9000))
            .finalize(&keys)
            .unwrap();

        let existing = vec![new_note_liked_earlier.clone()];
        let mut existing_times = HashMap::new();
        existing_times.insert(new_note_liked_earlier.id, 20_000);

        let mut incoming_times = HashMap::new();
        incoming_times.insert(old_note_liked_recently.id, 30_000);

        let (merged, _times, appended) = merge_likes_preserving_order(
            &existing,
            &existing_times,
            vec![old_note_liked_recently.clone()],
            incoming_times,
        );
        assert_eq!(appended, 1);
        assert_eq!(merged[0].id, old_note_liked_recently.id);
        assert_eq!(merged[1].id, new_note_liked_earlier.id);
    }
}
