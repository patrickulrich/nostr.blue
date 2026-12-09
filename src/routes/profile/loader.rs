use super::types::{LoadOutcome, MediaSubTab, ProfileTab, ZapSubTab, dedupe_articles_by_address};
use crate::stores::{edit_cache, nostr_client};
use crate::utils::article_meta::get_published_at;
use crate::utils::video_kinds::{horizontal_kinds, vertical_kinds};
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::collections::HashMap;
use std::time::Duration;

/// Build a filter for the given tab type
pub fn build_tab_filter(
    public_key: PublicKey,
    tab: &ProfileTab,
    until: Option<u64>,
    limit: usize,
) -> Filter {
    let mut filter = match tab {
        ProfileTab::Posts => Filter::new()
            .author(public_key)
            .kinds(vec![Kind::TextNote, Kind::Repost, Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT)])
            .limit(limit),
        ProfileTab::Replies => Filter::new()
            .author(public_key)
            .kind(Kind::TextNote)
            .limit(limit),
        ProfileTab::Articles => Filter::new()
            .author(public_key)
            .kind(Kind::LongFormTextNote)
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
    };
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    filter
}
/// Filter and process events based on tab type
pub fn process_tab_events(events: Vec<NostrEvent>, tab: &ProfileTab) -> Vec<NostrEvent> {
    match tab {
        ProfileTab::Posts => {
            let edit_kind = Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT);
            let (edits, display): (Vec<_>, Vec<_>) = events.into_iter().partition(|e| e.kind == edit_kind);
            if !edits.is_empty() {
                let event_map: HashMap<String, NostrEvent> = display.iter().map(|e| (e.id.to_hex(), e.clone())).collect();
                edit_cache::apply_edits_to_event_map(&edits, &event_map);
            }
            display.into_iter().filter(|e| {
                if e.kind == Kind::Repost {
                    return true;
                }
                e.tags.event_ids().next().is_none()
            }).collect()
        }
        ProfileTab::Replies => events
            .into_iter()
            .filter(|e| e.kind != Kind::Repost && e.tags.event_ids().next().is_some())
            .collect(),
        ProfileTab::Articles => dedupe_articles_by_address(events),
        // Stories live in the rail, never in these grids.
        ProfileTab::Media(MediaSubTab::Photos) | ProfileTab::Media(MediaSubTab::Verts) => {
            let mut events = events;
            crate::utils::stories::without_stories(&mut events);
            events
        }
        ProfileTab::Zaps(_) => events,
        _ => events,
    }
}
pub async fn load_tab_events_db(
    pubkey: &str,
    tab: &ProfileTab,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    let public_key = crate::utils::nip19_urls::parse_profile_id(pubkey)
        .ok_or_else(|| format!("Invalid public key: {}", pubkey))?;
    if matches!(tab, ProfileTab::Likes) {
        return load_likes_db(public_key, until).await;
    }
    let filter = build_tab_filter(public_key, tab, until, 100);
    let events = nostr_client::fetch_profile_events_db(filter).await?;
    // The cursor follows the raw tail, so a page whose stories were all
    // filtered out below still advances.
    let oldest_cursor = events.last().map(|e| e.created_at.as_secs());
    let mut processed = process_tab_events(events, tab);
    if matches!(tab, ProfileTab::Articles) {
        processed.sort_by_key(|e| std::cmp::Reverse(get_published_at(e)));
    } else {
        processed.sort_by_key(|e| std::cmp::Reverse(e.created_at));
    }
    let mut seen_ids = std::collections::HashSet::new();
    processed.retain(|e| seen_ids.insert(e.id));
    let oldest_cursor = if matches!(tab, ProfileTab::Articles) {
        processed.last().map(get_published_at)
    } else {
        oldest_cursor
    };
    log::info!("DB Phase: loaded {} {:?} events", processed.len(), tab);
    Ok(LoadOutcome {
        events: processed,
        oldest_cursor,
        relay_count: 0,
        reached_end: None,
    })
}
/// One page of what a profile liked, newest like first: its reactions, then
/// the events they point at. `fetch_reactions` reads the profile's own
/// reactions; `fetch_liked` reads the events by id — the two may go to
/// different relays.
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
        oldest_cursor: None,
        relay_count,
        reached_end: None,
    };
    if reactions.is_empty() {
        return Ok(empty(0));
    }
    // When each liked event was liked.
    let mut reaction_times: HashMap<String, u64> = HashMap::new();
    for reaction in &reactions {
        for event_id in reaction.tags.event_ids() {
            reaction_times.insert(event_id.to_hex(), reaction.created_at.as_secs());
        }
    }
    if reaction_times.is_empty() {
        log::info!("No event IDs found in reactions");
        return Ok(empty(relay_count));
    }
    let liked_ids: Vec<EventId> = reactions
        .iter()
        .flat_map(|reaction| reaction.tags.event_ids())
        .collect();
    let liked = fetch_liked(Filter::new().ids(liked_ids).limit(500)).await?;
    let mut events = liked;
    // Newest like first.
    let liked_at = |event: &NostrEvent| reaction_times.get(&event.id.to_hex()).copied().unwrap_or(0);
    events.sort_by_key(|event| std::cmp::Reverse(liked_at(event)));
    log::info!("Loaded {} liked events", events.len());
    let oldest_cursor = events
        .last()
        .and_then(|event| reaction_times.get(&event.id.to_hex()).copied());
    Ok(LoadOutcome {
        events,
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
    load_likes(public_key, until, nostr_client::fetch_profile_events_db, nostr_client::fetch_profile_events_db)
        .await
}

/// A profile's likes from the relays: the reactions from the profile's own
/// relays, the liked events from the connected pool and — for the ones it
/// does not hold — from wherever the author is read.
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
            let mut found = nostr_client::fetch_events_from_connected_relays(filter.clone(), WINDOW).await?;
            let mut have: std::collections::HashSet<EventId> = found.iter().map(|event| event.id).collect();
            let missing: Vec<EventId> = wanted.into_iter().filter(|id| !have.contains(id)).collect();
            if !missing.is_empty() {
                log::info!("Fetching {} missing liked events via gossip fallback", missing.len());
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

pub async fn load_tab_events(
    pubkey: &str,
    tab: &ProfileTab,
    until: Option<u64>,
) -> std::result::Result<LoadOutcome, String> {
    let public_key = crate::utils::nip19_urls::parse_profile_id(pubkey)
        .ok_or_else(|| format!("Invalid public key: {}", pubkey))?;
    const TARGET_COUNT: usize = 50;
    match tab {
        ProfileTab::Posts | ProfileTab::Replies => {
            load_notes_page(public_key, pubkey, tab, until).await
        }
        ProfileTab::Articles => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let events =
                nostr_client::fetch_profile_events_targeted(pubkey, filter, Duration::from_secs(10))
                    .await
                    .map_err(|e| format!("Failed to fetch events: {}", e))?;
            let relay_count = events.len();
            let mut deduplicated = dedupe_articles_by_address(events);
            deduplicated.sort_by_key(|e| std::cmp::Reverse(get_published_at(e)));
            log::info!("Loaded {} articles (after dedup)", deduplicated.len());
            let oldest_cursor = deduplicated.last().map(get_published_at);
            Ok(LoadOutcome {
                events: deduplicated,
                oldest_cursor,
                relay_count,
                reached_end: None,
            })
        }
        ProfileTab::Media(MediaSubTab::Photos) => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let events =
                nostr_client::fetch_profile_events_targeted(pubkey, filter, Duration::from_secs(10))
                    .await
                    .map_err(|e| format!("Failed to fetch events: {}", e))?;
            // Cursor and end verdict from the raw page; stories out of the grid.
            let relay_count = events.len();
            let mut event_vec: Vec<NostrEvent> = events.into_iter().collect();
            event_vec.sort_by_key(|b| std::cmp::Reverse(b.created_at));
            let oldest_cursor = event_vec.last().map(|e| e.created_at.as_secs());
            let reached_end = event_vec.len() < TARGET_COUNT;
            crate::utils::stories::without_stories(&mut event_vec);
            log::info!("Loaded {} photos", event_vec.len());
            Ok(LoadOutcome {
                events: event_vec,
                oldest_cursor,
                relay_count,
                reached_end: Some(reached_end),
            })
        }
        ProfileTab::Media(sub @ (MediaSubTab::Videos | MediaSubTab::Verts)) => {
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let mut events = fetch_media_video_events_merged(pubkey, filter)
                .await
                .map_err(|e| format!("Failed to fetch events: {}", e))?;
            let relay_count = events.len();
            let oldest_cursor = events.last().map(|e| e.created_at.as_secs());
            // Verts' end verdict is the raw page's; stories leave the page
            // after it (and never were among videos, which are kind 21 and
            // 34235). Videos keep the progress rule.
            let reached_end = match sub {
                MediaSubTab::Verts => Some(events.len() < TARGET_COUNT),
                MediaSubTab::Videos | MediaSubTab::Photos => None,
            };
            crate::utils::stories::without_stories(&mut events);
            match sub {
                MediaSubTab::Verts => log::info!("Loaded {} verts", events.len()),
                MediaSubTab::Videos | MediaSubTab::Photos => log::info!("Loaded {} videos", events.len()),
            }
            Ok(LoadOutcome {
                events,
                oldest_cursor,
                relay_count,
                reached_end,
            })
        }
        ProfileTab::Likes => load_likes_relays(public_key, until).await,
        ProfileTab::Zaps(_) => {
            let hex_pk = public_key.to_hex();
            let filter = build_tab_filter(public_key, tab, until, TARGET_COUNT);
            let events = nostr_client::fetch_profile_events_targeted(
                &hex_pk, filter, Duration::from_secs(10),
            )
                .await
                .map_err(|e| format!("Failed to fetch zaps: {}", e))?;
            let relay_count = events.len();
            let mut event_vec: Vec<NostrEvent> = events.into_iter().collect();
            event_vec.sort_by_key(|b| std::cmp::Reverse(b.created_at));
            log::info!("Loaded {} zaps", event_vec.len());
            let oldest_cursor = event_vec.last().map(|e| e.created_at.as_secs());
            Ok(LoadOutcome {
                events: event_vec,
                oldest_cursor,
                relay_count,
                reached_end: None,
            })
        }
    }
}

/// One page of a profile's notes: its posts — reposts kept, replies left out,
/// edits applied — or its replies alone, as `tab` says. Read from the author's
/// relays in pages of 100 until `TARGET_COUNT` usable ones are gathered. A
/// page that leaves the target short sweeps the connected pool once: the
/// targeted fetch covers only the author's resolved write relays, a set
/// small enough that relay churn can shrink it to one, and a short page is
/// a relay's own cap, not the end. The sweep fires only on a real shortfall —
/// a complete but short page ends pagination either way, so sweeping the
/// whole pool for it would be pool-wide pressure for nothing, on every
/// load-more, since most authors return fewer than 100 events per window.
async fn load_notes_page(
    public_key: PublicKey,
    pubkey: &str,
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
        let mut events = nostr_client::fetch_profile_events_targeted(pubkey, filter.clone(), Duration::from_secs(10))
            .await
            .map_err(|e| format!("Failed to fetch events: {}", e))?;
        let mut events_len = events.len();
        // Raw length overestimates usable events (the filter below drops
        // replies from posts and roots from replies), so a page that passes
        // this gate can still leave the loop short — the next iteration
        // re-evaluates with the accumulated count and sweeps if the shortfall
        // is real.
        if page.len() + events_len < TARGET_COUNT && !broadened {
            broadened = true;
            log::info!(
                "{tab:?} page left target short ({} + {} < {}) — sweeping connected pool once",
                page.len(),
                events_len,
                TARGET_COUNT
            );
            match nostr_client::fetch_events_from_connected_relays_background(filter, Duration::from_secs(10))
                .await
            {
                Ok(pool_events) if !pool_events.is_empty() => {
                    log::info!(
                        "Broaden pass merged {} pool events into the short {tab:?} page",
                        pool_events.len()
                    );
                    events.extend(pool_events);
                    // Two fetch results merged: dedup by id and re-establish
                    // descending order — the page floor below reads `.last()`.
                    let mut seen = std::collections::HashSet::new();
                    events.retain(|e| seen.insert(e.id));
                    events.sort_by_key(|e| std::cmp::Reverse(e.created_at));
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
            current_until = Some(ts - 1);
        }
        if events_len < 100 {
            hit_end = true;
            break;
        }
    }
    page.sort_by_key(|e| std::cmp::Reverse(e.created_at));
    let mut seen_ids = std::collections::HashSet::new();
    page.retain(|e| seen_ids.insert(e.id));
    log::info!(
        "Loaded {} {tab:?} events (fetched {} total events, hit_end={})",
        page.len(),
        total_fetched,
        hit_end
    );
    let oldest_cursor = page.last().map(|e| e.created_at.as_secs());
    Ok(LoadOutcome {
        events: page,
        oldest_cursor,
        relay_count: if hit_end { 0 } else { total_fetched },
        reached_end: None,
    })
}

/// Fetch Media video-tab events (Videos/Verts) merging the author's NIP-65
/// write relays with the divine specialty relay (#362).
///
/// Both sources run concurrently so the page completes within the NIP-65
/// fetch's 10s window regardless of divine's reachability (5s bounded connect
/// race). The divine REQ fires even when the bounded connect wait times out —
/// REQs to still-connecting pool members queue inside the SDK and flush on
/// connect. Results are dedupe-merged by event id and sorted newest-first.
async fn fetch_media_video_events_merged(
    pubkey: &str,
    filter: Filter,
) -> std::result::Result<Vec<NostrEvent>, String> {
    use futures::future::join;

    let np65_fut = nostr_client::fetch_profile_events_targeted(
        pubkey,
        filter.clone(),
        Duration::from_secs(10),
    );
    let divine_fut = async {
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

    let (np65_res, divine_res) = join(np65_fut, divine_fut).await;

    let mut merged: Vec<NostrEvent> = np65_res?;
    let mut seen: std::collections::HashSet<EventId> = merged.iter().map(|e| e.id).collect();
    match divine_res {
        Ok(divine) => {
            for event in divine {
                if seen.insert(event.id) {
                    merged.push(event);
                }
            }
        }
        Err(e) => log::warn!("Divine relay fetch failed (continuing with NIP-65 results): {}", e),
    }
    merged.sort_by_key(|e| std::cmp::Reverse(e.created_at));
    Ok(merged)
}

/// Batch prefetch author metadata for all events
pub async fn prefetch_author_metadata(events: &[NostrEvent]) {
    use crate::utils::profile_prefetch;
    profile_prefetch::prefetch_event_authors(events).await;
}
