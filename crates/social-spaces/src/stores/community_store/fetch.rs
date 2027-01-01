use nostrblue_protocol::CompactSortExt;
use super::*;
use crate::stores::nostr_client::{FetchProfile, FetchTarget};

/// Seconds before refreshing moderation state (approvals/removals/deletions/pins) on scroll.
const MODERATION_TTL_SECS: u64 = 60;

/// Fetch filters from BOTH the user's pool (`Auto`) AND optional community-advertised
/// relays (via GOSSIP-only pool registration + `FetchTarget::Targeted`), deduplicating by ID.
pub(super) async fn fetch_with_community_relays(
    filters: Vec<Filter>,
    community_relays: &[String],
    profile: FetchProfile,
) -> std::result::Result<Vec<NostrEvent>, String> {
    let client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let pool_fut = crate::stores::nostr_client::fetch_with_client(
        &client,
        FetchTarget::Auto(filters.clone()),
        profile,
    );

    let extra_urls: Vec<String> = community_relays
        .iter()
        .take(6)
        .cloned()
        .collect();

    if extra_urls.is_empty() {
        return pool_fut.await.map_err(|e| e.to_string());
    }

    let extra_fut = async {
        let _membership = crate::stores::relay::ensure_room_relays(&client, &extra_urls).await;
        let targets: Vec<(RelayUrl, Vec<Filter>)> = extra_urls
            .iter()
            .filter_map(|u| RelayUrl::parse(u).ok())
            .map(|url| (url, filters.clone()))
            .collect();
        if targets.is_empty() {
            return Ok(Vec::new());
        }
        crate::stores::nostr_client::fetch_with_client(
            &client,
            FetchTarget::Targeted(targets),
            FetchProfile::Fast,
        )
        .await
    };

    let (pool_res, extra_res) = futures::join!(pool_fut, extra_fut);
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    let mut any_ok = false;
    let mut first_err: Option<String> = None;

    for res in [pool_res, extra_res] {
        match res {
            Ok(events) => {
                any_ok = true;
                for ev in events {
                    if seen.insert(ev.id) {
                        merged.push(ev);
                    }
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e.to_string());
                }
            }
        }
    }

    if any_ok {
        Ok(merged)
    } else {
        Err(first_err.unwrap_or_else(|| "Relay fetch failed".to_string()))
    }
}

/// Deduplicate community definition events by coordinate, keeping the newest `created_at`.
fn dedup_newest_communities(events: Vec<NostrEvent>) -> Vec<Community> {
    let mut by_coord: HashMap<String, Community> = HashMap::new();
    for ev in &events {
        if let Some(comm) = parse_community_event(ev) {
            let replace = by_coord
                .get(&comm.a_tag)
                .is_none_or(|prev| comm.created_at > prev.created_at);
            if replace {
                by_coord.insert(comm.a_tag.clone(), comm);
            }
        }
    }
    let mut out: Vec<Community> = by_coord.into_values().collect();
    out.sort_compact_by_key(|c| std::cmp::Reverse(c.created_at));
    out
}

/// Fetch a specific community by `naddr` (preserving relay hints & picking newest revision).
pub async fn fetch_community_by_naddr(
    naddr: &str,
) -> std::result::Result<Option<Community>, String> {
    if let Some(cached) = get_cached_community_by_naddr(naddr) {
        return Ok(Some(cached));
    }
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)
        .map_err(|e| format!("Invalid naddr: {}", e))?;
    let owner_pk =
        PublicKey::from_hex(&parsed.pubkey).map_err(|e| format!("Invalid pubkey in naddr: {}", e))?;
    let filter = community_by_coord_filter(owner_pk, &parsed.identifier);
    let relay_hints = parsed.relay_hints.clone();

    let (db_res, relay_res) = futures::join!(
        crate::stores::nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10)),
        async {
            if relay_hints.is_empty() {
                Ok(Vec::new())
            } else {
                fetch_with_community_relays(vec![filter], &relay_hints, FetchProfile::Fast).await
            }
        }
    );

    let mut all_events = db_res.unwrap_or_default();
    if let Ok(extra) = relay_res {
        all_events.extend(extra);
    }

    let newest = all_events
        .into_iter()
        .filter(|e| e.kind.as_u16() == KIND_COMMUNITY_DEFINITION && e.pubkey == owner_pk)
        .max_by_key(|e| e.created_at);

    if let Some(event) = newest
        && let Some(community) = parse_community_event(&event)
    {
        cache_community(community.clone());
        return Ok(Some(community));
    }
    Ok(None)
}

/// Fetch a specific community by `a_tag` (`34550:<pubkey>:<d>`), picking newest revision.
pub async fn fetch_community_by_a_tag(
    a_tag: &str,
) -> std::result::Result<Option<Community>, String> {
    if let Some(cached) = get_cached_community(a_tag) {
        return Ok(Some(cached));
    }
    let parts: Vec<&str> = a_tag.splitn(3, ':').collect();
    if parts.len() != 3 {
        return Err("Invalid a_tag format".to_string());
    }
    let pubkey =
        PublicKey::from_hex(parts[1]).map_err(|e| format!("Invalid pubkey in a_tag: {}", e))?;
    let identifier = parts[2];
    let filter = community_by_coord_filter(pubkey, identifier);
    let events =
        crate::stores::nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
            .await?;
    let newest = events
        .into_iter()
        .filter(|e| e.kind.as_u16() == KIND_COMMUNITY_DEFINITION && e.pubkey == pubkey)
        .max_by_key(|e| e.created_at);
    if let Some(event) = newest
        && let Some(community) = parse_community_event(&event)
    {
        cache_community(community.clone());
        return Ok(Some(community));
    }
    Ok(None)
}

/// Batch-fetch communities by their `34550:<pubkey>:<d>` coordinates (used for pinned `10004` communities).
pub async fn fetch_communities_by_a_tags(a_tags: &[String]) -> Vec<Community> {
    use futures::stream::{self, StreamExt};

    let mut result = Vec::new();
    let mut uncached = Vec::new();
    let mut seen = HashSet::new();

    for raw in a_tags {
        let Some(norm) = normalize_coordinate(raw) else {
            continue;
        };
        if !seen.insert(norm.clone()) {
            continue;
        }
        if let Some(cached) = get_cached_community(&norm) {
            result.push(cached);
        } else {
            uncached.push(norm);
        }
    }

    if !uncached.is_empty() {
        let fetched: Vec<Option<Community>> = stream::iter(uncached)
            .map(|coord| async move { fetch_community_by_a_tag(&coord).await.ok().flatten() })
            .buffer_unordered(6)
            .collect()
            .await;
        result.extend(fetched.into_iter().flatten());
    }

    result
}

/// Fetch a paginated slice of community posts with pre-filter cursor preservation,
/// community-relay fanout, moderation caching, NIP-09 un-approval handling, and
/// `4550.content` verified embedded event recovery.
pub async fn fetch_community_posts_page(
    community: &Community,
    limit: usize,
    include_pending: bool,
    until: Option<u64>,
    force_refresh_moderation: bool,
) -> std::result::Result<CommunityPostsPage, String> {
    let now = crate::platform::timestamp::now_secs();
    let should_fetch_moderation = force_refresh_moderation
        || until.is_none()
        || MODERATION_LOADED_AT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(&community.a_tag)
            .is_none_or(|&ts| now.saturating_sub(ts) >= MODERATION_TTL_SECS);

    let posts_filter = posts_filter_by_community(&community.a_tag, limit, until);
    let legacy_posts_filter = legacy_posts_filter_by_community(&community.a_tag, limit, until);
    let request_relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let approval_relays = community.relays_for(Some(CommunityRelayMarker::Approvals));

    let posts_fut = async {
        let (db_primary, db_legacy, relay_extra) = futures::join!(
            crate::stores::nostr_client::fetch_events_db_merge(
                posts_filter.clone(),
                Duration::from_secs(12)
            ),
            crate::stores::nostr_client::fetch_events_db_merge(
                legacy_posts_filter.clone(),
                Duration::from_secs(12)
            ),
            async {
                if request_relays.is_empty() {
                    Ok(Vec::new())
                } else {
                    fetch_with_community_relays(
                        vec![posts_filter.clone(), legacy_posts_filter.clone()],
                        &request_relays,
                        FetchProfile::Fast,
                    )
                    .await
                }
            }
        );

        let mut seen = HashSet::new();
        let mut merged = Vec::new();
        let mut any_ok = false;
        let mut first_err = None;
        for res in [db_primary, db_legacy, relay_extra] {
            match res {
                Ok(evs) => {
                    any_ok = true;
                    for ev in evs {
                        if seen.insert(ev.id) {
                            merged.push(ev);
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
            Ok(merged)
        } else {
            Err(first_err.unwrap_or_else(|| "Failed to fetch community posts".to_string()))
        }
    };

    let moderation_fut = async {
        if !should_fetch_moderation {
            return (Vec::new(), Vec::new(), Vec::new());
        }
        let approvals_filter = approvals_filter_by_community(community, 500);
        let removals_filter = removals_filter_by_community(community);
        let mods = community_moderator_pubkeys(community);
        let deletions_filter = if mods.is_empty() {
            None
        } else {
            Some(
                Filter::new()
                    .kind(Kind::EventDeletion)
                    .authors(mods)
                    .limit(200),
            )
        };

        let mut mod_filters = vec![approvals_filter.clone(), removals_filter.clone()];
        if let Some(ref df) = deletions_filter {
            mod_filters.push(df.clone());
        }

        let (app_db, rem_db, del_db, extra_mod, _, _) = futures::join!(
            crate::stores::nostr_client::fetch_events_db_merge(
                approvals_filter,
                Duration::from_secs(10)
            ),
            crate::stores::nostr_client::fetch_events_db_merge(
                removals_filter,
                Duration::from_secs(6)
            ),
            async {
                if let Some(df) = deletions_filter {
                    crate::stores::nostr_client::fetch_events_db_merge(df, Duration::from_secs(6))
                        .await
                        .unwrap_or_default()
                } else {
                    Vec::new()
                }
            },
            async {
                if approval_relays.is_empty() {
                    Vec::new()
                } else {
                    fetch_with_community_relays(mod_filters, &approval_relays, FetchProfile::Fast)
                        .await
                        .unwrap_or_default()
                }
            },
            fetch_approved_members(community),
            fetch_banned_members(community),
        );

        let mut approvals = app_db.unwrap_or_default();
        let mut removals = rem_db.unwrap_or_default();
        let mut deletions = del_db;
        for ev in extra_mod {
            match ev.kind.as_u16() {
                KIND_APPROVAL => approvals.push(ev),
                KIND_REMOVAL => removals.push(ev),
                5 => deletions.push(ev),
                _ => {}
            }
        }
        (approvals, removals, deletions)
    };

    let (posts_result, (approval_events, removal_events, deletion_events)) =
        futures::join!(posts_fut, moderation_fut);

    if should_fetch_moderation {
        MODERATION_LOADED_AT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(community.a_tag.clone(), now);
    }

    if !deletion_events.is_empty() {
        let mut del_cache = DELETED_APPROVALS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for ev in &deletion_events {
            let deleting_pk = ev.pubkey.to_hex();
            if is_community_moderator(&deleting_pk, community) {
                for target_id in nip72::parse_deleted_event_ids(ev) {
                    del_cache.put((target_id.to_ascii_lowercase(), deleting_pk.clone()), ());
                }
            }
        }
    }

    // Parse approvals, cache validated approvals, and collect verified embedded posts from 4550.content
    let mut embedded_posts: Vec<NostrEvent> = Vec::new();
    if !approval_events.is_empty() {
        let del_cache = DELETED_APPROVALS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut approvals_cache = APPROVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for event in &approval_events {
            if let Some((target_keys, approval, embedded)) =
                parse_approval_for_community(event, community)
            {
                let is_deleted = del_cache
                    .peek(&(
                        approval.event_id.to_ascii_lowercase(),
                        approval.moderator_pubkey.to_ascii_lowercase(),
                    ))
                    .is_some();
                for key in target_keys {
                    cache_validated_approval(&mut approvals_cache, community, key, approval.clone());
                }
                if !is_deleted && let Some(emb) = embedded {
                    embedded_posts.push(emb);
                }
            }
        }
    }

    if !removal_events.is_empty() {
        let mut removals_cache = REMOVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for event in &removal_events {
            if let Some((target_keys, removal)) = parse_removal_for_community(event, community) {
                for key in target_keys {
                    cache_validated_removal(&mut removals_cache, community, key, removal.clone());
                }
            }
        }
    }

    let mut raw_events = posts_result?;
    let raw_count = raw_events.len();
    let oldest_raw_ts = raw_events
        .iter()
        .map(|e| e.created_at.as_secs())
        .min();

    // Merge verified embedded posts recovered from kind 4550 approvals (only on initial page)
    if until.is_none() && !embedded_posts.is_empty() {
        let mut seen: HashSet<EventId> = raw_events.iter().map(|e| e.id).collect();
        for emb in embedded_posts {
            if seen.insert(emb.id) {
                raw_events.push(emb);
            }
        }
    }

    let mut posts: Vec<CommunityPost> = raw_events
        .iter()
        .filter_map(|e| parse_community_post(e, &community.a_tag))
        .map(|mut post| {
            post.approval_status = compute_approval_status(&post, community);
            post
        })
        .collect();

    // Always exclude removed/banned posts from feed pages; only moderators see them
    // in the explicit Mod Center removed-posts view.
    posts.retain(|p| match p.approval_status {
        ApprovalStatus::Removed(_) => false,
        ApprovalStatus::Pending => include_pending,
        ApprovalStatus::Approved(_) | ApprovalStatus::AutoApproved(_) => true,
    });

    posts.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_posts(&posts);

    let has_more = raw_count >= limit.max(1) / 2 && oldest_raw_ts.is_some();
    log::info!(
        "Fetched {} visible posts ({} raw, has_more={}) for community {}",
        posts.len(),
        raw_count,
        has_more,
        community.a_tag
    );
    Ok(CommunityPostsPage {
        posts,
        raw_count,
        oldest_raw_ts,
        has_more,
    })
}

/// Ensure moderation state (approvals `4550`, removals `4551`, moderator NIP-09
/// deletions `5`, approved members `34551`, and banned members `34553`) is populated
/// before rendering a direct community thread (`/communities/:naddr/post/:id`).
pub async fn ensure_community_moderation_loaded(community: &Community, force: bool) {
    let now = crate::platform::timestamp::now_secs();
    let needs_load = force
        || MODERATION_LOADED_AT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(&community.a_tag)
            .is_none_or(|&ts| now.saturating_sub(ts) >= MODERATION_TTL_SECS);
    if !needs_load {
        return;
    }

    let approval_relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let approvals_filter = approvals_filter_by_community(community, 500);
    let removals_filter = removals_filter_by_community(community);
    let mods = community_moderator_pubkeys(community);
    let deletions_filter = (!mods.is_empty()).then(|| {
        Filter::new()
            .kind(Kind::EventDeletion)
            .authors(mods)
            .limit(200)
    });
    let mut mod_filters = vec![approvals_filter.clone(), removals_filter.clone()];
    if let Some(ref df) = deletions_filter {
        mod_filters.push(df.clone());
    }

    let (app_db, rem_db, del_db, extra_mod, _, _) = futures::join!(
        crate::stores::nostr_client::fetch_events_db_merge(
            approvals_filter,
            Duration::from_secs(8)
        ),
        crate::stores::nostr_client::fetch_events_db_merge(
            removals_filter,
            Duration::from_secs(6)
        ),
        async {
            if let Some(df) = deletions_filter {
                crate::stores::nostr_client::fetch_events_db_merge(df, Duration::from_secs(6))
                    .await
                    .unwrap_or_default()
            } else {
                Vec::new()
            }
        },
        async {
            if approval_relays.is_empty() {
                Vec::new()
            } else {
                fetch_with_community_relays(mod_filters, &approval_relays, FetchProfile::Fast)
                    .await
                    .unwrap_or_default()
            }
        },
        fetch_approved_members(community),
        fetch_banned_members(community),
    );

    let mut approval_events = app_db.unwrap_or_default();
    let mut removal_events = rem_db.unwrap_or_default();
    let mut deletion_events = del_db;
    for ev in extra_mod {
        match ev.kind.as_u16() {
            KIND_APPROVAL => approval_events.push(ev),
            KIND_REMOVAL => removal_events.push(ev),
            5 => deletion_events.push(ev),
            _ => {}
        }
    }

    if !deletion_events.is_empty() {
        let mut del_cache = DELETED_APPROVALS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for ev in &deletion_events {
            let deleting_pk = ev.pubkey.to_hex();
            if is_community_moderator(&deleting_pk, community) {
                for target_id in nip72::parse_deleted_event_ids(ev) {
                    del_cache.put((target_id.to_ascii_lowercase(), deleting_pk.clone()), ());
                }
            }
        }
    }
    if !approval_events.is_empty() {
        let mut approvals_cache = APPROVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for event in &approval_events {
            if let Some((target_keys, approval, _)) =
                parse_approval_for_community(event, community)
            {
                for key in target_keys {
                    cache_validated_approval(&mut approvals_cache, community, key, approval.clone());
                }
            }
        }
    }
    if !removal_events.is_empty() {
        let mut removals_cache = REMOVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for event in &removal_events {
            if let Some((target_keys, removal)) = parse_removal_for_community(event, community) {
                for key in target_keys {
                    cache_validated_removal(&mut removals_cache, community, key, removal.clone());
                }
            }
        }
    }
    MODERATION_LOADED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(community.a_tag.clone(), now);
}

/// Fetch a single community post by event ID (cache-first, then DB + community relays).
/// Rejects events that are not valid NIP-72/NIP-22 posts bound to `community`.
pub async fn fetch_community_post_by_id(
    community: &Community,
    event_id: &str,
) -> std::result::Result<Option<CommunityPost>, String> {
    if let Some(mut cached) = get_cached_post(event_id)
        && coordinates_match(&cached.community_a_tag, &community.a_tag)
    {
        cached.approval_status = compute_approval_status(&cached, community);
        return Ok(Some(cached));
    }
    let eid = EventId::from_hex(event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    let filter = Filter::new().id(eid).limit(1);
    let relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let events = fetch_with_community_relays(vec![filter], &relays, FetchProfile::Ui).await?;
    if let Some(ev) = events.into_iter().next()
        && let Some(mut post) = parse_community_post(&ev, &community.a_tag)
    {
        post.approval_status = compute_approval_status(&post, community);
        cache_post(post.clone());
        return Ok(Some(post));
    }
    Ok(None)
}

/// Fetch all replies in a thread rooted at `root_post_id` inside `community`.
pub async fn fetch_post_replies(
    community: &Community,
    root_post_id: &str,
    limit: usize,
) -> std::result::Result<Vec<CommunityPost>, String> {
    let f_upper = replies_filter(root_post_id, &community.a_tag, limit);
    let f_lower = Filter::new()
        .kinds(vec![Kind::Comment, Kind::TextNote])
        .custom_tag(SingleLetterTag::LOWERCASE_A, &community.a_tag)
        .custom_tag(SingleLetterTag::LOWERCASE_E, root_post_id)
        .limit(limit);
    let f_e_only = Filter::new()
        .kinds(vec![Kind::Comment, Kind::TextNote])
        .custom_tag(SingleLetterTag::LOWERCASE_E, root_post_id)
        .limit(limit);
    let relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let events = fetch_with_community_relays(
        vec![f_upper, f_lower, f_e_only],
        &relays,
        FetchProfile::Ui,
    )
    .await?;

    let current_pk = crate::stores::auth_store::get_pubkey();
    let viewer_is_mod = current_pk
        .as_deref()
        .is_some_and(|pk| is_community_moderator(pk, community));

    let mut seen = HashSet::new();
    let mut replies = Vec::new();
    for ev in events {
        if ev.id.to_hex() == root_post_id || !seen.insert(ev.id) {
            continue;
        }
        if !matches!(ev.kind, Kind::Comment | Kind::TextNote) {
            continue;
        }
        // Reject replies explicitly tagged to a DIFFERENT community.
        let targets_other_community = ev.tags.iter().any(|t| {
            matches!(t.kind(), "a" | "A")
                && t.content().is_some_and(|v| {
                    v.starts_with("34550:") && !coordinates_match(v, &community.a_tag)
                })
        });
        if targets_other_community {
            continue;
        }
        let mut post = parse_community_post(&ev, &community.a_tag).unwrap_or_else(|| {
            let parent_id = ev
                .tags
                .iter()
                .filter(|t| t.as_slice().first().map(|s| s.as_str()) == Some("e"))
                .filter_map(|t| t.as_slice().get(1).cloned())
                .next_back()
                .or_else(|| Some(root_post_id.to_string()));
            CommunityPost {
                id: ev.id.to_hex(),
                pubkey: ev.pubkey.to_hex(),
                content: ev.content.clone(),
                title: None,
                community_a_tag: community.a_tag.clone(),
                parent_id,
                parent_pubkey: None,
                kind: ev.kind.as_u16(),
                created_at: ev.created_at.as_secs(),
                event: ev.clone(),
                approval_status: ApprovalStatus::Pending,
                is_top_level: false,
            }
        });
        post.approval_status = compute_approval_status(&post, community);
        let is_own = current_pk
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&post.pubkey));
        let visible = match post.approval_status {
            ApprovalStatus::Removed(_) => false,
            ApprovalStatus::Pending => viewer_is_mod || is_own,
            ApprovalStatus::Approved(_) | ApprovalStatus::AutoApproved(_) => true,
        };
        if visible {
            replies.push(post);
        }
    }
    replies.sort_compact_by_key(|p| p.created_at);
    cache_posts(&replies);
    Ok(replies)
}

/// Fetch pending posts for moderation queue
pub async fn fetch_pending_posts(
    community: &Community,
) -> std::result::Result<Vec<CommunityPost>, String> {
    let page = fetch_community_posts_page(community, 200, true, None, true).await?;
    Ok(page
        .posts
        .into_iter()
        .filter(|p| matches!(p.approval_status, ApprovalStatus::Pending))
        .collect())
}

/// Fetch explicitly removed/banned posts for the moderator-only Mod Center view.
pub async fn fetch_removed_posts(
    community: &Community,
) -> std::result::Result<Vec<CommunityPost>, String> {
    ensure_community_moderation_loaded(community, false).await;
    let posts_filter = posts_filter_by_community(&community.a_tag, 200, None);
    let legacy_filter = legacy_posts_filter_by_community(&community.a_tag, 200, None);
    let request_relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let events = fetch_with_community_relays(
        vec![posts_filter, legacy_filter],
        &request_relays,
        FetchProfile::Ui,
    )
    .await?;
    let mut removed: Vec<CommunityPost> = events
        .iter()
        .filter_map(|e| parse_community_post(e, &community.a_tag))
        .map(|mut post| {
            post.approval_status = compute_approval_status(&post, community);
            post
        })
        .filter(|p| matches!(p.approval_status, ApprovalStatus::Removed(_)))
        .collect();
    removed.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
    Ok(removed)
}

/// Whether a members-list event (kinds 34551/34552/34553) may be trusted for
/// the community named by `coordinate` (`34550:<pubkey-hex>:<d>`): when only the
/// coordinate is known, the list must be signed by the community owner named in
/// the coordinate. Pure function.
pub fn member_list_is_authentic(event: &NostrEvent, coordinate: &str) -> bool {
    let mut parts = coordinate.splitn(3, ':');
    let (kind, pubkey) = match (parts.next(), parts.next(), parts.next()) {
        (Some(kind), Some(pubkey), Some(_identifier)) => (kind, pubkey),
        _ => return false,
    };
    if kind.parse::<u16>().ok() != Some(KIND_COMMUNITY_DEFINITION) {
        return false;
    }
    PublicKey::from_hex(pubkey).is_ok() && event.pubkey.to_hex().eq_ignore_ascii_case(pubkey)
}

/// Cache `event`'s `p` tags as the approved-member set of `coordinate` if authentic
/// AND not a NIP-9B structured rules event.
fn cache_member_list_if_authentic(event: &NostrEvent, coordinate: String) -> Option<String> {
    if !member_list_is_authentic(event, &coordinate) {
        log::warn!(
            "Ignoring approved member list {} for {}: author {} is not the community owner named in the coordinate",
            event.id.to_hex(),
            coordinate,
            truncate_pubkey(&event.pubkey.to_hex())
        );
        return None;
    }
    let payload = nip72::parse_kind_34551(event)?;
    match payload {
        Kind34551Payload::StructuredRules(rules) => {
            if dioxus::core::Runtime::try_current().is_some() {
                COMMUNITY_RULES_CACHE
                    .resolve()
                    .insert_entry(coordinate, rules);
            }
            None
        }
        Kind34551Payload::ApprovedMembers(list) => {
            let members: HashSet<String> = list.pubkeys.into_iter().collect();
            if dioxus::core::Runtime::try_current().is_some() {
                APPROVED_MEMBERS_CACHE
                    .resolve()
                    .insert_entry(coordinate.clone(), members);
            }
            Some(coordinate)
        }
    }
}

/// Fetch communities where user is owner, moderator, or approved member.
pub async fn fetch_user_communities(
    user_pubkey: &str,
) -> std::result::Result<Vec<Community>, String> {
    let client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    crate::stores::nostr_client::ensure_relays_ready(&client).await;
    let pubkey = PublicKey::from_hex(user_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let owned_filter = Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .author(pubkey);
    let mod_filter = Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .pubkey(pubkey);
    let member_filter = Filter::new()
        .kind(Kind::Custom(KIND_APPROVED_MEMBERS))
        .pubkey(pubkey);
    let recent_filter = Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .limit(200);

    let all_events = crate::stores::nostr_client::fetch_with_client(
        &client,
        FetchTarget::Auto(vec![owned_filter, mod_filter, member_filter, recent_filter]),
        FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to fetch owned: {}", e))?;

    let is_definition = |e: &NostrEvent| e.kind.as_u16() == KIND_COMMUNITY_DEFINITION;
    let has_pubkey_tag =
        |e: &NostrEvent, pk: &PublicKey| e.tags.public_keys().any(|p| p == *pk);

    let owned_events: Vec<_> = all_events
        .iter()
        .filter(|e| is_definition(e) && e.pubkey == pubkey)
        .cloned()
        .collect();
    let mod_events: Vec<_> = all_events
        .iter()
        .filter(|e| is_definition(e) && has_pubkey_tag(e, &pubkey))
        .cloned()
        .collect();
    let member_events: Vec<_> = all_events
        .iter()
        .filter(|e| e.kind.as_u16() == KIND_APPROVED_MEMBERS)
        .cloned()
        .collect();
    let recent_events: Vec<_> = all_events
        .iter()
        .filter(|e| is_definition(e))
        .cloned()
        .collect();

    let mut by_coord: HashMap<String, Community> = HashMap::new();
    let user_pk_str = user_pubkey.to_ascii_lowercase();

    for event in owned_events {
        if let Some(community) = parse_community_event(&event) {
            let replace = by_coord
                .get(&community.a_tag)
                .is_none_or(|p| community.created_at > p.created_at);
            if replace {
                by_coord.insert(community.a_tag.clone(), community);
            }
        }
    }
    for event in mod_events {
        if let Some(community) = parse_community_event(&event)
            && is_community_moderator(&user_pk_str, &community)
        {
            let replace = by_coord
                .get(&community.a_tag)
                .is_none_or(|p| community.created_at > p.created_at);
            if replace {
                by_coord.insert(community.a_tag.clone(), community);
            }
        }
    }

    // Deduplicate `kind 34551` member/rules events by `(coordinate, is_rules)` keeping strictly
    // the newest `created_at` so stale relay responses never overwrite newer member lists.
    let mut newest_34551: HashMap<(String, bool), NostrEvent> = HashMap::new();
    for event in member_events {
        let coord = event
            .tags
            .iter()
            .find(|t| t.kind() == "a")
            .and_then(|t| t.content())
            .and_then(normalize_coordinate)
            .or_else(|| {
                event
                    .tags
                    .iter()
                    .find(|t| t.kind() == "d")
                    .and_then(|t| t.content())
                    .and_then(normalize_coordinate)
            });
        let Some(coord) = coord else {
            continue;
        };
        if !member_list_is_authentic(&event, &coord) {
            continue;
        }
        let Some(payload) = nip72::parse_kind_34551(&event) else {
            continue;
        };
        let is_rules = matches!(payload, Kind34551Payload::StructuredRules(_));
        let key = (coord, is_rules);
        let replace = newest_34551
            .get(&key)
            .is_none_or(|prev| event.created_at > prev.created_at);
        if replace {
            newest_34551.insert(key, event);
        }
    }

    let mut member_community_a_tags: HashSet<String> = HashSet::new();
    for ((coord, _), event) in newest_34551 {
        if let Some(matched_coord) = cache_member_list_if_authentic(&event, coord) {
            member_community_a_tags.insert(matched_coord);
        }
    }

    let missing_coords: Vec<String> = member_community_a_tags
        .into_iter()
        .filter(|c| !by_coord.contains_key(c))
        .collect();
    if !missing_coords.is_empty() {
        for comm in fetch_communities_by_a_tags(&missing_coords).await {
            by_coord.entry(comm.a_tag.clone()).or_insert(comm);
        }
    }

    for event in recent_events {
        if let Some(community) = parse_community_event(&event) {
            let is_member = dioxus::core::Runtime::try_current().is_some()
                && APPROVED_MEMBERS_CACHE
                    .resolve()
                    .peek_entry(&community.a_tag)
                    .is_some_and(|members| members.contains(&user_pk_str));
            if (is_community_moderator(&user_pk_str, &community) || is_member)
                && !by_coord.contains_key(&community.a_tag)
            {
                by_coord.insert(community.a_tag.clone(), community);
            }
        }
    }

    let mut communities: Vec<Community> = by_coord.into_values().collect();
    communities.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_communities(&communities);
    Ok(communities)
}

/// Search communities by name/description/categories (NIP-50 first, client-side fallback).
pub async fn search_communities(
    query: &str,
    limit: usize,
) -> std::result::Result<Vec<Community>, String> {
    let client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let query_lower = query.to_ascii_lowercase();
    let search_filter = Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .search(query)
        .limit(limit);
    let search_result = crate::stores::nostr_client::fetch_with_client(
        &client,
        FetchTarget::Auto(vec![search_filter]),
        FetchProfile::Search,
    )
    .await;
    if let Ok(events) = search_result
        && !events.is_empty()
    {
        let communities = dedup_newest_communities(events);
        cache_communities(&communities);
        return Ok(communities);
    }

    let fallback_filter = Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .limit(500);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        FetchTarget::Auto(vec![fallback_filter]),
        FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Search fallback failed: {}", e))?;

    let mut communities: Vec<Community> = dedup_newest_communities(events)
        .into_iter()
        .filter(|c| {
            c.name
                .as_ref()
                .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower))
                || c.description
                    .as_ref()
                    .is_some_and(|d| d.to_ascii_lowercase().contains(&query_lower))
                || c.d_tag.to_ascii_lowercase().contains(&query_lower)
                || c.categories
                    .iter()
                    .any(|t| t.to_ascii_lowercase().contains(&query_lower))
        })
        .take(limit)
        .collect();
    communities.sort_compact_by(|a, b| {
        let a_hit = a
            .name
            .as_ref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower));
        let b_hit = b
            .name
            .as_ref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower));
        b_hit.cmp(&a_hit)
    });
    cache_communities(&communities);
    Ok(communities)
}

/// Fetch communities with pagination (`until` cursor).
pub async fn fetch_communities_page(
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<Community>, String> {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    let events =
        crate::stores::nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10))
            .await
            .map_err(|e| format!("Failed to fetch communities page: {}", e))?;
    let communities = dedup_newest_communities(events);
    cache_communities(&communities);
    Ok(communities)
}

/// Build dual-identifier filters (`d = community.d_tag` and `d = community.a_tag`)
/// authored by community owner + moderators for addressable list kinds (`34551..34554`).
pub(super) fn community_list_filters(community: &Community, kind: u16) -> Vec<Filter> {
    let mods = community_moderator_pubkeys(community);
    let mut f_d = Filter::new()
        .kind(Kind::Custom(kind))
        .identifier(&community.d_tag)
        .limit(5);
    let mut f_a = Filter::new()
        .kind(Kind::Custom(kind))
        .identifier(&community.a_tag)
        .limit(5);
    if !mods.is_empty() {
        f_d = f_d.authors(mods.clone());
        f_a = f_a.authors(mods);
    }
    vec![f_d, f_a]
}

/// Fetch approved members list (`kind 34551`) and optional NIP-9B structured rules (`kind 34551`)
/// for a community, safely separating the two payloads.
pub async fn fetch_approved_members(
    community: &Community,
) -> std::result::Result<HashSet<String>, String> {
    let filters = community_list_filters(community, KIND_APPROVED_MEMBERS);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let events = fetch_with_community_relays(filters, &relays, FetchProfile::Ui)
        .await
        .map_err(|e| format!("Failed to fetch approved members: {}", e))?;

    let mut member_events = Vec::new();
    let mut rules_events = Vec::new();
    for ev in events {
        if !is_community_moderator(&ev.pubkey.to_hex(), community)
            || !community_list_targets_community(&ev, community)
        {
            continue;
        }
        match nip72::parse_kind_34551(&ev) {
            Some(Kind34551Payload::StructuredRules(rules)) => {
                rules_events.push((ev.created_at, rules));
            }
            Some(Kind34551Payload::ApprovedMembers(_)) => {
                member_events.push(ev);
            }
            None => {}
        }
    }

    if let Some((_, latest_rules)) = rules_events.into_iter().max_by_key(|(ts, _)| *ts)
        && dioxus::core::Runtime::try_current().is_some()
    {
        COMMUNITY_RULES_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), latest_rules);
    }

    let Some(event) = newest_community_list_event(member_events, community) else {
        let cached = if dioxus::core::Runtime::try_current().is_some() {
            APPROVED_MEMBERS_CACHE
                .resolve()
                .peek_entry(&community.a_tag)
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        return Ok(cached);
    };
    let members: HashSet<String> = member_list_pubkeys(&event).into_iter().collect();
    if dioxus::core::Runtime::try_current().is_some() {
        APPROVED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), members.clone());
    }
    Ok(members)
}

/// Fetch declined members list (`kind 34552`) for a community.
pub async fn fetch_declined_members(
    community: &Community,
) -> std::result::Result<HashSet<String>, String> {
    let filters = community_list_filters(community, KIND_DECLINED_MEMBERS);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let events = fetch_with_community_relays(filters, &relays, FetchProfile::Ui)
        .await
        .map_err(|e| format!("Failed to fetch declined members: {}", e))?;
    let Some(event) = newest_community_list_event(events, community) else {
        let cached = if dioxus::core::Runtime::try_current().is_some() {
            DECLINED_MEMBERS_CACHE
                .resolve()
                .peek_entry(&community.a_tag)
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        return Ok(cached);
    };
    let members: HashSet<String> = member_list_pubkeys(&event).into_iter().collect();
    if dioxus::core::Runtime::try_current().is_some() {
        DECLINED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), members.clone());
    }
    Ok(members)
}

/// Fetch banned members list (`kind 34553`) for a community.
pub async fn fetch_banned_members(
    community: &Community,
) -> std::result::Result<HashSet<String>, String> {
    let filters = community_list_filters(community, KIND_BANNED_MEMBERS);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let events = fetch_with_community_relays(filters, &relays, FetchProfile::Ui)
        .await
        .map_err(|e| format!("Failed to fetch banned members: {}", e))?;
    let Some(event) = newest_community_list_event(events, community) else {
        let cached = if dioxus::core::Runtime::try_current().is_some() {
            BANNED_MEMBERS_CACHE
                .resolve()
                .peek_entry(&community.a_tag)
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        return Ok(cached);
    };
    let members: HashSet<String> = member_list_pubkeys(&event).into_iter().collect();
    if dioxus::core::Runtime::try_current().is_some() {
        BANNED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), members.clone());
    }
    Ok(members)
}

/// Fetch pinned post IDs (`kind 34554`) for a community.
pub async fn fetch_pinned_posts(
    community: &Community,
) -> std::result::Result<Vec<String>, String> {
    let filters = community_list_filters(community, KIND_PINNED_POSTS);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let events = fetch_with_community_relays(filters, &relays, FetchProfile::Ui)
        .await
        .map_err(|e| format!("Failed to fetch pinned posts: {}", e))?;
    let Some(event) = newest_community_list_event(events, community) else {
        let cached = if dioxus::core::Runtime::try_current().is_some() {
            PINNED_POSTS_CACHE
                .resolve()
                .peek_entry(&community.a_tag)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        return Ok(cached);
    };
    let pinned = nip72::parse_pinned_posts(&event);
    if dioxus::core::Runtime::try_current().is_some() {
        PINNED_POSTS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), pinned.clone());
    }
    Ok(pinned)
}

/// Fetch user's pinned groups (`kind 34555`, read-side interop alongside NIP-51 `10004`).
pub async fn fetch_user_pinned_groups_34555(
    user_pubkey: &str,
) -> std::result::Result<Vec<PinnedGroupRef>, String> {
    let client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey = PublicKey::from_hex(user_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PINNED_GROUPS))
        .author(pubkey)
        .limit(5);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        FetchTarget::Auto(vec![filter]),
        FetchProfile::Fast,
    )
    .await
    .map_err(|e| format!("Failed to fetch pinned groups: {}", e))?;
    let newest = events.into_iter().max_by_key(|e| e.created_at);
    Ok(newest
        .map(|ev| nip72::parse_pinned_groups(&ev))
        .unwrap_or_default())
}

/// Fetch user's pending join requests across all communities.
pub async fn fetch_user_join_requests(
    user_pubkey: &str,
) -> std::result::Result<Vec<JoinRequest>, String> {
    let client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey = PublicKey::from_hex(user_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_JOIN_REQUEST))
        .author(pubkey)
        .limit(100);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        FetchTarget::Auto(vec![filter]),
        FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to fetch join requests: {}", e))?;
    let requests: Vec<JoinRequest> = events
        .into_iter()
        .filter_map(|e| parse_join_request(&e))
        .collect();
    if dioxus::core::Runtime::try_current().is_some() {
        let store = USER_PENDING_REQUESTS.resolve();
        for request in &requests {
            store.insert_entry(request.community_a_tag.clone(), request.clone());
        }
    }
    Ok(requests)
}

/// Fetch pending join requests (`kind 4552`) for a community (filtering out users who
/// already joined, were declined/banned, or sent a newer `kind 4553` leave request).
pub async fn fetch_community_join_requests(
    community: &Community,
) -> std::result::Result<Vec<JoinRequest>, String> {
    let join_filter = Filter::new()
        .kind(Kind::Custom(KIND_JOIN_REQUEST))
        .custom_tag(SingleLetterTag::LOWERCASE_A, &community.a_tag)
        .limit(200);
    let leave_filter = Filter::new()
        .kind(Kind::Custom(KIND_LEAVE_REQUEST))
        .custom_tag(SingleLetterTag::LOWERCASE_A, &community.a_tag)
        .limit(200);
    let relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let events =
        fetch_with_community_relays(vec![join_filter, leave_filter], &relays, FetchProfile::Ui)
            .await
            .map_err(|e| format!("Failed to fetch community join requests: {}", e))?;

    let mut latest_leave_by_user: HashMap<String, u64> = HashMap::new();
    let mut latest_join_by_user: HashMap<String, JoinRequest> = HashMap::new();
    for ev in events {
        if ev.kind.as_u16() == KIND_LEAVE_REQUEST {
            if let Some(leave) = nip72::parse_leave_request(&ev)
                && coordinates_match(&leave.community_a_tag, &community.a_tag)
            {
                let entry = latest_leave_by_user
                    .entry(leave.user_pubkey.to_ascii_lowercase())
                    .or_insert(0);
                if leave.created_at > *entry {
                    *entry = leave.created_at;
                }
            }
        } else if let Some(req) = parse_join_request(&ev)
            && coordinates_match(&req.community_a_tag, &community.a_tag)
        {
            let pk = req.user_pubkey.to_ascii_lowercase();
            let replace = latest_join_by_user
                .get(&pk)
                .is_none_or(|prev| req.created_at > prev.created_at);
            if replace {
                latest_join_by_user.insert(pk, req);
            }
        }
    }

    let has_rt = dioxus::core::Runtime::try_current().is_some();
    let approved_set = has_rt
        .then(|| APPROVED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag))
        .flatten();
    let declined_set = has_rt
        .then(|| DECLINED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag))
        .flatten();
    let banned_set = has_rt
        .then(|| BANNED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag))
        .flatten();

    let mut pending_requests: Vec<JoinRequest> = latest_join_by_user
        .into_values()
        .filter(|r| {
            let pk = r.user_pubkey.to_ascii_lowercase();
            if is_community_moderator(&pk, community) {
                return false;
            }
            if latest_leave_by_user
                .get(&pk)
                .is_some_and(|&leave_ts| leave_ts >= r.created_at)
            {
                return false;
            }
            let is_approved = approved_set.as_ref().is_some_and(|s| s.contains(&pk));
            let is_declined = declined_set.as_ref().is_some_and(|s| s.contains(&pk));
            let is_banned = banned_set.as_ref().is_some_and(|s| s.contains(&pk));
            !is_approved && !is_declined && !is_banned
        })
        .collect();
    pending_requests.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));

    if has_rt {
        PENDING_JOIN_REQUESTS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), pending_requests.clone());
    }
    Ok(pending_requests)
}

/// Fetch community NIP-56 reports (`kind 1984`) and moderator close-report resolutions (`kind 4554`).
pub async fn fetch_community_reports(
    community: &Community,
) -> std::result::Result<Vec<CommunityReport>, String> {
    let report_filter = Filter::new()
        .kind(Kind::Custom(KIND_REPORT))
        .custom_tag(SingleLetterTag::LOWERCASE_A, &community.a_tag)
        .limit(200);
    let mods = community_moderator_pubkeys(community);
    let mut close_filter = Filter::new()
        .kind(Kind::Custom(KIND_CLOSE_REPORT))
        .custom_tag(SingleLetterTag::LOWERCASE_A, &community.a_tag)
        .limit(200);
    if !mods.is_empty() {
        close_filter = close_filter.authors(mods);
    }

    let relays = community.all_relay_urls();
    let events =
        fetch_with_community_relays(vec![report_filter, close_filter], &relays, FetchProfile::Ui)
            .await
            .map_err(|e| format!("Failed to fetch community reports: {}", e))?;

    let mut reports: Vec<CommunityReport> = Vec::new();
    let mut closures: HashMap<String, CommunityCloseReport> = HashMap::new();

    for ev in events {
        match ev.kind.as_u16() {
            KIND_REPORT => {
                if let Some(rep) = nip72::parse_community_report(&ev)
                    && coordinates_match(&rep.community_a_tag, &community.a_tag)
                {
                    reports.push(rep);
                }
            }
            KIND_CLOSE_REPORT => {
                if let Some(close) = nip72::parse_close_report(&ev)
                    && is_community_moderator(&close.moderator_pubkey, community)
                    && moderation_event_targets_community(
                        close.community_a_tag.as_deref(),
                        community,
                    )
                {
                    let replace = closures
                        .get(&close.report_id)
                        .is_none_or(|prev| close.closed_at > prev.closed_at);
                    if replace {
                        closures.insert(close.report_id.clone(), close);
                    }
                }
            }
            _ => {}
        }
    }

    for report in &mut reports {
        if let Some(close) = closures.get(&report.id) {
            report.closed_by = Some(close.moderator_pubkey.clone());
            report.close_reason = close.reason.clone();
            report.closed_at = Some(close.closed_at);
        }
    }
    reports.sort_compact_by(|a, b| {
        a.is_closed()
            .cmp(&b.is_closed())
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    if dioxus::core::Runtime::try_current().is_some() {
        COMMUNITY_REPORTS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), reports.clone());
    }
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    fn member_list(keys: &nostr::key::Keys, coordinate: &str) -> NostrEvent {
        let member = nostr::key::Keys::generate().public_key().to_hex();
        EventBuilder::new(Kind::Custom(KIND_APPROVED_MEMBERS), "")
            .tags(vec![
                Tag::parse(["d", "test-community"]).unwrap(),
                Tag::parse(["a", coordinate]).unwrap(),
                Tag::parse(["p", member.as_str()]).unwrap(),
            ])
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn member_list_is_authentic_requires_the_owner_named_in_the_coordinate() {
        let owner = nostr::key::Keys::generate();
        let coordinate = format!("34550:{}:test-community", owner.public_key().to_hex());
        let list = member_list(&owner, &coordinate);
        assert!(member_list_is_authentic(&list, &coordinate));
        let upper = format!(
            "34550:{}:test-community",
            owner.public_key().to_hex().to_uppercase()
        );
        assert!(member_list_is_authentic(&list, &upper));
        let stranger = nostr::key::Keys::generate();
        let forged = member_list(&stranger, &coordinate);
        assert!(!member_list_is_authentic(&forged, &coordinate));
    }

    #[test]
    fn member_list_is_authentic_rejects_malformed_coordinates() {
        let owner = nostr::key::Keys::generate();
        let list = member_list(&owner, "34550:irrelevant:test-community");
        let owner_hex = owner.public_key().to_hex();
        let no_identifier = format!("34550:{owner_hex}");
        let bad_kind = format!("not-a-kind:{owner_hex}:test-community");
        let other_kind = format!("{KIND_APPROVED_MEMBERS}:{owner_hex}:test-community");
        let bad_pubkey = format!("34550:{}:test-community", "zz".repeat(32));
        for malformed in [
            "",
            "34550",
            "34550:",
            no_identifier.as_str(),
            "not-a-coordinate",
            bad_kind.as_str(),
            other_kind.as_str(),
            bad_pubkey.as_str(),
        ] {
            assert!(
                !member_list_is_authentic(&list, malformed),
                "expected `{malformed}` to be rejected"
            );
        }
    }
}
