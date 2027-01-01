use super::*;
use crate::stores::publish_queue::types::QueueEventType;

async fn enqueue_community_event(
    builder: EventBuilder,
    target_relays: &[String],
) -> std::result::Result<NostrEvent, String> {
    if target_relays.is_empty() {
        crate::stores::publish_queue::enqueue_builder(builder, QueueEventType::Community).await
    } else {
        crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
            builder,
            QueueEventType::Community,
            target_relays,
        )
        .await
    }
}

/// Publish a new or updated NIP-72 community definition (`kind 34550`),
/// caching the resulting [`Community`] and returning `(event_id, naddr)`.
pub async fn publish_community_definition(
    params: &CommunityDefinitionParams<'_>,
    extra_tags: Vec<Tag>,
) -> std::result::Result<(String, String), String> {
    let mut tags = nip72::build_community_definition_tags(params);
    tags.extend(extra_tags);

    let builder = EventBuilder::new(Kind::Custom(KIND_COMMUNITY_DEFINITION), "").tags(tags);
    let target_relays: Vec<String> = params
        .relays
        .iter()
        .filter(|r| {
            matches!(
                r.marker,
                None | Some(CommunityRelayMarker::Author)
            )
        })
        .map(|r| r.url.clone())
        .collect();

    let event = enqueue_community_event(builder, &target_relays)
        .await
        .map_err(|e| format!("Failed to sign community: {}", e))?;
    let event_id = event.id.to_hex();
    let naddr = if let Some(comm) = parse_community_event(&event) {
        let n = comm.naddr.clone();
        cache_community(comm);
        n
    } else {
        String::new()
    };
    log::info!("Community definition published: {}", event_id);
    Ok((event_id, naddr))
}

pub(crate) fn build_community_post_builder(
    community: &Community,
    content: &str,
) -> std::result::Result<EventBuilder, String> {
    let coord = Coordinate::new(
        Kind::Custom(KIND_COMMUNITY_DEFINITION),
        PublicKey::from_hex(&community.pubkey).map_err(|e| e.to_string())?,
    )
    .identifier(&community.d_tag);
    let hint = community
        .primary_relay_hint(Some(CommunityRelayMarker::Requests))
        .and_then(|u| RelayUrl::parse(&u).ok());
    let root_target =
        CommentTarget::coordinate(Cow::Owned(coord.clone()), hint.clone().map(Cow::Owned));
    let parent_target = CommentTarget::coordinate(Cow::Owned(coord), hint.clone().map(Cow::Owned));
    let mut builder = CommentBuilder::new(content, parent_target)
        .root(root_target)
        .into_event_builder();
    // NIP-22 requires `E` and `e` alongside `A` and `a` for addressable community roots.
    if !builder.tags.iter().any(|t| t.kind() == "E") {
        builder = builder.tag(Tag::from(nostr::nips::nip22::Nip22Tag::Event {
            id: community.event.id,
            relay_hint: hint.clone(),
            public_key: Some(community.event.pubkey),
            uppercase: true,
        }));
    }
    if !builder.tags.iter().any(|t| t.kind() == "e") {
        builder = builder.tag(Tag::from(nostr::nips::nip22::Nip22Tag::Event {
            id: community.event.id,
            relay_hint: hint,
            public_key: Some(community.event.pubkey),
            uppercase: false,
        }));
    }
    Ok(builder)
}

/// Publish a top-level post (`kind 1111`) to `community` with optional extra tags
/// (Blossom `imeta`, NIP-36 `content-warning`, zap splits, mentions, hashtags, title).
pub async fn post_to_community_with_tags(
    community: &Community,
    content: &str,
    extra_tags: Vec<Tag>,
) -> std::result::Result<String, String> {
    let mut builder = build_community_post_builder(community, content)?;
    if !extra_tags.is_empty() {
        builder = builder.tags(extra_tags);
    }
    let relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign post: {}", e))?;
    if let Some(mut post) = parse_community_post(&event, &community.a_tag) {
        post.approval_status = compute_approval_status(&post, community);
        cache_post(post);
    }
    let event_id = event.id.to_hex();
    log::info!("Community post published: {}", event_id);
    Ok(event_id)
}

pub(crate) fn build_community_reply_builder(
    community: &Community,
    parent_post: &CommunityPost,
    content: &str,
) -> std::result::Result<EventBuilder, String> {
    let community_coord = Coordinate::new(
        Kind::Custom(KIND_COMMUNITY_DEFINITION),
        PublicKey::from_hex(&community.pubkey).map_err(|e| e.to_string())?,
    )
    .identifier(&community.d_tag);
    let parent_id = EventId::from_hex(&parent_post.id)
        .map_err(|e| format!("Invalid parent event ID: {}", e))?;
    let parent_pubkey = PublicKey::from_hex(&parent_post.pubkey)
        .map_err(|e| format!("Invalid parent pubkey: {}", e))?;
    let hint = community
        .primary_relay_hint(Some(CommunityRelayMarker::Requests))
        .and_then(|u| RelayUrl::parse(&u).ok());
    let root_target =
        CommentTarget::coordinate(Cow::Owned(community_coord), hint.clone().map(Cow::Owned));
    let parent_target = CommentTarget::event(
        parent_id,
        Kind::from_u16(parent_post.kind),
        Some(parent_pubkey),
        hint.clone().map(Cow::Owned),
    );
    let mut builder = CommentBuilder::new(content, parent_target)
        .root(root_target)
        .into_event_builder();
    // NIP-22 requires uppercase `E` alongside uppercase `A` for addressable community roots.
    if !builder.tags.iter().any(|t| t.kind() == "E") {
        builder = builder.tag(Tag::from(nostr::nips::nip22::Nip22Tag::Event {
            id: community.event.id,
            relay_hint: hint,
            public_key: Some(community.event.pubkey),
            uppercase: true,
        }));
    }
    Ok(builder)
}

pub async fn reply_to_post_with_tags(
    community: &Community,
    parent_post: &CommunityPost,
    content: &str,
    extra_tags: Vec<Tag>,
) -> std::result::Result<String, String> {
    let mut builder = build_community_reply_builder(community, parent_post, content)?;
    if !extra_tags.is_empty() {
        builder = builder.tags(extra_tags);
    }
    let relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign reply: {}", e))?;
    if let Some(mut post) = parse_community_post(&event, &community.a_tag) {
        post.approval_status = compute_approval_status(&post, community);
        cache_post(post);
    }
    let event_id = event.id.to_hex();
    log::info!("Community reply published: {}", event_id);
    Ok(event_id)
}

pub async fn approve_post(
    community: &Community,
    post: &CommunityPost,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let post_json = serde_json::to_string(&post.event).unwrap_or_default();
    let coord = Coordinate::new(
        Kind::Custom(KIND_COMMUNITY_DEFINITION),
        PublicKey::from_hex(&community.pubkey).map_err(|e| e.to_string())?,
    )
    .identifier(&community.d_tag);
    let hint = community
        .primary_relay_hint(Some(CommunityRelayMarker::Approvals))
        .and_then(|u| RelayUrl::parse(&u).ok());
    let mut tags: Vec<Tag> = vec![
        Tag::coordinate(coord, hint),
        Tag::event(EventId::from_hex(&post.id).map_err(|e| e.to_string())?),
        Tag::public_key(PublicKey::from_hex(&post.pubkey).map_err(|e| e.to_string())?),
        Tag::custom("k", vec![post.kind.to_string()]),
    ];
    if let Some(target_coord) = post_target_coordinate(&post.event)
        && let Ok(coord_tag) = Tag::parse(["a", target_coord.as_str()])
    {
        tags.push(coord_tag);
    }
    let prev_removal_ts = REMOVALS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&(community.a_tag.clone(), post.id.to_ascii_lowercase()))
        .map(|r| r.removed_at);
    let mut builder = EventBuilder::new(Kind::Custom(KIND_APPROVAL), &post_json).tags(tags);
    if let Some(prev_ts) = prev_removal_ts {
        let ts = nostrblue_protocol::event::next_monotonic_created_at(
            prev_ts,
            crate::platform::timestamp::now_secs(),
        );
        builder = builder.custom_created_at(ts);
    }
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign approval: {}", e))?;
    let event_id = event.id.to_hex();
    if let Some((target_keys, approval, _)) = parse_approval_for_community(&event, community) {
        let mut cache = APPROVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for key in target_keys {
            cache_validated_approval(&mut cache, community, key, approval.clone());
        }
    }
    log::info!("Post approved: {}", event_id);
    Ok(event_id)
}

pub async fn remove_post(
    community: &Community,
    post: &CommunityPost,
    reason: Option<&str>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let content = reason.unwrap_or("");
    let coord = Coordinate::new(
        Kind::Custom(KIND_COMMUNITY_DEFINITION),
        PublicKey::from_hex(&community.pubkey).map_err(|e| e.to_string())?,
    )
    .identifier(&community.d_tag);
    let hint = community
        .primary_relay_hint(Some(CommunityRelayMarker::Approvals))
        .and_then(|u| RelayUrl::parse(&u).ok());
    let mut tags: Vec<Tag> = vec![
        Tag::coordinate(coord, hint),
        Tag::event(EventId::from_hex(&post.id).map_err(|e| e.to_string())?),
        Tag::public_key(PublicKey::from_hex(&post.pubkey).map_err(|e| e.to_string())?),
        Tag::custom("k", vec![post.kind.to_string()]),
    ];
    if let Some(target_coord) = post_target_coordinate(&post.event)
        && let Ok(coord_tag) = Tag::parse(["a", target_coord.as_str()])
    {
        tags.push(coord_tag);
    }
    let prev_approval_ts = APPROVALS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&(community.a_tag.clone(), post.id.to_ascii_lowercase()))
        .and_then(|list| list.iter().map(|a| a.approved_at).max());
    let mut builder = EventBuilder::new(Kind::Custom(KIND_REMOVAL), content).tags(tags);
    if let Some(prev_ts) = prev_approval_ts {
        let ts = nostrblue_protocol::event::next_monotonic_created_at(
            prev_ts,
            crate::platform::timestamp::now_secs(),
        );
        builder = builder.custom_created_at(ts);
    }
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign removal: {}", e))?;
    let event_id = event.id.to_hex();
    if let Some((target_keys, removal)) = parse_removal_for_community(&event, community) {
        let mut cache = REMOVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for key in target_keys {
            cache_validated_removal(&mut cache, community, key, removal.clone());
        }
    }
    log::info!("Post removed: {}", event_id);
    Ok(event_id)
}

/// Resolve the `d` tag to emit when publishing an addressable community list
/// (`34551`/`34552`/`34553`/`34554`). Owners keep `community.d_tag` for
/// backwards-compatibility; co-moderators use `community.a_tag` to avoid
/// colliding with their own communities sharing a `d_tag`.
fn list_d_tag_for_signer(current_pubkey: &str, community: &Community) -> String {
    if community.pubkey.eq_ignore_ascii_case(current_pubkey) {
        community.d_tag.clone()
    } else {
        community.a_tag.clone()
    }
}

pub async fn update_approved_members(
    community: &Community,
    members: Vec<String>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("Only community moderators can update approved members".to_string());
    }
    let normalized: Vec<String> = members
        .into_iter()
        .filter_map(|m| PublicKey::parse(m.trim()).ok().map(|pk| pk.to_hex()))
        .collect();
    let d_tag = list_d_tag_for_signer(&current_pubkey, community);
    let tags = nip72::build_members_list_tags(&d_tag, &community.a_tag, &normalized);
    let builder = EventBuilder::new(Kind::Custom(KIND_APPROVED_MEMBERS), "").tags(tags);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign approved members: {}", e))?;
    let event_id = event.id.to_hex();
    if dioxus::core::Runtime::try_current().is_some() {
        APPROVED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), normalized.into_iter().collect());
    }
    log::info!("Updated approved members: {}", event_id);
    Ok(event_id)
}

/// Publish an updated declined (`34552`) or banned (`34553`) members list.
async fn publish_moderation_member_list(
    community: &Community,
    kind: u16,
    members: Vec<String>,
    content: &str,
) -> std::result::Result<(String, HashSet<String>), String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let normalized: Vec<String> = members
        .into_iter()
        .filter_map(|m| PublicKey::parse(m.trim()).ok().map(|pk| pk.to_hex()))
        .collect();
    let d_tag = list_d_tag_for_signer(&current_pubkey, community);
    let tags = nip72::build_members_list_tags(&d_tag, &community.a_tag, &normalized);
    let builder = EventBuilder::new(Kind::Custom(kind), content).tags(tags);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign member list (kind {}): {}", kind, e))?;
    Ok((event.id.to_hex(), normalized.into_iter().collect()))
}

pub async fn submit_join_request(
    community: &Community,
    reason: Option<&str>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let status = get_membership_status(&current_pubkey, community);
    match status {
        MembershipStatus::Owner | MembershipStatus::Moderator | MembershipStatus::Member => {
            return Err("You are already a member of this community".to_string());
        }
        MembershipStatus::Pending { .. } => {
            return Err("You already have a pending join request".to_string());
        }
        MembershipStatus::Banned { .. } => {
            return Err("You are banned from this community".to_string());
        }
        _ => {}
    }
    let coord = Coordinate::new(
        Kind::Custom(KIND_COMMUNITY_DEFINITION),
        PublicKey::from_hex(&community.pubkey).map_err(|e| e.to_string())?,
    )
    .identifier(&community.d_tag);
    let hint = community
        .primary_relay_hint(Some(CommunityRelayMarker::Requests))
        .and_then(|u| RelayUrl::parse(&u).ok());
    let content = reason.unwrap_or("");
    let tags: Vec<Tag> = vec![
        Tag::coordinate(coord, hint),
        Tag::public_key(PublicKey::from_hex(&community.pubkey).map_err(|e| e.to_string())?),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_JOIN_REQUEST), content).tags(tags);
    let relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign join request: {}", e))?;
    let event_id = event.id.to_hex();
    let request = JoinRequest {
        id: event_id.clone(),
        community_a_tag: community.a_tag.clone(),
        user_pubkey: current_pubkey,
        reason: reason.map(|s| s.to_string()),
        created_at: crate::platform::timestamp::now_secs(),
        event: Some(event),
    };
    if dioxus::core::Runtime::try_current().is_some() {
        USER_PENDING_REQUESTS
            .resolve()
            .insert_entry(community.a_tag.clone(), request);
    }
    log::info!("Join request submitted: {}", event_id);
    Ok(event_id)
}

/// Publish a NIP-72 extended Leave Request (`kind 4553`).
pub async fn submit_leave_request(
    community: &Community,
    reason: Option<&str>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if community.pubkey.eq_ignore_ascii_case(&current_pubkey) {
        return Err("The community owner cannot leave their own community".to_string());
    }
    let owner_pk = PublicKey::from_hex(&community.pubkey).map_err(|e| e.to_string())?;
    let hint = community.primary_relay_hint(Some(CommunityRelayMarker::Requests));
    let tags = nip72::build_leave_request_tags(&community.a_tag, owner_pk, hint.as_deref());
    let builder = EventBuilder::new(Kind::Custom(KIND_LEAVE_REQUEST), reason.unwrap_or("")).tags(tags);
    let relays = community.relays_for(Some(CommunityRelayMarker::Requests));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign leave request: {}", e))?;
    if dioxus::core::Runtime::try_current().is_some() {
        USER_PENDING_REQUESTS.resolve().remove_entry(&community.a_tag);
        if let Some(mut members) = APPROVED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag) {
            members.remove(&current_pubkey.to_ascii_lowercase());
            APPROVED_MEMBERS_CACHE
                .resolve()
                .insert_entry(community.a_tag.clone(), members);
        }
    }
    Ok(event.id.to_hex())
}

/// Newest list event of `kind` (`34551`/`34552`/`34553`/`34554`) authored by the
/// community owner or moderators, straight from the relays — authoritative base for edits.
pub async fn fetch_newest_members_list(
    community: &Community,
    kind: u16,
) -> std::result::Result<Option<NostrEvent>, String> {
    let filters = super::fetch::community_list_filters(community, kind);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let events = super::fetch::fetch_with_community_relays(
        filters,
        &relays,
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await?;
    let filtered: Vec<NostrEvent> = if kind == KIND_APPROVED_MEMBERS {
        events
            .into_iter()
            .filter(|ev| {
                matches!(
                    nip72::parse_kind_34551(ev),
                    Some(Kind34551Payload::ApprovedMembers(_))
                )
            })
            .collect()
    } else {
        events
    };
    Ok(newest_community_list_event(filtered, community))
}

/// The member list to publish: the relay-returned list when there is one,
/// otherwise the in-memory cache (reached only when relays hold no list at all).
pub fn member_list_base(
    fetched: Option<&NostrEvent>,
    cached: Option<&HashSet<String>>,
) -> Vec<String> {
    match fetched {
        Some(event) => member_list_pubkeys(event),
        None => cached.map(|s| s.iter().cloned().collect()).unwrap_or_default(),
    }
}

/// Add `pubkey` to `list` unless it is already there (hex case-insensitive).
pub fn add_member(list: &mut Vec<String>, pubkey: &str) {
    if !list.iter().any(|m| m.eq_ignore_ascii_case(pubkey)) {
        list.push(pubkey.to_ascii_lowercase());
    }
}

/// Remove `pubkey` from `list` (hex case-insensitive).
pub fn remove_member(list: &mut Vec<String>, pubkey: &str) {
    list.retain(|m| !m.eq_ignore_ascii_case(pubkey));
}

pub async fn approve_join_request(
    community: &Community,
    request: &JoinRequest,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let fetched = fetch_newest_members_list(community, KIND_APPROVED_MEMBERS)
        .await
        .map_err(|_| {
            "Could not load the current approved members list — check your connection and try again"
                .to_string()
        })?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        APPROVED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut members = member_list_base(fetched.as_ref(), cached.as_ref());
    add_member(&mut members, &request.user_pubkey);
    let result = update_approved_members(community, members).await?;
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(mut requests) = PENDING_JOIN_REQUESTS_CACHE
            .resolve()
            .peek_entry(&community.a_tag)
    {
        requests.retain(|r| !r.user_pubkey.eq_ignore_ascii_case(&request.user_pubkey));
        PENDING_JOIN_REQUESTS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), requests);
    }
    Ok(result)
}

/// Directly add an approved member by hex/npub pubkey (used from Mod Center Members tab).
pub async fn add_approved_member(
    community: &Community,
    user_pubkey: &str,
) -> std::result::Result<String, String> {
    let pk = PublicKey::parse(user_pubkey.trim())
        .map_err(|e| format!("Invalid public key: {}", e))?
        .to_hex();
    let fetched = fetch_newest_members_list(community, KIND_APPROVED_MEMBERS)
        .await
        .map_err(|_| "Could not load the current approved members list".to_string())?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        APPROVED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut members = member_list_base(fetched.as_ref(), cached.as_ref());
    add_member(&mut members, &pk);
    update_approved_members(community, members).await
}

/// Remove a user from the approved members list (`kind 34551`).
pub async fn remove_approved_member(
    community: &Community,
    user_pubkey: &str,
) -> std::result::Result<String, String> {
    let fetched = fetch_newest_members_list(community, KIND_APPROVED_MEMBERS)
        .await
        .map_err(|_| "Could not load the current approved members list".to_string())?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        APPROVED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut members = member_list_base(fetched.as_ref(), cached.as_ref());
    remove_member(&mut members, user_pubkey);
    update_approved_members(community, members).await
}

pub async fn decline_join_request(
    community: &Community,
    user_pubkey: &str,
    reason: Option<&str>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let fetched = fetch_newest_members_list(community, KIND_DECLINED_MEMBERS)
        .await
        .map_err(|_| {
            "Could not load the current declined members list — check your connection and try again"
                .to_string()
        })?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        DECLINED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut declined = member_list_base(fetched.as_ref(), cached.as_ref());
    add_member(&mut declined, user_pubkey);
    let (event_id, updated_set) = publish_moderation_member_list(
        community,
        KIND_DECLINED_MEMBERS,
        declined,
        reason.unwrap_or(""),
    )
    .await?;
    if dioxus::core::Runtime::try_current().is_some() {
        DECLINED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), updated_set);
        if let Some(mut requests) = PENDING_JOIN_REQUESTS_CACHE
            .resolve()
            .peek_entry(&community.a_tag)
        {
            requests.retain(|r| !r.user_pubkey.eq_ignore_ascii_case(user_pubkey));
            PENDING_JOIN_REQUESTS_CACHE
                .resolve()
                .insert_entry(community.a_tag.clone(), requests);
        }
    }
    Ok(event_id)
}

/// Remove a user from the declined members list (`kind 34552`).
pub async fn remove_declined_member(
    community: &Community,
    user_pubkey: &str,
) -> std::result::Result<String, String> {
    let fetched = fetch_newest_members_list(community, KIND_DECLINED_MEMBERS)
        .await
        .map_err(|_| "Could not load the current declined members list".to_string())?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        DECLINED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut declined = member_list_base(fetched.as_ref(), cached.as_ref());
    remove_member(&mut declined, user_pubkey);
    let (event_id, updated_set) =
        publish_moderation_member_list(community, KIND_DECLINED_MEMBERS, declined, "").await?;
    if dioxus::core::Runtime::try_current().is_some() {
        DECLINED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), updated_set);
    }
    Ok(event_id)
}

/// Ban a member (`kind 34553`), also removing them from approved members & pending requests.
pub async fn ban_member(
    community: &Community,
    user_pubkey: &str,
    reason: Option<&str>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let pk = PublicKey::parse(user_pubkey.trim())
        .map_err(|e| format!("Invalid pubkey: {}", e))?
        .to_hex();
    if is_community_moderator(&pk, community) {
        return Err("Cannot ban a community owner or moderator".to_string());
    }
    let fetched = fetch_newest_members_list(community, KIND_BANNED_MEMBERS)
        .await
        .map_err(|_| "Could not load the current banned members list".to_string())?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        BANNED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut banned = member_list_base(fetched.as_ref(), cached.as_ref());
    add_member(&mut banned, &pk);
    let (event_id, updated_set) = publish_moderation_member_list(
        community,
        KIND_BANNED_MEMBERS,
        banned,
        reason.unwrap_or(""),
    )
    .await?;

    if dioxus::core::Runtime::try_current().is_some() {
        BANNED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), updated_set);
        if let Some(mut requests) = PENDING_JOIN_REQUESTS_CACHE
            .resolve()
            .peek_entry(&community.a_tag)
        {
            requests.retain(|r| !r.user_pubkey.eq_ignore_ascii_case(&pk));
            PENDING_JOIN_REQUESTS_CACHE
                .resolve()
                .insert_entry(community.a_tag.clone(), requests);
        }
        // Best-effort removal from approved members if present
        if APPROVED_MEMBERS_CACHE
            .resolve()
            .peek_entry(&community.a_tag)
            .is_some_and(|s| s.contains(&pk))
        {
            let _ = remove_approved_member(community, &pk).await;
        }
    }
    Ok(event_id)
}

/// Unban a member (`kind 34553`).
pub async fn unban_member(
    community: &Community,
    user_pubkey: &str,
) -> std::result::Result<String, String> {
    let fetched = fetch_newest_members_list(community, KIND_BANNED_MEMBERS)
        .await
        .map_err(|_| "Could not load the current banned members list".to_string())?;
    let cached = if dioxus::core::Runtime::try_current().is_some() {
        BANNED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut banned = member_list_base(fetched.as_ref(), cached.as_ref());
    remove_member(&mut banned, user_pubkey);
    let (event_id, updated_set) =
        publish_moderation_member_list(community, KIND_BANNED_MEMBERS, banned, "").await?;
    if dioxus::core::Runtime::try_current().is_some() {
        BANNED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), updated_set);
    }
    Ok(event_id)
}

/// Pin a post inside `community` (`kind 34554`).
pub async fn pin_post(
    community: &Community,
    post_id: &str,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let eid = EventId::from_hex(post_id.trim())
        .map_err(|e| format!("Invalid post event ID: {}", e))?
        .to_hex();
    let fetched = fetch_newest_members_list(community, KIND_PINNED_POSTS)
        .await
        .map_err(|_| "Could not load the current pinned posts list".to_string())?;
    let mut pins = match fetched {
        Some(ev) => nip72::parse_pinned_posts(&ev),
        None => if dioxus::core::Runtime::try_current().is_some() {
            PINNED_POSTS_CACHE
                .resolve()
                .peek_entry(&community.a_tag)
                .unwrap_or_default()
        } else {
            Vec::new()
        },
    };
    if !pins.iter().any(|p| p.eq_ignore_ascii_case(&eid)) {
        pins.insert(0, eid);
    }
    let d_tag = list_d_tag_for_signer(&current_pubkey, community);
    let tags = nip72::build_pinned_posts_tags(&d_tag, &community.a_tag, &pins);
    let builder = EventBuilder::new(Kind::Custom(KIND_PINNED_POSTS), "").tags(tags);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign pinned posts: {}", e))?;
    if dioxus::core::Runtime::try_current().is_some() {
        PINNED_POSTS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), pins);
    }
    Ok(event.id.to_hex())
}

/// Unpin a post inside `community` (`kind 34554`).
pub async fn unpin_post(
    community: &Community,
    post_id: &str,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let fetched = fetch_newest_members_list(community, KIND_PINNED_POSTS)
        .await
        .map_err(|_| "Could not load the current pinned posts list".to_string())?;
    let mut pins = match fetched {
        Some(ev) => nip72::parse_pinned_posts(&ev),
        None => if dioxus::core::Runtime::try_current().is_some() {
            PINNED_POSTS_CACHE
                .resolve()
                .peek_entry(&community.a_tag)
                .unwrap_or_default()
        } else {
            Vec::new()
        },
    };
    pins.retain(|p| !p.eq_ignore_ascii_case(post_id));
    let d_tag = list_d_tag_for_signer(&current_pubkey, community);
    let tags = nip72::build_pinned_posts_tags(&d_tag, &community.a_tag, &pins);
    let builder = EventBuilder::new(Kind::Custom(KIND_PINNED_POSTS), "").tags(tags);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign pinned posts: {}", e))?;
    if dioxus::core::Runtime::try_current().is_some() {
        PINNED_POSTS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), pins);
    }
    Ok(event.id.to_hex())
}

/// Close a NIP-56 community report (`kind 4554`).
pub async fn close_report(
    community: &Community,
    report: &CommunityReport,
    reason: Option<&str>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    let report_eid = EventId::from_hex(&report.id)
        .map_err(|e| format!("Invalid report event ID: {}", e))?;
    let reporter_pk = PublicKey::from_hex(&report.reporter_pubkey).ok();
    let tags = nip72::build_close_report_tags(&community.a_tag, report_eid, reporter_pk);
    let builder =
        EventBuilder::new(Kind::Custom(KIND_CLOSE_REPORT), reason.unwrap_or("")).tags(tags);
    let relays = community.relays_for(Some(CommunityRelayMarker::Approvals));
    let event = enqueue_community_event(builder, &relays)
        .await
        .map_err(|e| format!("Failed to sign close report: {}", e))?;
    if dioxus::core::Runtime::try_current().is_some()
        && let Some(mut reports) = COMMUNITY_REPORTS_CACHE
            .resolve()
            .peek_entry(&community.a_tag)
    {
        let now = crate::platform::timestamp::now_secs();
        for r in &mut reports {
            if r.id == report.id {
                r.closed_by = Some(current_pubkey.clone());
                r.close_reason = reason
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                r.closed_at = Some(now);
            }
        }
        COMMUNITY_REPORTS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), reports);
    }
    Ok(event.id.to_hex())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn member_list_base_prefers_the_relay_list_over_the_cache() {
        let owner = nostr::key::Keys::generate();
        let alice = nostr::key::Keys::generate();
        let bob = nostr::key::Keys::generate();
        let mallory = nostr::key::Keys::generate();
        let alice_hex = alice.public_key().to_hex();
        let bob_hex = bob.public_key().to_hex();
        let remote = EventBuilder::new(Kind::Custom(KIND_APPROVED_MEMBERS), "")
            .tags(vec![
                Tag::parse(["p", alice_hex.as_str()]).unwrap(),
                Tag::parse(["p", bob_hex.as_str()]).unwrap(),
            ])
            .finalize(&owner)
            .unwrap();
        let cached: HashSet<String> = [alice_hex.clone(), mallory.public_key().to_hex()]
            .into_iter()
            .collect();
        let mut base = member_list_base(Some(&remote), Some(&cached));
        base.sort();
        let mut expected = vec![alice_hex.clone(), bob_hex.clone()];
        expected.sort();
        assert_eq!(base, expected);
        let mut cached_base = member_list_base(None, Some(&cached));
        cached_base.sort();
        let mut cached_expected = cached.into_iter().collect::<Vec<_>>();
        cached_expected.sort();
        assert_eq!(cached_base, cached_expected);
        assert!(member_list_base(None, None).is_empty());
    }

    #[test]
    fn add_member_is_idempotent_ignoring_hex_case() {
        let mut list = vec!["ab".repeat(32), "cd".repeat(32)];
        let length = list.len();
        add_member(&mut list, &"AB".repeat(32));
        assert_eq!(list.len(), length, "already-listed member is not duplicated");
        add_member(&mut list, &"ef".repeat(32));
        assert_eq!(list.len(), length + 1);
        assert!(list.contains(&"ef".repeat(32)));
    }

    #[test]
    fn community_post_and_reply_emit_nip22_root_and_parent_tags() {
        let owner = Keys::generate();
        let author = Keys::generate();
        let replier = Keys::generate();
        let a_tag = format!("{}:{}:rust", KIND_COMMUNITY_DEFINITION, owner.public_key().to_hex());
        let comm_event = EventBuilder::new(Kind::Custom(KIND_COMMUNITY_DEFINITION), "")
            .tag(Tag::identifier("rust"))
            .finalize(&owner)
            .unwrap();
        let community = Community {
            id: comm_event.id.to_hex(),
            pubkey: owner.public_key().to_hex(),
            d_tag: "rust".to_string(),
            name: Some("Rust".to_string()),
            description: None,
            image: None,
            image_dims: None,
            banner: None,
            rules: None,
            categories: Vec::new(),
            moderators: Vec::new(),
            relays: Vec::new(),
            a_tag: a_tag.clone(),
            naddr: String::new(),
            created_at: 0,
            event: comm_event,
        };

        let top_event = build_community_post_builder(&community, "hello community")
            .unwrap()
            .finalize(&author)
            .unwrap();
        assert!(top_event.tags.iter().any(|t| t.kind() == "A" && t.content() == Some(a_tag.as_str())));
        assert!(top_event.tags.iter().any(|t| t.kind() == "a" && t.content() == Some(a_tag.as_str())));
        assert!(top_event.tags.iter().any(|t| t.kind() == "K" && t.content() == Some("34550")));
        assert!(top_event.tags.iter().any(|t| t.kind() == "k" && t.content() == Some("34550")));
        assert!(top_event.tags.iter().any(|t| t.kind() == "P"));
        assert!(top_event.tags.iter().any(|t| t.kind() == "p"));
        assert!(top_event.tags.iter().any(|t| t.kind() == "E" && t.content() == Some(community.id.as_str())));
        assert!(top_event.tags.iter().any(|t| t.kind() == "e" && t.content() == Some(community.id.as_str())));

        let parsed_top = parse_community_post(&top_event, &a_tag).expect("top-level post parses");
        assert!(parsed_top.is_top_level);
        assert!(parsed_top.parent_id.is_none());

        let top_with_e = EventBuilder::new(Kind::Comment, "external client post")
            .tags(vec![
                Tag::custom("A", vec![a_tag.clone()]),
                Tag::custom("a", vec![a_tag.clone()]),
                Tag::event(EventId::from_byte_array([0x11; 32])),
            ])
            .finalize(&author)
            .unwrap();
        let parsed_ext = parse_community_post(&top_with_e, &a_tag).expect("external post parses");
        assert!(parsed_ext.is_top_level);
        assert!(parsed_ext.parent_id.is_none());

        let legacy_kind1 = EventBuilder::new(Kind::TextNote, "legacy kind 1 post")
            .tag(Tag::custom("a", vec![a_tag.clone()]))
            .finalize(&author)
            .unwrap();
        let parsed_legacy = parse_community_post(&legacy_kind1, &a_tag).expect("legacy kind-1 parses");
        assert_eq!(parsed_legacy.kind, 1);
        assert!(parsed_legacy.is_top_level);
        let reply_to_legacy = build_community_reply_builder(&community, &parsed_legacy, "reply")
            .unwrap()
            .finalize(&replier)
            .unwrap();
        assert!(reply_to_legacy.tags.iter().any(|t| t.kind() == "k" && t.content() == Some("1")));
        assert!(reply_to_legacy.tags.iter().any(|t| t.kind() == "A" && t.content() == Some(a_tag.as_str())));
    }
}
