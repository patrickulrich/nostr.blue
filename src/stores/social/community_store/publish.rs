use super::*;

pub async fn create_community(
    identifier: &str,
    name: &str,
    description: Option<&str>,
    image: Option<&str>,
    rules: Option<&str>,
    moderators: Vec<String>,
) -> std::result::Result<String, String> {
    let mut tags: Vec<Tag> = vec![
        Tag::identifier(identifier),
        Tag::custom("name", vec![name]),
    ];
    if let Some(desc) = description {
        tags.push(Tag::custom("description",
            vec![desc],
        ));
    }
    if let Some(img) = image {
        tags.push(Tag::custom("image", vec![img]));
    }
    if let Some(r) = rules {
        tags.push(Tag::custom("rules", vec![r]));
    }
    for mod_pubkey in moderators {
        tags.push(Tag::custom(
            "p",
            vec![mod_pubkey, "".to_string(), "moderator".to_string()],
        ));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_COMMUNITY_DEFINITION), "").tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Community,
    )
    .await
    .map_err(|e| format!("Failed to sign community: {}", e))?;
    let event_id = event.id.to_hex();
    log::info!("Community created: {}", event_id);
    Ok(event_id)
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
    let root_target = CommentTarget::coordinate(Cow::Owned(coord.clone()), None);
    let parent_target = CommentTarget::coordinate(Cow::Owned(coord), None);
    Ok(CommentBuilder::new(content, parent_target)
        .root(root_target)
        .into_event_builder())
}

pub async fn post_to_community(
    community: &Community,
    content: &str,
) -> std::result::Result<String, String> {
    let builder = build_community_post_builder(community, content)?;
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Community,
    )
    .await
    .map_err(|e| format!("Failed to sign post: {}", e))?;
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
    let root_target = CommentTarget::coordinate(Cow::Owned(community_coord), None);
    let parent_target = CommentTarget::event(
        parent_id,
        Kind::from_u16(parent_post.kind),
        Some(parent_pubkey),
        None,
    );
    Ok(CommentBuilder::new(content, parent_target)
        .root(root_target)
        .into_event_builder())
}

pub async fn reply_to_post(
    community: &Community,
    parent_post: &CommunityPost,
    content: &str,
) -> std::result::Result<String, String> {
    let builder = build_community_reply_builder(community, parent_post, content)?;
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Community,
    )
    .await
    .map_err(|e| format!("Failed to sign reply: {}", e))?;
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
    let tags: Vec<Tag> = vec![
        Tag::coordinate(coord, None),
        Tag::event(EventId::from_hex(&post.id).map_err(|e| e.to_string())?),
        Tag::public_key(PublicKey::from_hex(&post.pubkey).map_err(|e| e.to_string())?),
        Tag::custom("k", vec![post.kind.to_string()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_APPROVAL), &post_json).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Community,
    )
    .await
    .map_err(|e| format!("Failed to sign approval: {}", e))?;
    let event_id = event.id.to_hex();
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
    let tags: Vec<Tag> = vec![
        Tag::coordinate(coord, None),
        Tag::event(EventId::from_hex(&post.id).map_err(|e| e.to_string())?),
        Tag::public_key(PublicKey::from_hex(&post.pubkey).map_err(|e| e.to_string())?),
        Tag::custom("k", vec![post.kind.to_string()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_REMOVAL), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Community,
    )
    .await
    .map_err(|e| format!("Failed to sign removal: {}", e))?;
    let event_id = event.id.to_hex();
    log::info!("Post removed: {}", event_id);
    Ok(event_id)
}

pub async fn update_approved_members(
    community: &Community,
    members: Vec<String>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if community.pubkey != current_pubkey {
        return Err("Only the community owner can update approved members".to_string());
    }
    let mut tags: Vec<Tag> = vec![
        Tag::identifier(&community.d_tag),
        Tag::custom("a", vec![community.a_tag.clone()]),
    ];
    for member in &members {
        if let Ok(pk) = PublicKey::from_hex(member) {
            tags.push(Tag::public_key(pk));
        }
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_APPROVED_MEMBERS), "").tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Community,
    )
    .await
    .map_err(|e| format!("Failed to sign approved members: {}", e))?;
    let event_id = event.id.to_hex();
    if dioxus_core::Runtime::try_current().is_some() {
        APPROVED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), members.into_iter().collect());
    }
    log::info!("Updated approved members: {}", event_id);
    Ok(event_id)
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
    let content = reason.unwrap_or("");
    let tags: Vec<Tag> = vec![
        Tag::coordinate(coord, None),
        Tag::public_key(PublicKey::from_hex(&community.pubkey).map_err(|e| e.to_string())?),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_JOIN_REQUEST), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Community,
    )
    .await
    .map_err(|e| format!("Failed to sign join request: {}", e))?;
    let event_id = event.id.to_hex();
    let request = JoinRequest {
        id: event_id.clone(),
        community_a_tag: community.a_tag.clone(),
        user_pubkey: current_pubkey,
        reason: reason.map(|s| s.to_string()),
        created_at: crate::platform::timestamp::now_secs(),
        event: None,
    };
    if dioxus_core::Runtime::try_current().is_some() {
        USER_PENDING_REQUESTS
            .resolve()
            .insert_entry(community.a_tag.clone(), request);
    }
    log::info!("Join request submitted: {}", event_id);
    Ok(event_id)
}

/// Newest members-list event of `kind` (34551 approved / 34553 declined) the
/// community owner has published, straight from the relays — the only
/// authoritative base for editing that list.
///
/// `Ok(Some(event))`: the current list. `Ok(None)`: no relay holds a list.
/// `Err`: the relays could not be queried (callers must NOT fall back to the
/// in-memory cache in that case — a cold cache would publish a truncated
/// list and overwrite the owner's remote one).
pub async fn fetch_newest_members_list(
    community: &Community,
    kind: u16,
) -> std::result::Result<Option<NostrEvent>, String> {
    let owner = PublicKey::from_hex(&community.pubkey)
        .map_err(|e| format!("Invalid community pubkey: {}", e))?;
    let filter = Filter::new()
        .author(owner)
        .kind(Kind::Custom(kind))
        .identifier(community.d_tag.as_str());
    let events = crate::stores::nostr_client::fetch(
        filter,
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(newest_members_list_event(events, owner))
}

/// The member list to publish: the relay-returned list when there is one,
/// otherwise the in-memory cache (reached only when the relays hold no list
/// at all, e.g. a community that has never published one).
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
        list.push(pubkey.to_string());
    }
}

pub async fn approve_join_request(
    community: &Community,
    request: &JoinRequest,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !can_moderate(&current_pubkey, community) {
        return Err("You are not a moderator of this community".to_string());
    }
    // Fail closed: the published list replaces the owner's remote one, so it
    // must be based on what the relays hold — never on a possibly cold cache.
    let fetched = match fetch_newest_members_list(community, KIND_APPROVED_MEMBERS).await {
        Ok(fetched) => fetched,
        Err(e) => {
            log::warn!(
                "approve_join_request: not publishing, could not load the approved members list for {}: {}",
                community.a_tag,
                e
            );
            return Err(
                "Could not load the current approved members list — check your connection and try again"
                    .to_string(),
            );
        }
    };
    let cached = if dioxus_core::Runtime::try_current().is_some() {
        APPROVED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut members = member_list_base(fetched.as_ref(), cached.as_ref());
    add_member(&mut members, &request.user_pubkey);
    let result = update_approved_members(community, members).await?;
    if let Some(requests) = PENDING_JOIN_REQUESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(&community.a_tag)
    {
        requests.retain(|r| r.id != request.id);
    }
    log::info!(
        "Approved join request {} for user {}",
        request.id,
        request.user_pubkey
    );
    Ok(result)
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
    // Fail closed, exactly as in `approve_join_request`.
    let fetched = match fetch_newest_members_list(community, KIND_DECLINED_MEMBERS).await {
        Ok(fetched) => fetched,
        Err(e) => {
            log::warn!(
                "decline_join_request: not publishing, could not load the declined members list for {}: {}",
                community.a_tag,
                e
            );
            return Err(
                "Could not load the current declined members list — check your connection and try again"
                    .to_string(),
            );
        }
    };
    let cached = if dioxus_core::Runtime::try_current().is_some() {
        DECLINED_MEMBERS_CACHE.resolve().peek_entry(&community.a_tag)
    } else {
        None
    };
    let mut declined = member_list_base(fetched.as_ref(), cached.as_ref());
    add_member(&mut declined, user_pubkey);
    let mut tags: Vec<Tag> = vec![
        Tag::identifier(&community.d_tag),
        Tag::custom("a", vec![community.a_tag.clone()]),
    ];
    for pubkey in &declined {
        if let Ok(pk) = PublicKey::from_hex(pubkey) {
            tags.push(Tag::public_key(pk));
        }
    }
    let content = reason.unwrap_or("");
    let builder = EventBuilder::new(Kind::Custom(KIND_DECLINED_MEMBERS), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Community,
    )
    .await
    .map_err(|e| format!("Failed to sign declined members: {}", e))?;
    let event_id = event.id.to_hex();
    if dioxus_core::Runtime::try_current().is_some() {
        DECLINED_MEMBERS_CACHE
            .resolve()
            .insert_entry(community.a_tag.clone(), declined.into_iter().collect());
    }
    if let Some(requests) = PENDING_JOIN_REQUESTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(&community.a_tag)
    {
        requests.retain(|r| r.user_pubkey != user_pubkey);
    }
    log::info!("Declined join request for user {}", user_pubkey);
    Ok(event_id)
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
        // A stale (or poisoned) cache entry never overrides what the relays hold.
        let cached: HashSet<String> = [alice_hex.clone(), mallory.public_key().to_hex()]
            .into_iter()
            .collect();
        let mut base = member_list_base(Some(&remote), Some(&cached));
        base.sort();
        let mut expected = vec![alice_hex.clone(), bob_hex.clone()];
        expected.sort();
        assert_eq!(base, expected);
        // No relay list: the cache is the base, and an absent cache means empty.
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
            banner: None,
            rules: None,
            moderators: Vec::new(),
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
        assert!(!top_event.tags.iter().any(|t| t.kind() == "e"));

        let parsed_top = parse_community_post(&top_event, &a_tag).expect("top-level post parses");
        assert!(parsed_top.is_top_level);
        assert!(parsed_top.parent_id.is_none());

        // Top-level post from another client that also includes a lowercase `e` pointing to the
        // community definition must still keep parent_id = None when A == a.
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

        // Legacy kind-1 post with only lowercase `a` tag still parses and replies carry k="1".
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
