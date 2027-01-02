use nostrblue_protocol::CompactSortExt;
use super::*;
use std::time::Duration;

pub async fn fetch_topic_metadata(topic: &str) -> Option<TopicMetadata> {
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(cached) = TOPIC_METADATA_CACHE.resolve().peek_entry(topic)
    {
        return Some(cached);
    }

    let d_tag = topic_metadata_d_tag(topic);
    let filter = Filter::new()
        .kind(Kind::ApplicationSpecificData)
        .identifier(&d_tag)
        .limit(10);

    let result =
        crate::stores::nostr_client::fetch_topic_events(filter, Duration::from_secs(10)).await;

    match result {
        Ok(events) => {
            let nostr_events: Vec<NostrEvent> = events;
            let meta = parse_topic_metadata(&nostr_events, topic);
            if let Some(ref m) = meta
                && dioxus::core::Runtime::try_current().is_some()
            {
                TOPIC_METADATA_CACHE
                    .resolve()
                    .insert_entry(topic.to_string(), m.clone());
            }
            meta
        }
        Err(e) => {
            log::warn!("Failed to fetch topic metadata for {}: {}", topic, e);
            None
        }
    }
}

pub async fn fetch_topic_pins(topic: &str, creator_pubkey: &str) -> Vec<String> {
    if let Some(cached) = TOPIC_PINS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(topic)
        .cloned()
    {
        return cached;
    }

    let d_tag = topic_pins_d_tag(topic);
    let pk = match PublicKey::from_hex(creator_pubkey) {
        Ok(pk) => pk,
        Err(_) => return Vec::new(),
    };
    let filter = Filter::new()
        .kind(Kind::ApplicationSpecificData)
        .identifier(&d_tag)
        .author(pk)
        .limit(1);

    let result =
        crate::stores::nostr_client::fetch_topic_events(filter, Duration::from_secs(10)).await;

    match result {
        Ok(events) => {
            // A replaceable event: when relays disagree, the newest version wins.
            let pins: Vec<String> = events
                .into_iter()
                .max_by_key(|e| e.created_at)
                .map(|e| {
                    e.tags
                        .iter()
                        .filter(|t| t.kind() == "e")
                        .filter_map(|t| t.content().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            TOPIC_PINS_CACHE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .put(topic.to_string(), pins.clone());
            pins
        }
        Err(_) => Vec::new(),
    }
}

fn extract_any_topic_name(event: &NostrEvent) -> Option<String> {
    extract_topic_name(event).or_else(|| {
        if event.kind.as_u16() == nostrblue_protocol::topics::KIND_NIP7D_THREAD {
            nostrblue_protocol::topics::extract_nip7d_topic(event)
        } else {
            None
        }
    })
}

fn merge_dedup_events(
    res_a: std::result::Result<Vec<NostrEvent>, String>,
    res_b: std::result::Result<Vec<NostrEvent>, String>,
) -> std::result::Result<Vec<NostrEvent>, String> {
    let mut events = Vec::new();
    let mut seen = HashSet::new();
    let mut any_ok = false;
    let mut first_err: Option<String> = None;
    for res in [res_a, res_b] {
        match res {
            Ok(evs) => {
                any_ok = true;
                for ev in evs {
                    if seen.insert(ev.id) {
                        events.push(ev);
                    }
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    if any_ok {
        Ok(events)
    } else {
        Err(first_err.unwrap_or_else(|| "Topic fetch failed".to_string()))
    }
}

/// Search topic posts (NIP-50 relay search + client-side fallback across kind 1111 & NIP-7D kind 11)
pub async fn search_topic_posts(
    query: &str,
    topic: Option<&str>,
    limit: usize,
) -> std::result::Result<(Vec<TopicPost>, SearchMode), String> {
    if query.trim().is_empty() {
        return Ok((Vec::new(), SearchMode::Local));
    }

    let mut filter_1111 = Filter::new()
        .kind(Kind::Comment)
        .search(query)
        .custom_tag(SingleLetterTag::from_char('K').unwrap(), "#".to_string())
        .limit(limit);
    let mut filter_11 = Filter::new()
        .kind(Kind::Custom(nostrblue_protocol::topics::KIND_NIP7D_THREAD))
        .search(query)
        .limit(limit);

    if let Some(t) = topic {
        let clean = t.trim().trim_start_matches('#').to_ascii_lowercase();
        let hashtag = format!("#{}", clean);
        filter_1111 = filter_1111.custom_tags(SingleLetterTag::from_char('I').unwrap(), [hashtag]);
        filter_11 = filter_11.hashtag(clean);
    }

    let (res_1111, res_11) = futures::future::join(
        crate::stores::nostr_client::fetch_topic_events(filter_1111, Duration::from_secs(8)),
        crate::stores::nostr_client::fetch_topic_events(filter_11, Duration::from_secs(8)),
    )
    .await;

    let mut mode = SearchMode::Relay;
    let mut events = match merge_dedup_events(res_1111, res_11) {
        Ok(e) => e,
        Err(_) => {
            mode = SearchMode::Local;
            let (fb_1111, fb_11) = if let Some(t) = topic {
                (
                    topic_posts_filter(t, 500, None),
                    nip7d_topic_posts_filter(t, 500, None),
                )
            } else {
                (
                    recent_topic_posts_filter(500, None, None),
                    recent_nip7d_posts_filter(200, None, None),
                )
            };
            let (r1, r2) = futures::future::join(
                crate::stores::nostr_client::fetch_topic_events(fb_1111, Duration::from_secs(10)),
                crate::stores::nostr_client::fetch_topic_events(fb_11, Duration::from_secs(8)),
            )
            .await;
            merge_dedup_events(r1, r2).unwrap_or_default()
        }
    };

    if mode == SearchMode::Local {
        let query_lower = query.to_lowercase();
        let terms: Vec<&str> = query_lower.split_whitespace().collect();
        events.retain(|e| {
            if let Some(t) = topic
                && !extract_any_topic_name(e).is_some_and(|name| name.eq_ignore_ascii_case(t))
            {
                return false;
            }
            let content_lower = e.content.to_lowercase();
            let title_lower = nostrblue_protocol::topics::extract_nip7d_subject(e)
                .unwrap_or_default()
                .to_lowercase();
            terms
                .iter()
                .all(|t| content_lower.contains(t) || title_lower.contains(t))
        });
        events.truncate(limit);
    }

    let mut posts: Vec<TopicPost> = events.iter().filter_map(parse_topic_post).collect();
    posts.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_topic_posts(&posts);

    Ok((posts, mode))
}

/// Fetch posts for a specific topic (merges NIP-22 `kind 1111` and NIP-7D `kind 11` threads).
pub async fn fetch_topic_posts(
    topic: &str,
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<TopicPost>, String> {
    let filter_1111 = topic_posts_filter(topic, limit, until);
    let filter_11 = nip7d_topic_posts_filter(topic, limit, until);
    let (res_1111, res_11) = futures::future::join(
        crate::stores::nostr_client::fetch_topic_events(filter_1111, Duration::from_secs(12)),
        crate::stores::nostr_client::fetch_topic_events(filter_11, Duration::from_secs(8)),
    )
    .await;

    let events = merge_dedup_events(res_1111, res_11)?;

    let mut posts: Vec<TopicPost> = events.iter().filter_map(parse_topic_post).collect();
    posts.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_topic_posts(&posts);
    log::info!("Fetched {} posts for topic #{}", posts.len(), topic);
    Ok(posts)
}

/// Fetch recent posts across all topics (global feed merging NIP-22 kind 1111 & NIP-7D kind 11)
pub async fn fetch_recent_posts(
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<TopicPost>, String> {
    let filter_1111 = recent_topic_posts_filter(limit, until, None);
    let filter_11 = recent_nip7d_posts_filter(limit, until, None);

    let (res_1111, res_11) = futures::future::join(
        crate::stores::nostr_client::fetch_topic_events(filter_1111, Duration::from_secs(15)),
        crate::stores::nostr_client::fetch_topic_events(filter_11, Duration::from_secs(10)),
    )
    .await;

    match merge_dedup_events(res_1111, res_11) {
        Ok(events) => {
            let mut posts: Vec<TopicPost> = events.iter().filter_map(parse_topic_post).collect();
            posts.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            cache_topic_posts(&posts);
            log::info!("Fetched {} recent topic posts", posts.len());
            Ok(posts)
        }
        Err(e) => {
            log::error!("Failed to fetch recent topic posts: {}", e);
            Err(e)
        }
    }
}
/// Fetch posts from subscribed topics (user's personalized feed merging kind 1111 & NIP-7D kind 11)
pub async fn fetch_subscribed_feed(
    topics: &[String],
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<TopicPost>, String> {
    if topics.is_empty() {
        return Ok(Vec::new());
    }

    let topic_hashtags: Vec<String> = topics.iter().map(|t| format!("#{}", t)).collect();
    let topic_tags_lower: Vec<String> = topics
        .iter()
        .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let mut filter_1111 = Filter::new()
        .kind(Kind::Comment)
        .custom_tags(SingleLetterTag::from_char('I').unwrap(), topic_hashtags)
        .custom_tag(SingleLetterTag::from_char('K').unwrap(), "#".to_string())
        .limit(limit);
    let mut filter_11 = Filter::new()
        .kind(Kind::Custom(nostrblue_protocol::topics::KIND_NIP7D_THREAD))
        .hashtags(topic_tags_lower)
        .limit(limit);
    if let Some(ts) = until {
        filter_1111 = filter_1111.until(Timestamp::from(ts));
        filter_11 = filter_11.until(Timestamp::from(ts));
    }

    let (res_1111, res_11) = futures::future::join(
        crate::stores::nostr_client::fetch_topic_events(filter_1111, Duration::from_secs(15)),
        crate::stores::nostr_client::fetch_topic_events(filter_11, Duration::from_secs(10)),
    )
    .await;

    match merge_dedup_events(res_1111, res_11) {
        Ok(events) => {
            let mut posts: Vec<TopicPost> = events.iter().filter_map(parse_topic_post).collect();
            posts.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            cache_topic_posts(&posts);
            log::info!("Fetched {} posts for subscribed feed", posts.len());
            Ok(posts)
        }
        Err(e) => {
            log::error!("Failed to fetch subscribed feed: {}", e);
            Err(e)
        }
    }
}

fn active_session_pubkey() -> Option<String> {
    if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone()
    } else {
        crate::stores::auth_store::mirrored_pubkey()
    }
}

fn commit_topic_subscriptions_if_current(
    session_gen: u64,
    requested_pubkey: PublicKey,
    result: std::result::Result<Vec<NostrEvent>, String>,
) -> std::result::Result<Vec<String>, String> {
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let expected_hex = requested_pubkey.to_hex();
    if !active_session_pubkey()
        .as_deref()
        .is_some_and(|pk| pk.eq_ignore_ascii_case(&expected_hex))
    {
        return Err("Account session changed".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *LOADING_SUBSCRIPTIONS.write() = false;
    }

    match result {
        Ok(events) => {
            // A replaceable event: when relays disagree, the newest version wins.
            let topics = events
                .into_iter()
                .max_by_key(|event| event.created_at)
                .map(|event| parse_subscriptions(&event))
                .unwrap_or_default();

            // Update the subscriptions cache
            if dioxus::core::Runtime::try_current().is_some() {
                let mut cache = SUBSCRIBED_TOPICS.write();
                cache.clear();
                for topic in &topics {
                    cache.insert(topic.clone());
                }
            }

            log::info!("Fetched {} topic subscriptions", topics.len());
            Ok(topics)
        }
        Err(e) => {
            log::error!("Failed to fetch topic subscriptions: {}", e);
            Err(e)
        }
    }
}

/// Fetch a user's topic subscriptions (kind 10073)
pub async fn fetch_subscriptions(pubkey: PublicKey) -> std::result::Result<Vec<String>, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    if dioxus::core::Runtime::try_current().is_some() {
        *LOADING_SUBSCRIPTIONS.write() = true;
    }
    let filter = subscriptions_filter(pubkey);
    let result =
        crate::stores::nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await;
    commit_topic_subscriptions_if_current(session_gen, pubkey, result)
}

/// Fetch vote counts for a batch of events
pub async fn fetch_votes_batch(
    event_ids: Vec<EventId>,
    user_pubkey: Option<PublicKey>,
) -> std::result::Result<HashMap<String, VoteCounts>, String> {
    if event_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let session_gen = crate::stores::auth_store::session_generation();

    let filter = votes_filter(event_ids.clone());
    let events =
        crate::stores::nostr_client::fetch_topic_events(filter, Duration::from_secs(10))
            .await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    // Aggregate votes, deduplicating by latest per pubkey per post
    let mut vote_map: HashMap<String, HashMap<String, (VoteDirection, u64)>> = HashMap::new();

    for event in &events {
        if let Some((target_id, direction)) = parse_vote(event) {
            let pubkey = event.pubkey.to_hex();
            let created_at = event.created_at.as_secs();
            let post_votes = vote_map.entry(target_id).or_default();
            let entry = post_votes.entry(pubkey).or_insert((direction, created_at));
            // Keep the most recent vote per pubkey
            if created_at > entry.1 {
                *entry = (direction, created_at);
            }
        }
    }

    let user_hex = user_pubkey.map(|pk| pk.to_hex());
    let mut result = HashMap::new();

    for id in &event_ids {
        let id_hex = id.to_hex();
        let mut counts = VoteCounts::default();

        if let Some(post_votes) = vote_map.get(&id_hex) {
            for (pubkey, (direction, _)) in post_votes {
                match direction {
                    VoteDirection::Up => counts.upvotes += 1,
                    VoteDirection::Down => counts.downvotes += 1,
                }
                if user_hex.as_ref() == Some(pubkey) {
                    counts.user_vote = Some(*direction);
                }
            }
        }

        if crate::stores::auth_store::session_current(session_gen) {
            cache_votes(&id_hex, counts.clone());
        }
        result.insert(id_hex, counts);
    }

    Ok(result)
}

/// Fetch a single post by event ID
pub async fn fetch_post_by_id(event_id: &str) -> std::result::Result<Option<TopicPost>, String> {
    if let Some(cached) = get_cached_topic_post(event_id) {
        return Ok(Some(cached));
    }

    let id = EventId::from_hex(event_id).map_err(|e| format!("Invalid event ID: {}", e))?;

    if let Some(client) = crate::stores::nostr_client::fetching::get_client()
        && let Ok(Some(event)) = client.database().event_by_id(&id).await
            && let Some(post) = parse_topic_post(&event) {
                cache_topic_post(post.clone());
                return Ok(Some(post));
            }

    let filter = Filter::new().id(id).limit(1);
    let events =
        crate::stores::nostr_client::fetch_topic_events(filter, Duration::from_secs(10))
            .await?;

    if let Some(event) = events.first()
        && let Some(post) = parse_topic_post(event) {
            cache_topic_post(post.clone());
            return Ok(Some(post));
        }
    Ok(None)
}

/// Fetch replies to a specific post (supports both NIP-22 `e` replies and NIP-7D `E` thread replies).
pub async fn fetch_post_replies(
    post_id: &str,
    topic: &str,
    limit: usize,
) -> std::result::Result<Vec<TopicPost>, String> {
    let filter_e = post_replies_filter(post_id, limit);
    let filter_big_e = Filter::new()
        .kind(Kind::Comment)
        .custom_tag(SingleLetterTag::from_char('E').unwrap(), post_id)
        .limit(limit);
    let (res_e, res_big_e) = futures::future::join(
        crate::stores::nostr_client::fetch_topic_events(filter_e, Duration::from_secs(10)),
        crate::stores::nostr_client::fetch_topic_events(filter_big_e, Duration::from_secs(8)),
    )
    .await;

    let mut events = Vec::new();
    let mut seen = HashSet::new();
    for ev in res_e.unwrap_or_default().into_iter().chain(res_big_e.unwrap_or_default()) {
        if seen.insert(ev.id) {
            events.push(ev);
        }
    }

    let mut posts: Vec<TopicPost> = events
        .iter()
        .filter_map(parse_topic_post)
        .filter(|p| {
            p.topic.eq_ignore_ascii_case(topic)
                || p.event.tags.iter().any(|t| {
                    t.single_letter_tag() == Some(SingleLetterTag::from_char('E').unwrap())
                        && t.content() == Some(post_id)
                })
        })
        .collect();
    posts.sort_compact_by_key(|a| a.created_at);
    cache_topic_posts(&posts);
    Ok(posts)
}

/// Discover popular topics by fetching recent kind 1111 + NIP-7D kind 11 events and counting unique topics
pub async fn discover_topics(limit: usize) -> std::result::Result<Vec<TopicInfo>, String> {
    let filter_1111 = recent_topic_posts_filter(500, None, None);
    let filter_11 = recent_nip7d_posts_filter(200, None, None);
    let (res_1111, res_11) = futures::future::join(
        crate::stores::nostr_client::fetch_topic_events(filter_1111, Duration::from_secs(15)),
        crate::stores::nostr_client::fetch_topic_events(filter_11, Duration::from_secs(10)),
    )
    .await;
    let events = merge_dedup_events(res_1111, res_11)?;

    let mut topic_counts: HashMap<String, (usize, u64)> = HashMap::new();
    for event in &events {
        if let Some(topic_name) = extract_any_topic_name(event) {
            let entry = topic_counts.entry(topic_name).or_insert((0, 0));
            entry.0 += 1;
            let ts = event.created_at.as_secs();
            if ts > entry.1 {
                entry.1 = ts;
            }
        }
    }

    let mut topics: Vec<TopicInfo> = topic_counts
        .into_iter()
        .map(|(name, (count, latest))| TopicInfo {
            name,
            post_count: count,
            latest_post_at: Some(latest),
        })
        .collect();

    // Sort by post count descending
    topics.sort_compact_by_key(|b| std::cmp::Reverse(b.post_count));
    topics.truncate(limit);

    // Cache discovered topics in O(1) GlobalEntityStore
    if dioxus::core::Runtime::try_current().is_some() {
        let store = DISCOVERED_TOPICS.resolve();
        for info in &topics {
            store.insert_entry(info.name.clone(), info.clone());
        }
    }

    log::info!("Discovered {} topics", topics.len());
    Ok(topics)
}

pub async fn query_topic_posts_from_db(filter: Filter) -> Vec<TopicPost> {
    let Some(client) = crate::stores::nostr_client::fetching::get_client() else {
        return Vec::new();
    };
    match client.database().query(filter).await {
        Ok(events) => {
            let event_vec: Vec<NostrEvent> = events.into_iter().collect();
            let mut posts: Vec<TopicPost> = event_vec.iter().filter_map(parse_topic_post).collect();
            posts.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            log::info!("Topic DB-only: {} posts instantly", posts.len());
            posts
        }
        Err(e) => {
            log::warn!("Topic DB query failed: {}", e);
            Vec::new()
        }
    }
}

pub async fn query_votes_from_db(
    event_ids: Vec<EventId>,
    user_pubkey: Option<PublicKey>,
) -> HashMap<String, VoteCounts> {
    if event_ids.is_empty() {
        return HashMap::new();
    }
    let Some(client) = crate::stores::nostr_client::fetching::get_client() else {
        return HashMap::new();
    };
    let filter = votes_filter(event_ids.clone());
    let events = match client.database().query(filter).await {
        Ok(e) => e,
        Err(e) => {
            log::warn!("Topic votes DB query failed: {}", e);
            return HashMap::new();
        }
    };
    let event_vec: Vec<NostrEvent> = events.into_iter().collect();

    let mut vote_map: HashMap<String, HashMap<String, (VoteDirection, u64)>> = HashMap::new();
    for event in &event_vec {
        if let Some((target_id, direction)) = parse_vote(event) {
            let pubkey = event.pubkey.to_hex();
            let created_at = event.created_at.as_secs();
            let post_votes = vote_map.entry(target_id).or_default();
            let entry = post_votes.entry(pubkey).or_insert((direction, created_at));
            if created_at > entry.1 {
                *entry = (direction, created_at);
            }
        }
    }

    let user_hex = user_pubkey.map(|pk| pk.to_hex());
    let mut result = HashMap::new();
    for id in &event_ids {
        let id_hex = id.to_hex();
        let mut counts = VoteCounts::default();
        if let Some(post_votes) = vote_map.get(&id_hex) {
            for (pubkey, (direction, _)) in post_votes {
                match direction {
                    VoteDirection::Up => counts.upvotes += 1,
                    VoteDirection::Down => counts.downvotes += 1,
                }
                if user_hex.as_ref() == Some(pubkey) {
                    counts.user_vote = Some(*direction);
                }
            }
        }
        result.insert(id_hex, counts);
    }
    result
}

pub async fn query_discover_topics_from_db(limit: usize) -> Vec<TopicInfo> {
    let Some(client) = crate::stores::nostr_client::fetching::get_client() else {
        return Vec::new();
    };
    let filter_1111 = recent_topic_posts_filter(500, None, None);
    let filter_11 = recent_nip7d_posts_filter(200, None, None);
    let (res_1111, res_11) = futures::future::join(
        client.database().query(filter_1111),
        client.database().query(filter_11),
    )
    .await;
    let mut seen = HashSet::new();
    let mut event_vec: Vec<NostrEvent> = Vec::new();
    for ev in res_1111
        .into_iter()
        .flatten()
        .chain(res_11.into_iter().flatten())
    {
        if seen.insert(ev.id) {
            event_vec.push(ev);
        }
    }
    let mut topic_counts: HashMap<String, (usize, u64)> = HashMap::new();
    for event in &event_vec {
        if let Some(topic_name) = extract_any_topic_name(event) {
            let entry = topic_counts.entry(topic_name).or_insert((0, 0));
            entry.0 += 1;
            let ts = event.created_at.as_secs();
            if ts > entry.1 {
                entry.1 = ts;
            }
        }
    }
    let mut topics: Vec<TopicInfo> = topic_counts
        .into_iter()
        .map(|(name, (count, latest))| TopicInfo {
            name,
            post_count: count,
            latest_post_at: Some(latest),
        })
        .collect();
    topics.sort_compact_by_key(|b| std::cmp::Reverse(b.post_count));
    topics.truncate(limit);
    log::info!("Topic DB-only: discovered {} topics instantly", topics.len());
    topics
}

pub async fn discover_unsubscribed_topics(
    limit: usize,
) -> std::result::Result<Vec<DiscoverTopic>, String> {
    let subscribed: std::collections::HashSet<String> =
        get_subscribed_topic_names().into_iter().collect();

    let since = crate::platform::timestamp::now_secs().saturating_sub(7 * 86400);
    let filter_1111 = recent_topic_posts_filter(500, None, Some(since));
    let filter_11 = recent_nip7d_posts_filter(200, None, Some(since));
    let (res_1111, res_11) = futures::future::join(
        crate::stores::nostr_client::fetch_topic_events(filter_1111, Duration::from_secs(15)),
        crate::stores::nostr_client::fetch_topic_events(filter_11, Duration::from_secs(10)),
    )
    .await;
    let events = merge_dedup_events(res_1111, res_11)?;

    let mut topic_data: HashMap<String, (usize, u64, Option<String>, Option<String>)> =
        HashMap::new();
    for event in &events {
        if let Some(topic_name) = extract_any_topic_name(event) {
            if subscribed.contains(&topic_name) {
                continue;
            }
            let is_root = event.kind.as_u16() == nostrblue_protocol::topics::KIND_NIP7D_THREAD
                || !event.tags.iter().any(|t| t.kind() == "e");
            if !is_root {
                continue;
            }
            let entry = topic_data
                .entry(topic_name)
                .or_insert((0, 0, None, None));
            entry.0 += 1;
            let ts = event.created_at.as_secs();
            if ts > entry.1 {
                entry.1 = ts;
                let content = event.content.trim().to_string();
                let preview = if content.len() > 120 {
                    let mut end = 120;
                    while !content.is_char_boundary(end) && end > 0 {
                        end -= 1;
                    }
                    format!("{}...", &content[..end])
                } else {
                    content
                };
                entry.2 = Some(preview);
                entry.3 = Some(event.pubkey.to_hex());
            }
        }
    }

    let mut topics: Vec<DiscoverTopic> = topic_data
        .into_iter()
        .map(|(name, (count, latest, preview, author))| DiscoverTopic {
            info: TopicInfo {
                name,
                post_count: count,
                latest_post_at: Some(latest),
            },
            preview_content: preview,
            preview_author: author,
        })
        .collect();

    topics.sort_compact_by_key(|b| std::cmp::Reverse(b.info.post_count));
    topics.truncate(limit);
    log::info!("Discovered {} unsubscribed topics", topics.len());
    Ok(topics)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::nips::nip73::ExternalContentId;

    fn subscription_event(keys: &Keys, topics: &[&str]) -> NostrEvent {
        let tags: Vec<Tag> = topics
            .iter()
            .map(|t| {
                Tag::from(Nip22Tag::ExternalContent {
                    content: ExternalContentId::Hashtag((*t).to_string()),
                    hint: None,
                    uppercase: true,
                })
            })
            .collect();
        EventBuilder::new(Kind::Custom(KIND_TOPIC_SUBSCRIPTION), "")
            .tags(tags)
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn stale_session_or_mismatched_pubkey_blocks_topic_subscriptions_write() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            let account_a = Keys::generate();
            let account_b = Keys::generate();
            let ev_a = subscription_event(&account_a, &["secret-topic-a"]);
            let ev_b = subscription_event(&account_b, &["rust", "nostr"]);

            *crate::stores::auth_store::AUTH_STATE.write() = crate::stores::auth_store::AuthState {
                pubkey: Some(account_b.public_key().to_hex()),
                is_authenticated: true,
                login_method: Some(crate::stores::auth_store::LoginMethod::PrivateKey),
            };
            SUBSCRIBED_TOPICS.write().clear();
            *LOADING_SUBSCRIPTIONS.write() = true;

            let current_gen = crate::stores::auth_store::session_generation();
            let stale_gen = current_gen.wrapping_add(1);

            // 1. Superseded session generation must not reset LOADING_SUBSCRIPTIONS or write topics.
            assert!(commit_topic_subscriptions_if_current(
                stale_gen,
                account_b.public_key(),
                Ok(vec![ev_a.clone()]),
            )
            .is_err());
            assert!(SUBSCRIBED_TOPICS.peek().is_empty());
            assert!(*LOADING_SUBSCRIPTIONS.peek());

            // 2. Even with current generation, Account A's pubkey must not overwrite Account B's state.
            assert!(commit_topic_subscriptions_if_current(
                current_gen,
                account_a.public_key(),
                Ok(vec![ev_a]),
            )
            .is_err());
            assert!(SUBSCRIBED_TOPICS.peek().is_empty());
            assert!(*LOADING_SUBSCRIPTIONS.peek());

            // 3. Matching generation + active pubkey commits cleanly and stops loading.
            let committed = commit_topic_subscriptions_if_current(
                current_gen,
                account_b.public_key(),
                Ok(vec![ev_b]),
            )
            .expect("current session should commit");
            assert_eq!(committed, vec!["rust".to_string(), "nostr".to_string()]);
            assert!(SUBSCRIBED_TOPICS.peek().contains("rust"));
            assert!(SUBSCRIBED_TOPICS.peek().contains("nostr"));
            assert!(!*LOADING_SUBSCRIPTIONS.peek());

            reset_account_state();
            *crate::stores::auth_store::AUTH_STATE.write() =
                crate::stores::auth_store::AuthState::default();
        });
    }
}
