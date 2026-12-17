use super::*;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{
    publish_verified_replaceable, wait_for_delivery, ListMutation,
};

pub async fn send_group_reaction(
    relay_url: &str,
    group_id: &str,
    target_event_id: &str,
    target_author: &str,
    content: &str,
) -> std::result::Result<String, String> {
    use nostr::event::IntoEventBuilder;
    use nostr::nips::nip25::{ReactionBuilder, ReactionTarget};
    let target_event_id = nostr::event::EventId::from_hex(target_event_id)
        .map_err(|e| format!("Invalid event ID: {}", e))?;
    let target_pubkey = nostr::key::PublicKey::parse(target_author)
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let target = ReactionTarget {
        event_id: target_event_id,
        public_key: target_pubkey,
        coordinate: None,
        kind: None,
        relay_hint: None,
    };
    let builder = ReactionBuilder::new(target, content).into_event_builder()
        .tag(Tag::custom("h",
            vec![group_id.to_string()],
        ));
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign reaction: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    Ok(event_id)
}

/// Build tags for a NIP-29 kind-9 group chat message.
///
/// Per NIP-29, recent event ID prefixes go into a single
/// `["previous", id1, id2, ...]` tag rather than separate tags.
pub(crate) fn build_group_message_tags(
    group_id: &str,
    reply_to: Option<&str>,
    previous_refs: &[String],
) -> Vec<Tag> {
    let mut tags: Vec<Tag> = vec![Tag::custom("h", vec![group_id.to_string()])];
    if let Some(reply) = reply_to {
        tags.push(Tag::custom("q", vec![reply.to_string()]));
    }
    if !previous_refs.is_empty() {
        tags.push(Tag::custom("previous", previous_refs.to_vec()));
    }
    tags
}

pub async fn send_group_message(
    relay_url: &str,
    group_id: &str,
    content: &str,
    reply_to: Option<&str>,
) -> std::result::Result<String, String> {
    let previous_refs = super::get_previous_refs(relay_url, group_id, 5);
    let tags = build_group_message_tags(group_id, reply_to, &previous_refs);
    let builder = EventBuilder::new(Kind::Custom(KIND_CHAT_MESSAGE), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign message: {}", e))?;
    let event_id = event.id.to_hex();
    super::track_previous_event(relay_url, group_id, &event_id);
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Group message sent: {}", event_id);
    Ok(event_id)
}

pub async fn join_group(
    relay_url: &str,
    group_id: &str,
    reason: Option<&str>,
    invite_code: Option<&str>,
) -> std::result::Result<String, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let mut tags: Vec<Tag> = vec![Tag::custom("h",
        vec![group_id.to_string()],
    )];
    if let Some(code) = invite_code {
        tags.push(Tag::custom("code",
            vec![code.to_string()],
        ));
    }
    let content = reason.unwrap_or("");
    let builder = EventBuilder::new(Kind::Custom(KIND_JOIN_REQUEST), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign join request: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    cache_membership(relay_url, group_id, GroupMembershipStatus::Pending);
    log::info!("Join request sent for group {}", group_id);
    Ok(event_id)
}

pub async fn leave_group(
    relay_url: &str,
    group_id: &str,
    reason: Option<&str>,
) -> std::result::Result<String, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let tags: Vec<Tag> = vec![Tag::custom("h",
        vec![group_id.to_string()],
    )];
    let content = reason.unwrap_or("");
    let builder = EventBuilder::new(Kind::Custom(KIND_LEAVE_REQUEST), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign leave request: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    {
        let mut members = GROUP_MEMBERS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(member_set) = members.get_mut(&group_id_from_parts(relay_url, group_id)) {
            let pk = crate::stores::auth_store::get_pubkey().unwrap_or_default();
            member_set.remove(&pk);
        }
    }
    cache_membership(relay_url, group_id, GroupMembershipStatus::NotInGroup);
    log::info!("Leave request sent for group {}", group_id);
    Ok(event_id)
}

pub async fn add_user_to_group(
    relay_url: &str,
    group_id: &str,
    pubkey: &str,
    roles: Vec<String>,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let mut tag_content = vec![pubkey.to_string()];
    tag_content.extend(roles);
    let tags: Vec<Tag> = vec![
        Tag::custom("h",
            vec![group_id.to_string()],
        ),
        Tag::custom("p", tag_content),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_PUT_USER), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign add user: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Added user {} to group {}", truncate_pubkey(pubkey), group_id);
    Ok(event_id)
}

pub async fn remove_user_from_group(
    relay_url: &str,
    group_id: &str,
    pubkey: &str,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let tags: Vec<Tag> = vec![
        Tag::custom("h",
            vec![group_id.to_string()],
        ),
        Tag::custom("p", vec![pubkey.to_string()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_REMOVE_USER), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign remove user: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!(
        "Removed user {} from group {}",
        truncate_pubkey(pubkey),
        group_id
    );
    Ok(event_id)
}

pub async fn edit_group_metadata(
    relay_url: &str,
    group_id: &str,
    name: Option<&str>,
    about: Option<&str>,
    picture: Option<&str>,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let mut tags: Vec<Tag> = vec![Tag::custom("h",
        vec![group_id.to_string()],
    )];
    if let Some(n) = name {
        tags.push(Tag::custom("name",
            vec![n.to_string()],
        ));
    }
    if let Some(a) = about {
        tags.push(Tag::custom("about",
            vec![a.to_string()],
        ));
    }
    if let Some(p) = picture {
        tags.push(Tag::custom("picture",
            vec![p.to_string()],
        ));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_EDIT_METADATA), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign metadata edit: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    if let Some(mut cached) = get_cached_group(relay_url, group_id) {
        if let Some(n) = name {
            cached.name = Some(n.to_string());
        }
        if let Some(a) = about {
            cached.about = Some(a.to_string());
        }
        if let Some(p) = picture {
            cached.picture = Some(p.to_string());
        }
        cache_group(&cached);
    }
    log::info!("Edited metadata for group {}", group_id);
    Ok(event_id)
}

pub async fn delete_group_event(
    relay_url: &str,
    event_id: &str,
    group_id: &str,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let tags: Vec<Tag> = vec![
        Tag::custom("h",
            vec![group_id.to_string()],
        ),
        Tag::custom("e",
            vec![event_id.to_string()],
        ),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_DELETE_EVENT), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign event deletion: {}", e))?;
    let queue_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Deleted event {} in group {}", event_id, group_id);
    Ok(queue_id)
}

pub async fn add_permission(
    relay_url: &str,
    group_id: &str,
    pubkey: &str,
    permission: &str,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let tags: Vec<Tag> = vec![
        Tag::custom("h",
            vec![group_id.to_string()],
        ),
        Tag::custom("p", vec![pubkey.to_string(), permission.to_string()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_ADD_PERMISSION), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign add permission: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Added permission {} for {} in {}", permission, pubkey, group_id);
    Ok(event_id)
}

pub async fn remove_permission(
    relay_url: &str,
    group_id: &str,
    pubkey: &str,
    permission: &str,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let tags: Vec<Tag> = vec![
        Tag::custom("h",
            vec![group_id.to_string()],
        ),
        Tag::custom("p", vec![pubkey.to_string(), permission.to_string()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_REMOVE_PERMISSION), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign remove permission: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Removed permission {} from {} in {}", permission, pubkey, group_id);
    Ok(event_id)
}

/// Build a NIP-29 `edit-metadata` (kind 9002) event carrying explicit status
/// flags (`private`/`public`, `closed`/`open`, `restricted`/`unrestricted`,
/// `hidden`/`visible`) so toggling a flag back off is explicitly communicated.
pub(crate) fn build_edit_group_status_builder(
    group_id: &str,
    is_private: bool,
    is_closed: bool,
    is_restricted: bool,
    is_hidden: bool,
) -> EventBuilder {
    let empty: Vec<String> = Vec::new();
    let tags: Vec<Tag> = vec![
        Tag::custom("h", vec![group_id.to_string()]),
        Tag::custom(if is_private { "private" } else { "public" }, empty.clone()),
        Tag::custom(if is_closed { "closed" } else { "open" }, empty.clone()),
        Tag::custom(
            if is_restricted {
                "restricted"
            } else {
                "unrestricted"
            },
            empty.clone(),
        ),
        Tag::custom(if is_hidden { "hidden" } else { "visible" }, empty),
    ];
    EventBuilder::new(Kind::Custom(KIND_EDIT_METADATA), "").tags(tags)
}

pub async fn edit_group_status(
    relay_url: &str,
    group_id: &str,
    is_private: bool,
    is_closed: bool,
    is_restricted: bool,
    is_hidden: bool,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let builder = build_edit_group_status_builder(
        group_id,
        is_private,
        is_closed,
        is_restricted,
        is_hidden,
    );
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign status edit: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Edited status for group {}", group_id);
    Ok(event_id)
}

pub async fn delete_group(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let tags: Vec<Tag> = vec![Tag::custom("h",
        vec![group_id.to_string()],
    )];
    let builder = EventBuilder::new(Kind::Custom(KIND_DELETE_GROUP), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign delete group: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Deleted group {}", group_id);
    Ok(event_id)
}

/// Build a NIP-29 `create-group` (kind 9007) event with the mandatory `h`
/// group ID tag and optional `name` tag.
pub(crate) fn build_create_group_builder(
    group_id: &str,
    name: Option<&str>,
) -> EventBuilder {
    let mut tags = vec![Tag::custom("h", vec![group_id.to_string()])];
    if let Some(group_name) = name.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("name", vec![group_name.to_string()]));
    }
    EventBuilder::new(Kind::Custom(KIND_CREATE_GROUP), "").tags(tags)
}

pub async fn create_group(
    relay_url: &str,
) -> std::result::Result<String, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    // NIP-29 requires an `h` tag identifying the group to create.
    let group_id = Keys::generate().public_key().to_hex()[..16].to_string();
    let builder = build_create_group_builder(&group_id, None);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign create group: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Group creation request sent to {} (h={})", relay_url, group_id);
    Ok(event_id)
}

pub async fn create_invite(
    relay_url: &str,
    group_id: &str,
    code: &str,
) -> std::result::Result<String, String> {
    let current_pubkey =
        crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !is_group_admin(relay_url, group_id, &current_pubkey) {
        return Err("You are not an admin of this group".to_string());
    }
    let tags: Vec<Tag> = vec![
        Tag::custom("h",
            vec![group_id.to_string()],
        ),
        Tag::custom("code",
            vec![code.to_string()],
        ),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_CREATE_INVITE), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign invite: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        vec![relay_url.to_string()],
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Created invite for group {}", group_id);
    Ok(event_id)
}

/// The `group` tag that lists `group_id` on `relay_url` in the user's
/// groups list (NIP-51 kind 10009).
fn group_tag(group_id: &str, relay_url: &str) -> Tag {
    Tag::custom("group", [group_id.to_string(), relay_url.to_string()])
}

/// Whether `tag` lists `group_id` on `relay_url`, whatever else it carries
/// (the list allows a trailing group name).
fn lists_group(relay_url: &str, group_id: &str, tag: &Tag) -> bool {
    let slice = tag.as_slice();
    tag.kind() == "group"
        && slice.get(1).map(String::as_str) == Some(group_id)
        && slice.get(2).map(String::as_str) == Some(relay_url)
}

/// Serialize groups-list publishes. The helper's own lock covers signing
/// and enqueueing only; delivery is asynchronous, and the publish queue
/// keeps only the newest queued version of a replaceable event — two
/// changes in flight at once would drop the first.
static GROUPS_LIST_PUBLISH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Publish a change to the user's groups list on its newest verified
/// version and wait for it to be delivered. Returns the id of the event
/// that reaches the relays; nothing is published when the base could not
/// be verified.
async fn publish_groups_list(mutation: ListMutation) -> std::result::Result<String, String> {
    let _serialized = GROUPS_LIST_PUBLISH_LOCK.lock().await;
    let published = publish_verified_replaceable(
        Kind::Custom(KIND_USER_GROUPS_LIST),
        None,
        mutation,
        QueueEventType::Group,
    )
    .await
    .map_err(|e| e.to_string())?;
    wait_for_delivery(published.event_id, "groups list").await?;
    Ok(published.event_id.to_hex())
}


pub async fn add_group_to_user_list(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<String, String> {
    // A tag already listing the group is left as it is (name included).
    publish_groups_list(ListMutation::add(group_tag(group_id, relay_url))).await
}

pub async fn remove_group_from_user_list(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<String, String> {
    let (relay_url, group_id) = (relay_url.to_string(), group_id.to_string());
    let mutation =
        ListMutation::remove_where(move |tag| lists_group(&relay_url, &group_id, tag));
    publish_groups_list(mutation).await
}

pub async fn edit_group_message(
    relay_url: &str,
    group_id: &str,
    original_event_id: &str,
    new_content: &str,
) -> std::result::Result<String, String> {
    delete_group_event(relay_url, original_event_id, group_id).await?;
    send_group_message(relay_url, group_id, new_content, None).await
}



#[cfg(test)]
mod user_groups_list_tests {
    use super::*;

    const RELAY: &str = "wss://groups.example";

    fn tag(parts: &[&str]) -> Tag {
        Tag::parse(parts.iter().copied()).unwrap()
    }

    #[test]
    fn a_group_tag_is_the_group_id_then_the_relay() {
        assert_eq!(
            group_tag("chess", RELAY).to_vec(),
            vec!["group", "chess", RELAY]
        );
    }

    #[test]
    fn a_group_is_listed_by_id_and_relay_whatever_else_the_tag_carries() {
        assert!(lists_group(RELAY, "chess", &tag(&["group", "chess", RELAY])));
        assert!(lists_group(RELAY, "chess", &tag(&["group", "chess", RELAY, "Chess club"])));
        // Another relay, another group, or not a `group` tag at all.
        assert!(!lists_group(RELAY, "chess", &tag(&["group", "chess", "wss://other.example"])));
        assert!(!lists_group(RELAY, "chess", &tag(&["group", "other", RELAY])));
        assert!(!lists_group(RELAY, "chess", &tag(&["r", RELAY])));
        assert!(!lists_group(RELAY, "chess", &tag(&["group", "chess"])));
    }

    #[test]
    fn nip29_previous_tag_is_single_tag_with_multiple_refs() {
        let refs = vec!["aaaaaaaa".to_string(), "bbbbbbbb".to_string()];
        let tags = build_group_message_tags("my-group", Some("deadbeef"), &refs);
        let prev_tags: Vec<_> = tags.iter().filter(|t| t.kind() == "previous").collect();
        assert_eq!(prev_tags.len(), 1);
        assert_eq!(prev_tags[0].as_slice(), &["previous", "aaaaaaaa", "bbbbbbbb"]);
    }

    #[test]
    fn nip29_edit_status_uses_kind_9002_with_explicit_inverse_flags() {
        let keys = Keys::generate();
        let ev = build_edit_group_status_builder("my-group", false, true, false, true)
            .finalize(&keys)
            .unwrap();
        assert_eq!(ev.kind.as_u16(), KIND_EDIT_METADATA);
        let tag_names: Vec<&str> = ev.tags.iter().map(|t| t.kind()).collect();
        assert!(tag_names.contains(&"h"));
        assert!(tag_names.contains(&"public"));
        assert!(tag_names.contains(&"closed"));
        assert!(tag_names.contains(&"unrestricted"));
        assert!(tag_names.contains(&"hidden"));
        assert!(!tag_names.contains(&"private"));
        assert!(!tag_names.contains(&"open"));
    }

    #[test]
    fn nip29_create_group_includes_required_h_tag() {
        let keys = Keys::generate();
        let ev = build_create_group_builder("group123", Some("Rust Chat"))
            .finalize(&keys)
            .unwrap();
        assert_eq!(ev.kind.as_u16(), KIND_CREATE_GROUP);
        assert_eq!(
            ev.tags.iter().find(|t| t.kind() == "h").and_then(|t| t.content()),
            Some("group123")
        );
        assert_eq!(
            ev.tags.iter().find(|t| t.kind() == "name").and_then(|t| t.content()),
            Some("Rust Chat")
        );
    }
}
