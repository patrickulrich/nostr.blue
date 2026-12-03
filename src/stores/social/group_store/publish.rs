use super::*;
use crate::stores::publish_queue::types::{
    PublishQueueStoreStoreExt, QueueEventStatus, QueueEventType,
};
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation};
use dioxus::signals::ReadableExt;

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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
    Ok(event_id)
}

pub async fn send_group_message(
    relay_url: &str,
    group_id: &str,
    content: &str,
    reply_to: Option<&str>,
) -> std::result::Result<String, String> {
    let mut tags: Vec<Tag> = vec![Tag::custom("h",
        vec![group_id.to_string()],
    )];
    if let Some(reply) = reply_to {
        tags.push(Tag::custom("q",
            vec![reply.to_string()],
        ));
    }
    let previous_refs = super::get_previous_refs(relay_url, group_id, 5);
    for prev in &previous_refs {
        tags.push(Tag::custom("previous",
            vec![prev.clone()],
        ));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_CHAT_MESSAGE), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign message: {}", e))?;
    let event_id = event.id.to_hex();
    super::track_previous_event(relay_url, group_id, &event_id);
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
    {
        let mut members = GROUP_MEMBERS_CACHE.write();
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
    log::info!("Removed permission {} from {} in {}", permission, pubkey, group_id);
    Ok(event_id)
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
    let mut tags: Vec<Tag> = vec![Tag::custom("h",
        vec![group_id.to_string()],
    )];
    if is_private {
        tags.push(Tag::custom("private", vec![String::new()]));
    }
    if is_closed {
        tags.push(Tag::custom("closed", vec![String::new()]));
    }
    if is_restricted {
        tags.push(Tag::custom("restricted",
            vec![String::new()],
        ));
    }
    if is_hidden {
        tags.push(Tag::custom("hidden", vec![String::new()]));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_EDIT_GROUP_STATUS), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign status edit: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
    log::info!("Deleted group {}", group_id);
    Ok(event_id)
}

pub async fn create_group(
    relay_url: &str,
) -> std::result::Result<String, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let builder = EventBuilder::new(Kind::Custom(KIND_CREATE_GROUP), "");
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign create group: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
    log::info!("Group creation request sent to {}", relay_url);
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
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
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

/// How long to wait for the publish queue to deliver an event before the
/// next change is published anyway.
const DELIVERY_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
const DELIVERY_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Wait, bounded, for the publish queue to deliver (or give up on) the
/// event a verified publish returned, so the next change resolves its base
/// with this one already in the database: the queue saves an event right
/// before broadcasting it.
async fn wait_for_delivery(event_id: nostr::event::EventId) {
    let event_id = event_id.to_hex();
    let mut waited = std::time::Duration::ZERO;
    while crate::stores::publish_queue::PUBLISH_QUEUE
        .peek()
        .events()
        .peek()
        .iter()
        .any(|queued| {
            queued.event_id == event_id
                && matches!(
                    queued.status,
                    QueueEventStatus::Pending | QueueEventStatus::Publishing
                )
        })
    {
        if waited >= DELIVERY_WAIT {
            log::warn!(
                "Groups list event {event_id} is still queued after {waited:?}; continuing"
            );
            return;
        }
        crate::platform::timer::sleep(DELIVERY_POLL).await;
        waited += DELIVERY_POLL;
    }
}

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
    wait_for_delivery(published.event_id).await;
    Ok(published.event_id.to_hex())
}

/// Set the user's groups list to exactly `groups`, as a delta on the
/// newest version of kind 10009: every `group` tag not in `groups` is
/// removed, every missing one appended, and every other tag — the `r` relays
/// in use, a name on a kept group, client tags — carried over. A kept group
/// whose stored tag carries a name also gets the bare tag beside it; the
/// reader collapses the two.
#[allow(dead_code)]
pub async fn update_user_groups_list(
    groups: &[(String, String)],
) -> std::result::Result<String, String> {
    let keep: Vec<(String, String)> = groups.to_vec();
    let tags: Vec<Tag> = groups
        .iter()
        .map(|(relay_url, group_id)| group_tag(group_id, relay_url))
        .collect();
    let mutation = ListMutation::add_all(tags).and_remove_where(move |tag| {
        tag.kind() == "group"
            && !keep
                .iter()
                .any(|(relay_url, group_id)| lists_group(relay_url, group_id, tag))
    });
    publish_groups_list(mutation).await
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

#[allow(dead_code)]
pub async fn send_group_note(
    relay_url: &str,
    group_id: &str,
    content: &str,
) -> std::result::Result<String, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let mut tags: Vec<Tag> = vec![Tag::custom("h",
        vec![group_id.to_string()],
    )];
    let previous_refs = super::get_previous_refs(relay_url, group_id, 3);
    for prev in &previous_refs {
        tags.push(Tag::custom("previous",
            vec![prev.clone()],
        ));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_GROUP_NOTE), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign note: {}", e))?;
    let event_id = event.id.to_hex();
    super::track_previous_event(relay_url, group_id, &event_id);
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
    Ok(event_id)
}

#[allow(dead_code)]
pub async fn send_group_note_reply(
    relay_url: &str,
    group_id: &str,
    content: &str,
    root_event_id: &str,
    reply_to_event_id: &str,
    reply_to_pubkey: &str,
) -> std::result::Result<String, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let root_id = nostr::event::EventId::from_hex(root_event_id)
        .map_err(|e| format!("Invalid root event ID: {}", e))?;
    let reply_id = nostr::event::EventId::from_hex(reply_to_event_id)
        .map_err(|e| format!("Invalid reply event ID: {}", e))?;
    let reply_pk = nostr::key::PublicKey::parse(reply_to_pubkey)
        .map_err(|e| format!("Invalid reply pubkey: {}", e))?;
    let relay_url_parsed = RelayUrl::parse(relay_url).ok();
    let mut tags: Vec<Tag> = vec![Tag::custom("h",
        vec![group_id.to_string()],
    )];
    tags.push(Tag::from(nostr::nips::nip10::Nip10Tag::Event {
        id: root_id,
        relay_hint: relay_url_parsed.clone(),
        marker: Some(nostr::nips::nip10::Marker::Root),
        public_key: None,
    }));
    tags.push(Tag::from(nostr::nips::nip10::Nip10Tag::Event {
        id: reply_id,
        relay_hint: relay_url_parsed,
        marker: Some(nostr::nips::nip10::Marker::Reply),
        public_key: Some(reply_pk),
    }));
    let previous_refs = super::get_previous_refs(relay_url, group_id, 3);
    for prev in &previous_refs {
        tags.push(Tag::custom("previous",
            vec![prev.clone()],
        ));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_GROUP_NOTE_REPLY), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign note reply: {}", e))?;
    let event_id = event.id.to_hex();
    super::track_previous_event(relay_url, group_id, &event_id);
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        std::collections::HashMap::new(),
    )
    .await;
    Ok(event_id)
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
}
