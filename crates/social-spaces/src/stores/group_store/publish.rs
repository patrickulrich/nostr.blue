use super::*;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{
    publish_verified_replaceable, wait_for_delivery, ListMutation,
};
use crate::utils::custom_emoji::build_custom_emoji_tags;

/// Outcome of a NIP-29 `kind:9021` join request after awaiting the relay's `OK` reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinOutcome {
    /// Relay accepted the join request (immediate membership or queued for admin review).
    Accepted { event_id: String },
    /// Relay responded `duplicate:` — the user is already a member.
    AlreadyMember,
}

/// Sign and strictly deliver an event to a single NIP-29 relay, awaiting the
/// relay's real `OK` response so rejection messages (`duplicate:`, `restricted:`,
/// `payment-required:`, `invite-required:`) are surfaced instead of swallowed.
async fn sign_and_send_strict(
    relay_url: &str,
    builder: EventBuilder,
) -> std::result::Result<NostrEvent, String> {
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign event: {e}"))?;
    let mut metadata = HashMap::new();
    metadata.insert(
        crate::stores::publish_queue::STRICT_TARGET.to_string(),
        "1".to_string(),
    );
    crate::stores::publish_queue::enqueue_and_await(
        event.clone(),
        QueueEventType::Group,
        Some(vec![relay_url.to_string()]),
        metadata,
    )
    .await?;
    Ok(event)
}

/// Classify a NIP-29 relay rejection on `kind:9021` join requests.
pub(crate) fn is_duplicate_member_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("duplicate:") || lower.contains("already a member")
}

/// Whether a relay rejected a message due to a missing/invalid `previous` tag.
pub(crate) fn is_previous_tag_error(err: &str) -> bool {
    err.to_ascii_lowercase().contains("previous")
}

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
        .map_err(|e| format!("Invalid event ID: {e}"))?;
    let target_pubkey = nostr::key::PublicKey::parse(target_author)
        .map_err(|e| format!("Invalid pubkey: {e}"))?;
    let target = ReactionTarget {
        event_id: target_event_id,
        public_key: target_pubkey,
        coordinate: None,
        kind: None,
        relay_hint: None,
    };
    let builder = ReactionBuilder::new(target, content)
        .into_event_builder()
        .tag(Tag::custom("h", vec![group_id.to_string()]));
    let ev = sign_and_send_strict(relay_url, builder).await?;
    Ok(ev.id.to_hex())
}

/// Build tags for a NIP-29 kind-9 group chat message.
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

/// Send a `kind:9` chat message to a NIP-29 group.
///
/// Modern relays do not require `previous` tags (and reject stale or self-authored
/// `previous` refs). We omit `previous` by default and retry once with up to 3
/// recent *other-author* refs only if the relay explicitly asks for `previous`.
pub async fn send_group_message(
    relay_url: &str,
    group_id: &str,
    content: &str,
    reply_to: Option<&str>,
) -> std::result::Result<NostrEvent, String> {
    let emoji_tags = build_custom_emoji_tags(content);
    let tags = build_group_message_tags(group_id, reply_to, &[]);
    let builder = EventBuilder::new(Kind::Custom(KIND_CHAT_MESSAGE), content)
        .tags(tags)
        .tags(emoji_tags.clone());

    match sign_and_send_strict(relay_url, builder).await {
        Ok(ev) => Ok(ev),
        Err(err) if is_previous_tag_error(&err) => {
            let prev_refs = super::get_previous_refs(relay_url, group_id, 3);
            if prev_refs.is_empty() {
                return Err(err);
            }
            let retry_tags = build_group_message_tags(group_id, reply_to, &prev_refs);
            let retry_builder = EventBuilder::new(Kind::Custom(KIND_CHAT_MESSAGE), content)
                .tags(retry_tags)
                .tags(emoji_tags);
            sign_and_send_strict(relay_url, retry_builder).await
        }
        Err(err) => Err(err),
    }
}

/// Best-effort NIP-43 relay access handshake (`kind:28934` join / `kind:28935` claim).
/// Ignores unsupported-kind errors cleanly on relays that don't implement NIP-43.
pub async fn request_nip43_relay_access(
    relay_url: &str,
    invite_code: Option<&str>,
) -> std::result::Result<(), String> {
    if crate::stores::auth_store::get_pubkey().is_none() {
        return Ok(());
    }
    let kind = if invite_code.is_some() {
        KIND_NIP43_JOIN
    } else {
        KIND_NIP43_CLAIM
    };
    let mut tags = vec![Tag::custom("-", Vec::<String>::new())];
    if let Some(code) = invite_code.filter(|c| !c.trim().is_empty()) {
        tags.push(Tag::custom("claim", vec![code.trim().to_string()]));
    }
    let builder = EventBuilder::new(Kind::Custom(kind), "").tags(tags);
    let _ = sign_and_send_strict(relay_url, builder).await;
    Ok(())
}

/// Whether caching `GroupMembershipStatus::Pending` is safe without
/// downgrading an existing `Member` or `Admin` status.
pub(crate) fn should_cache_pending_membership(
    current: Option<&GroupMembershipStatus>,
) -> bool {
    matches!(
        current,
        None | Some(GroupMembershipStatus::NotInGroup)
            | Some(GroupMembershipStatus::NotInGroupButKnown)
            | Some(GroupMembershipStatus::Pending)
    )
}

/// Refuse to approve a plain join request (`roles = []`) if `target_pubkey` is
/// already an admin, preventing accidental stripping of existing admin roles.
pub fn ensure_plain_join_preserves_admin_roles(
    admins: &[GroupAdmin],
    target_pubkey: &str,
) -> std::result::Result<(), String> {
    if admins
        .iter()
        .any(|a| a.pubkey.eq_ignore_ascii_case(target_pubkey))
    {
        return Err(
            "User is already a group admin; manage their roles in Admin Settings instead of plain join approval"
                .to_string(),
        );
    }
    Ok(())
}

/// Send a NIP-29 `kind:9021` join request and await the relay's real `OK` response.
/// Treats `duplicate:` as `JoinOutcome::AlreadyMember`.
pub async fn join_group(
    relay_url: &str,
    group_id: &str,
    reason: Option<&str>,
    invite_code: Option<&str>,
) -> std::result::Result<JoinOutcome, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if invite_code.is_some() {
        let _ = request_nip43_relay_access(relay_url, invite_code).await;
    }
    let mut tags: Vec<Tag> = vec![Tag::custom("h", vec![group_id.to_string()])];
    if let Some(code) = invite_code.map(str::trim).filter(|c| !c.is_empty()) {
        tags.push(Tag::custom("code", vec![code.to_string()]));
    }
    let content = reason.unwrap_or("");
    let builder = EventBuilder::new(Kind::Custom(KIND_JOIN_REQUEST), content).tags(tags);
    match sign_and_send_strict(relay_url, builder).await {
        Ok(ev) => {
            let key = group_id_from_parts(relay_url, group_id);
            let can_mark_pending = {
                let cache = GROUP_MEMBERSHIP_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                should_cache_pending_membership(cache.get(&key))
            };
            if can_mark_pending {
                cache_membership(relay_url, group_id, GroupMembershipStatus::Pending);
            }
            Ok(JoinOutcome::Accepted {
                event_id: ev.id.to_hex(),
            })
        }
        Err(err) if is_duplicate_member_error(&err) => {
            let key = group_id_from_parts(relay_url, group_id);
            let is_already_admin = {
                let cache = GROUP_MEMBERSHIP_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                matches!(cache.get(&key), Some(GroupMembershipStatus::Admin { .. }))
            };
            if !is_already_admin {
                cache_membership(relay_url, group_id, GroupMembershipStatus::Member);
            }
            Ok(JoinOutcome::AlreadyMember)
        }
        Err(err) => Err(err),
    }
}

pub async fn leave_group(
    relay_url: &str,
    group_id: &str,
    reason: Option<&str>,
) -> std::result::Result<String, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let tags: Vec<Tag> = vec![Tag::custom("h", vec![group_id.to_string()])];
    let content = reason.unwrap_or("");
    let builder = EventBuilder::new(Kind::Custom(KIND_LEAVE_REQUEST), content).tags(tags);
    let ev = sign_and_send_strict(relay_url, builder).await?;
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
    Ok(ev.id.to_hex())
}

/// Maximum length for a custom NIP-29 group identifier (`d` / `h` tag).
const MAX_CUSTOM_GROUP_ID_LEN: usize = 128;

/// Validate a custom NIP-29 group ID: permits arbitrary non-empty identifiers
/// (including Unicode, `-`, `_`, `.`, `:`) while rejecting empty/overly-long
/// strings, whitespace, control characters, and delimiter/URI characters
/// (`/`, `?`, `#`, `'`).
pub fn validate_custom_group_id(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Group ID cannot be empty".to_string());
    }
    if trimmed.len() > MAX_CUSTOM_GROUP_ID_LEN {
        return Err(format!(
            "Group ID must be at most {MAX_CUSTOM_GROUP_ID_LEN} bytes"
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '?' | '#' | '\''))
    {
        return Err(
            "Group ID cannot contain whitespace, control characters, or '/', '?', '#', '''"
                .to_string(),
        );
    }
    Ok(trimmed.to_string())
}

/// Determine the NIP-29 admin permissions required to execute canonical
/// `kind:9000` (`put-user`) for `target_pubkey_hex` with replacement role list
/// `cleaned_roles`.
///
/// Role assignment, role updates, and demotion/role-stripping all use
/// `kind:9000` (`put-user`) with the full replacement (or empty) role list.
pub(crate) fn required_put_user_permissions(
    admins: &[GroupAdmin],
    target_pubkey_hex: &str,
    cleaned_roles: &[String],
) -> Vec<GroupAdminPermission> {
    let mut required = Vec::new();
    let existing_admin = admins
        .iter()
        .find(|a| a.pubkey.eq_ignore_ascii_case(target_pubkey_hex));

    if let Some(target_admin) = existing_admin {
        let existing_roles: Vec<&str> = if !target_admin.roles.is_empty() {
            target_admin
                .roles
                .iter()
                .map(|r| r.trim())
                .filter(|r| !r.is_empty())
                .collect()
        } else if !target_admin.role.trim().is_empty() {
            vec![target_admin.role.trim()]
        } else {
            Vec::new()
        };

        // Demoting an admin (`cleaned_roles.is_empty()`), stripping any existing
        // role, or replacing a role-less/permission-only admin entry revokes
        // admin privileges and requires `RemovePermission`.
        let loses_existing_role = cleaned_roles.is_empty()
            || existing_roles.is_empty()
            || existing_roles
                .iter()
                .any(|old| !cleaned_roles.iter().any(|new| new.eq_ignore_ascii_case(old)));

        let adds_new_role = cleaned_roles
            .iter()
            .any(|new| !existing_roles.iter().any(|old| old.eq_ignore_ascii_case(new)));

        if loses_existing_role {
            required.push(GroupAdminPermission::RemovePermission);
        }
        if adds_new_role || (!loses_existing_role && !cleaned_roles.is_empty()) {
            required.push(GroupAdminPermission::AddPermission);
        }
    } else if cleaned_roles.is_empty() {
        required.push(GroupAdminPermission::AddUser);
    } else {
        required.push(GroupAdminPermission::AddPermission);
    }

    required
}

pub(crate) fn authorize_put_user(
    admins: &[GroupAdmin],
    actor_pubkey: &str,
    target_pubkey_hex: &str,
    cleaned_roles: &[String],
) -> std::result::Result<(), String> {
    for perm in required_put_user_permissions(admins, target_pubkey_hex, cleaned_roles) {
        if !admin_entry_can(admins, actor_pubkey, perm) {
            return Err(
                "You do not have permission to manage members or roles in this group".to_string(),
            );
        }
    }
    Ok(())
}

pub(crate) fn build_put_user_builder(
    group_id: &str,
    pk_hex: &str,
    cleaned_roles: &[String],
) -> EventBuilder {
    let mut tag_content = vec![pk_hex.to_string()];
    tag_content.extend(cleaned_roles.iter().cloned());
    let tags: Vec<Tag> = vec![
        Tag::custom("h", vec![group_id.to_string()]),
        Tag::custom("p", tag_content),
    ];
    EventBuilder::new(Kind::Custom(KIND_PUT_USER), "").tags(tags)
}

/// Add a user or update/demote their NIP-29 roles via canonical `kind:9000` (`put-user`).
pub async fn add_user_to_group(
    relay_url: &str,
    group_id: &str,
    pubkey: &str,
    roles: Vec<String>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let pk_hex = PublicKey::parse(pubkey.trim())
        .map_err(|e| format!("Invalid user public key: {e}"))?
        .to_hex();
    let cleaned_roles: Vec<String> = roles
        .into_iter()
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .collect();
    let admins = get_cached_admins(relay_url, group_id);
    authorize_put_user(&admins, &current_pubkey, &pk_hex, &cleaned_roles)?;
    let builder = build_put_user_builder(group_id, &pk_hex, &cleaned_roles);
    let ev = sign_and_send_strict(relay_url, builder).await?;
    log::info!(
        "Put user {} in group {}",
        truncate_pubkey(&pk_hex),
        group_id
    );
    Ok(ev.id.to_hex())
}

pub async fn remove_user_from_group(
    relay_url: &str,
    group_id: &str,
    pubkey: &str,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !admin_can(
        relay_url,
        group_id,
        &current_pubkey,
        GroupAdminPermission::RemoveUser,
    ) {
        return Err("You do not have permission to remove users from this group".to_string());
    }
    let pk_hex = PublicKey::parse(pubkey.trim())
        .map_err(|e| format!("Invalid user public key: {e}"))?
        .to_hex();
    let tags: Vec<Tag> = vec![
        Tag::custom("h", vec![group_id.to_string()]),
        Tag::custom("p", vec![pk_hex.clone()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_REMOVE_USER), "").tags(tags);
    let ev = sign_and_send_strict(relay_url, builder).await?;
    log::info!(
        "Removed user {} from group {}",
        truncate_pubkey(&pk_hex),
        group_id
    );
    Ok(ev.id.to_hex())
}

/// Append ordered `child` tags from an existing group onto a `kind:9002` tag
/// list (NIP-29 subgroup relays MUST reject `kind:9002` edits that omit any
/// existing `child` tag).
fn append_preserved_child_tags(tags: &mut Vec<Tag>, child_ids: &[String]) {
    let mut seen: Vec<&str> = Vec::new();
    for raw in child_ids {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !seen.contains(&trimmed) {
            seen.push(trimmed);
            tags.push(Tag::custom("child", vec![trimmed.to_string()]));
        }
    }
}

/// Build a NIP-29 `kind:9002` metadata edit preserving existing `child` tags
/// (and preserving existing `parent` when `parent_id` is `None`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_edit_group_metadata_builder(
    group_id: &str,
    name: Option<&str>,
    about: Option<&str>,
    picture: Option<&str>,
    banner: Option<&str>,
    parent_id: Option<&str>,
    existing: Option<&Group>,
) -> EventBuilder {
    let mut tags: Vec<Tag> = vec![Tag::custom("h", vec![group_id.to_string()])];
    if let Some(n) = name {
        tags.push(Tag::custom("name", vec![n.to_string()]));
    }
    if let Some(a) = about {
        tags.push(Tag::custom("about", vec![a.to_string()]));
    }
    if let Some(p) = picture {
        tags.push(Tag::custom("picture", vec![p.to_string()]));
    }
    if let Some(b) = banner {
        tags.push(Tag::custom("banner", vec![b.to_string()]));
    }
    let effective_parent = match parent_id {
        Some(p) => (!p.trim().is_empty()).then(|| p.trim().to_string()),
        None => existing
            .and_then(|g| g.parent_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
    };
    if let Some(parent) = effective_parent {
        tags.push(Tag::custom("parent", vec![parent]));
    }
    if let Some(g) = existing {
        append_preserved_child_tags(&mut tags, &g.child_ids);
    }
    EventBuilder::new(Kind::Custom(KIND_EDIT_METADATA), "").tags(tags)
}

/// Edit NIP-29 group metadata (`kind:9002`), including optional `banner`,
/// optional subgroup `parent` tag, and preserving existing `child` tags.
#[allow(clippy::too_many_arguments)]
pub async fn edit_group_metadata(
    relay_url: &str,
    group_id: &str,
    name: Option<&str>,
    about: Option<&str>,
    picture: Option<&str>,
    banner: Option<&str>,
    parent_id: Option<&str>,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !admin_can(
        relay_url,
        group_id,
        &current_pubkey,
        GroupAdminPermission::EditMetadata,
    ) {
        return Err("You do not have permission to edit group metadata".to_string());
    }
    let existing = get_cached_group(relay_url, group_id);
    let builder = build_edit_group_metadata_builder(
        group_id,
        name,
        about,
        picture,
        banner,
        parent_id,
        existing.as_ref(),
    );
    let ev = sign_and_send_strict(relay_url, builder).await?;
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
        if let Some(b) = banner {
            cached.banner = Some(b.to_string());
        }
        if let Some(parent) = parent_id {
            cached.parent_id = (!parent.trim().is_empty()).then(|| parent.trim().to_string());
        }
        cache_group(&cached);
    }
    Ok(ev.id.to_hex())
}

/// Admin delete event (`kind:9005`).
pub async fn delete_group_event(
    relay_url: &str,
    event_id: &str,
    group_id: &str,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !admin_can(
        relay_url,
        group_id,
        &current_pubkey,
        GroupAdminPermission::DeleteEvent,
    ) {
        return Err("You do not have permission to delete events in this group".to_string());
    }
    let tags: Vec<Tag> = vec![
        Tag::custom("h", vec![group_id.to_string()]),
        Tag::custom("e", vec![event_id.to_string()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_DELETE_EVENT), "").tags(tags);
    let ev = sign_and_send_strict(relay_url, builder).await?;
    Ok(ev.id.to_hex())
}

/// Delete the current user's own message via standard NIP-09 (`kind:5`) targeted
/// at the group relay (works for non-admin members too).
pub async fn delete_own_group_message(
    relay_url: &str,
    event_id: &str,
    group_id: &str,
) -> std::result::Result<String, String> {
    use nostr::event::IntoEventBuilder;
    use nostr::nips::nip09::EventDeletionRequest;
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let eid = EventId::from_hex(event_id).map_err(|e| format!("Invalid event ID: {e}"))?;
    let builder = EventDeletionRequest::new()
        .id(eid)
        .reason("Deleted group message")
        .into_event_builder()
        .tag(Tag::custom("h", vec![group_id.to_string()]))
        .tag(Tag::custom("k", vec![KIND_CHAT_MESSAGE.to_string()]));
    let ev = sign_and_send_strict(relay_url, builder).await?;
    Ok(ev.id.to_hex())
}

/// Build a NIP-29 `kind:9010` server-backed pin update preserving all existing
/// `e` and `a` pins verbatim.
pub(crate) fn build_pin_event_builder(group_id: &str, pins: &[GroupPin]) -> EventBuilder {
    let mut tags = vec![Tag::custom("h", vec![group_id.to_string()])];
    for pin in pins {
        tags.push(pin.to_tag());
    }
    EventBuilder::new(Kind::Custom(KIND_PIN_EVENT), "").tags(tags)
}

/// Pin or unpin an event on the NIP-29 relay (`kind:9010`), preserving all
/// existing `e` and `a` pins verbatim.
pub async fn toggle_server_pin_message(
    relay_url: &str,
    group_id: &str,
    event_id: &str,
) -> std::result::Result<bool, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !admin_can(
        relay_url,
        group_id,
        &current_pubkey,
        GroupAdminPermission::EditMetadata,
    ) && !admin_can(
        relay_url,
        group_id,
        &current_pubkey,
        GroupAdminPermission::DeleteEvent,
    ) {
        return Err("You do not have permission to pin messages in this group".to_string());
    }
    let mut pins = get_cached_pinned(relay_url, group_id);
    let already = pins
        .iter()
        .any(|p| p.event_id().is_some_and(|id| id.eq_ignore_ascii_case(event_id)));
    if already {
        pins.retain(|p| {
            !p.event_id()
                .is_some_and(|id| id.eq_ignore_ascii_case(event_id))
        });
    } else {
        pins.push(GroupPin::Event {
            id: event_id.to_string(),
            relay_hint: Some(relay_url.to_string()),
        });
    }
    let builder = build_pin_event_builder(group_id, &pins);
    sign_and_send_strict(relay_url, builder).await?;
    cache_pinned(relay_url, group_id, pins);
    Ok(!already)
}

static GROUP_STATUS_PUBLISH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn build_edit_group_status_builder(
    group_id: &str,
    is_private: bool,
    is_closed: bool,
    is_restricted: bool,
    is_hidden: bool,
    existing: Option<&Group>,
) -> EventBuilder {
    let empty: Vec<String> = Vec::new();
    let mut tags: Vec<Tag> = vec![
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
    if let Some(g) = existing {
        if let Some(parent) = g.parent_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            tags.push(Tag::custom("parent", vec![parent.to_string()]));
        }
        append_preserved_child_tags(&mut tags, &g.child_ids);
    }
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
    let _serialized = GROUP_STATUS_PUBLISH_LOCK.lock().await;
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !admin_can(
        relay_url,
        group_id,
        &current_pubkey,
        GroupAdminPermission::EditGroupStatus,
    ) {
        return Err("You do not have permission to edit group status".to_string());
    }
    let existing = get_cached_group(relay_url, group_id);
    let builder = build_edit_group_status_builder(
        group_id,
        is_private,
        is_closed,
        is_restricted,
        is_hidden,
        existing.as_ref(),
    );
    let ev = sign_and_send_strict(relay_url, builder).await?;
    if let Some(mut cached) = get_cached_group(relay_url, group_id) {
        cached.is_private = is_private;
        cached.is_closed = is_closed;
        cached.is_restricted = is_restricted;
        cached.is_hidden = is_hidden;
        cache_group(&cached);
    }
    Ok(ev.id.to_hex())
}

pub async fn delete_group(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !admin_can(
        relay_url,
        group_id,
        &current_pubkey,
        GroupAdminPermission::DeleteGroup,
    ) {
        return Err("You do not have permission to delete this group".to_string());
    }
    let tags: Vec<Tag> = vec![Tag::custom("h", vec![group_id.to_string()])];
    let builder = EventBuilder::new(Kind::Custom(KIND_DELETE_GROUP), "").tags(tags);
    let ev = sign_and_send_strict(relay_url, builder).await?;
    Ok(ev.id.to_hex())
}

pub(crate) fn build_create_group_builder(group_id: &str, name: Option<&str>) -> EventBuilder {
    let mut tags = vec![Tag::custom("h", vec![group_id.to_string()])];
    if let Some(group_name) = name.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("name", vec![group_name.to_string()]));
    }
    EventBuilder::new(Kind::Custom(KIND_CREATE_GROUP), "").tags(tags)
}

/// Full NIP-29 group creation pipeline:
/// `kind:9007` (create) → `kind:9002` (metadata + status + optional parent) →
/// `kind:10009` (`add_group_to_user_list`), returning the new `group_id`.
#[allow(clippy::too_many_arguments)]
pub async fn create_group_full(
    relay_url: &str,
    custom_group_id: Option<&str>,
    name: &str,
    about: Option<&str>,
    picture: Option<&str>,
    banner: Option<&str>,
    is_private: bool,
    is_closed: bool,
    is_restricted: bool,
    is_hidden: bool,
    parent_id: Option<&str>,
) -> std::result::Result<String, String> {
    crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let relay_url_norm = normalize_group_relay_url(relay_url);
    let group_id = match custom_group_id {
        Some(raw) => validate_custom_group_id(raw)?,
        None => Keys::generate().public_key().to_hex()[..16].to_string(),
    };

    // 1. kind:9007 create-group
    let create_builder = build_create_group_builder(&group_id, Some(name));
    sign_and_send_strict(&relay_url_norm, create_builder).await?;

    // 2. kind:9002 edit-metadata + visibility status + optional parent subgroup link
    let empty: Vec<String> = Vec::new();
    let mut meta_tags = vec![
        Tag::custom("h", vec![group_id.clone()]),
        Tag::custom("name", vec![name.trim().to_string()]),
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
    if let Some(a) = about.map(str::trim).filter(|s| !s.is_empty()) {
        meta_tags.push(Tag::custom("about", vec![a.to_string()]));
    }
    if let Some(p) = picture.map(str::trim).filter(|s| !s.is_empty()) {
        meta_tags.push(Tag::custom("picture", vec![p.to_string()]));
    }
    if let Some(b) = banner.map(str::trim).filter(|s| !s.is_empty()) {
        meta_tags.push(Tag::custom("banner", vec![b.to_string()]));
    }
    if let Some(parent) = parent_id.map(str::trim).filter(|s| !s.is_empty()) {
        meta_tags.push(Tag::custom("parent", vec![parent.to_string()]));
    }
    let meta_builder = EventBuilder::new(Kind::Custom(KIND_EDIT_METADATA), "").tags(meta_tags);
    // Best-effort metadata follow-up (some relays apply immediately, others need a brief beat)
    if let Err(e) = sign_and_send_strict(&relay_url_norm, meta_builder).await {
        log::warn!("Group created ({group_id}) but metadata update returned: {e}");
    }

    // 3. Add to user's kind:10009 list
    let _ = add_group_to_user_list(&relay_url_norm, &group_id).await;
    Ok(group_id)
}

pub async fn create_invite(
    relay_url: &str,
    group_id: &str,
    code: &str,
) -> std::result::Result<String, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if !admin_can(
        relay_url,
        group_id,
        &current_pubkey,
        GroupAdminPermission::CreateInvite,
    ) {
        return Err("You do not have permission to create invites for this group".to_string());
    }
    let tags: Vec<Tag> = vec![
        Tag::custom("h", vec![group_id.to_string()]),
        Tag::custom("code", vec![code.to_string()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_CREATE_INVITE), "").tags(tags);
    let ev = sign_and_send_strict(relay_url, builder).await?;
    Ok(ev.id.to_hex())
}

// ─── NIP-7D Threads (`kind:11`) & NIP-22 Replies (`kind:1111`) ──────────────

pub(crate) fn build_group_thread_builder(
    group_id: &str,
    title: &str,
    content: &str,
) -> EventBuilder {
    let mut tags = vec![Tag::custom("h", vec![group_id.to_string()])];
    if !title.trim().is_empty() {
        tags.push(Tag::custom("title", vec![title.trim().to_string()]));
    }
    EventBuilder::new(Kind::Custom(KIND_GROUP_NOTE), content)
        .tags(tags)
        .tags(build_custom_emoji_tags(content))
}

pub async fn publish_group_thread(
    relay_url: &str,
    group_id: &str,
    title: &str,
    content: &str,
) -> std::result::Result<GroupNote, String> {
    let builder = build_group_thread_builder(group_id, title, content);
    let ev = sign_and_send_strict(relay_url, builder).await?;
    parse_group_note(&ev).ok_or_else(|| "Failed to parse published thread".to_string())
}

pub async fn publish_group_thread_reply(
    relay_url: &str,
    group_id: &str,
    root_event: &NostrEvent,
    content: &str,
) -> std::result::Result<GroupNote, String> {
    let root_id = root_event.id.to_hex();
    let root_pk = root_event.pubkey.to_hex();
    let root_kind = root_event.kind.as_u16().to_string();
    let tags = vec![
        Tag::custom("h", vec![group_id.to_string()]),
        Tag::custom("E", vec![root_id.clone(), relay_url.to_string(), root_pk.clone()]),
        Tag::custom("K", vec![root_kind.clone()]),
        Tag::custom("P", vec![root_pk.clone(), relay_url.to_string()]),
        Tag::custom("e", vec![root_id, relay_url.to_string(), root_pk.clone()]),
        Tag::custom("k", vec![root_kind]),
        Tag::custom("p", vec![root_pk, relay_url.to_string()]),
    ];
    let builder = EventBuilder::new(Kind::Custom(KIND_NIP22_COMMENT), content)
        .tags(tags)
        .tags(build_custom_emoji_tags(content));
    let ev = sign_and_send_strict(relay_url, builder).await?;
    parse_group_note(&ev).ok_or_else(|| "Failed to parse published reply".to_string())
}

// ─── NIP-51 `kind:10009` User Groups & Relay Server List ───────────────────

fn group_tag(group_id: &str, relay_url: &str) -> Tag {
    Tag::custom(
        "group",
        [group_id.to_string(), normalize_group_relay_url(relay_url)],
    )
}

fn lists_group(relay_url: &str, group_id: &str, tag: &Tag) -> bool {
    let slice = tag.as_slice();
    let expected_relay = normalize_group_relay_url(relay_url);
    tag.kind() == "group"
        && slice.get(1).map(String::as_str) == Some(group_id)
        && slice
            .get(2)
            .is_some_and(|r| normalize_group_relay_url(r) == expected_relay)
}

static GROUPS_LIST_PUBLISH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
    publish_groups_list(ListMutation::add(group_tag(group_id, relay_url))).await
}

pub async fn remove_group_from_user_list(
    relay_url: &str,
    group_id: &str,
) -> std::result::Result<String, String> {
    let (relay_url, group_id) = (relay_url.to_string(), group_id.to_string());
    let mutation = ListMutation::remove_where(move |tag| lists_group(&relay_url, &group_id, tag));
    publish_groups_list(mutation).await
}

pub async fn add_group_relay_server(relay_url: &str) -> std::result::Result<String, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let trimmed = relay_url.trim();
    if !trimmed.starts_with("wss://") && !trimmed.starts_with("ws://") {
        return Err("Relay URL must start with wss:// or ws://".to_string());
    }
    let normalized = normalize_group_relay_url(trimmed);
    let id = publish_groups_list(ListMutation::add(Tag::custom("r", [normalized.clone()]))).await?;
    if crate::stores::auth_store::session_current(session_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        let mut servers = USER_GROUP_RELAYS.write();
        if !servers
            .iter()
            .any(|s| normalize_group_relay_url(s) == normalized)
        {
            servers.push(normalized);
        }
    }
    Ok(id)
}

/// Delete & repost a group message: aborts immediately if the relay rejects the
/// deletion (`kind:9005` for admins with `DeleteEvent`, or NIP-09 `kind:5` for
/// regular members), and preserves the original `reply_to` (`q` tag) when
/// reposting the updated message.
pub async fn edit_group_message(
    relay_url: &str,
    group_id: &str,
    original_event_id: &str,
    new_content: &str,
    reply_to: Option<&str>,
) -> std::result::Result<NostrEvent, String> {
    let current_pk = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if admin_can(
        relay_url,
        group_id,
        &current_pk,
        GroupAdminPermission::DeleteEvent,
    ) {
        delete_group_event(relay_url, original_event_id, group_id)
            .await
            .map_err(|e| format!("Could not delete original message before reposting: {e}"))?;
    } else {
        delete_own_group_message(relay_url, original_event_id, group_id)
            .await
            .map_err(|e| format!("Could not delete original message before reposting: {e}"))?;
    }
    send_group_message(relay_url, group_id, new_content, reply_to).await
}

#[cfg(test)]
mod user_groups_list_tests {
    use super::*;

    const RELAY: &str = "wss://groups.example";

    fn tag(parts: &[&str]) -> Tag {
        Tag::parse(parts.iter().copied()).unwrap()
    }

    #[test]
    fn duplicate_and_previous_error_classifiers_work() {
        assert!(is_duplicate_member_error("duplicate: already in group"));
        assert!(is_duplicate_member_error("User is already a member"));
        assert!(!is_duplicate_member_error("restricted: invite required"));
        assert!(is_previous_tag_error("invalid: missing previous tag"));
        assert!(!is_previous_tag_error("auth-required: sign in"));
    }

    #[test]
    fn pin_event_builder_preserves_e_and_a_pins_verbatim() {
        let pins = vec![
            GroupPin::Event {
                id: "abcd1234".to_string(),
                relay_hint: Some(RELAY.to_string()),
            },
            GroupPin::Address {
                coordinate: "30023:pubkey:rules".to_string(),
                relay_hint: None,
            },
        ];
        let keys = Keys::generate();
        let ev = build_pin_event_builder("rust", &pins)
            .finalize(&keys)
            .unwrap();
        assert_eq!(ev.kind.as_u16(), KIND_PIN_EVENT);
        let parsed = parse_group_pins(&ev);
        assert_eq!(parsed, pins);
    }

    #[test]
    fn lists_group_matches_with_or_without_trailing_name() {
        assert!(lists_group(RELAY, "rust", &tag(&["group", "rust", RELAY])));
        assert!(lists_group(
            "WSS://GROUPS.EXAMPLE/",
            "rust",
            &tag(&["group", "rust", RELAY])
        ));
        assert!(lists_group(
            RELAY,
            "rust",
            &tag(&["group", "rust", RELAY, "Rust Devs"])
        ));
        assert!(!lists_group(RELAY, "other", &tag(&["group", "rust", RELAY])));
    }

    #[test]
    fn custom_group_id_validation_allows_nip29_ids_and_rejects_unsafe_chars() {
        assert_eq!(validate_custom_group_id("rust-dev_2026.1").unwrap(), "rust-dev_2026.1");
        assert_eq!(validate_custom_group_id("nostr:general").unwrap(), "nostr:general");
        assert_eq!(validate_custom_group_id("日本語グループ").unwrap(), "日本語グループ");
        assert!(validate_custom_group_id("").is_err());
        assert!(validate_custom_group_id("   ").is_err());
        assert!(validate_custom_group_id("has space").is_err());
        assert!(validate_custom_group_id("bad/slash").is_err());
        assert!(validate_custom_group_id("bad?query").is_err());
        assert!(validate_custom_group_id("bad#hash").is_err());
        assert!(validate_custom_group_id("bad'quote").is_err());
        assert!(validate_custom_group_id("bad\nnewline").is_err());
        assert!(validate_custom_group_id(&"a".repeat(MAX_CUSTOM_GROUP_ID_LEN + 1)).is_err());
    }

    #[test]
    fn edit_metadata_and_status_builders_preserve_parent_and_child_tags() {
        let keys = Keys::generate();
        let existing = Group {
            id: "nostr".to_string(),
            relay_url: RELAY.to_string(),
            name: Some("Nostr".to_string()),
            about: None,
            picture: None,
            banner: None,
            is_private: false,
            is_restricted: false,
            is_hidden: false,
            is_closed: false,
            supported_kinds: None,
            has_livekit: false,
            parent_id: Some("tech".to_string()),
            child_ids: vec!["nip29".to_string(), "nip51".to_string()],
            created_at: 100,
            event: None,
            relay_verified: true,
        };

        // Metadata edit with parent_id = None preserves existing parent + ordered children.
        let meta_ev = build_edit_group_metadata_builder(
            "nostr",
            Some("Nostr Dev"),
            None,
            None,
            None,
            None,
            Some(&existing),
        )
        .finalize(&keys)
        .unwrap();
        let tag_vecs: Vec<Vec<String>> = meta_ev.tags.iter().map(|t| t.as_slice().to_vec()).collect();
        assert!(tag_vecs.contains(&vec!["parent".to_string(), "tech".to_string()]));
        let child_vals: Vec<&str> = tag_vecs
            .iter()
            .filter(|t| t.first().map(String::as_str) == Some("child"))
            .filter_map(|t| t.get(1).map(String::as_str))
            .collect();
        assert_eq!(child_vals, vec!["nip29", "nip51"]);

        // Status edit preserves both parent and ordered children so subgroup relays accept it.
        let status_ev = build_edit_group_status_builder(
            "nostr",
            true,
            true,
            false,
            false,
            Some(&existing),
        )
        .finalize(&keys)
        .unwrap();
        let status_tags: Vec<Vec<String>> = status_ev.tags.iter().map(|t| t.as_slice().to_vec()).collect();
        assert!(status_tags.contains(&vec!["parent".to_string(), "tech".to_string()]));
        let status_children: Vec<&str> = status_tags
            .iter()
            .filter(|t| t.first().map(String::as_str) == Some("child"))
            .filter_map(|t| t.get(1).map(String::as_str))
            .collect();
        assert_eq!(status_children, vec!["nip29", "nip51"]);
        assert!(status_tags.contains(&vec!["private".to_string()]));
        assert!(status_tags.contains(&vec!["closed".to_string()]));
    }

    #[test]
    fn put_user_permission_gating_blocks_moderator_demotion_and_requires_remove_or_add_perm() {
        let pk_full_admin = "11".repeat(32);
        let pk_moderator = "22".repeat(32);
        let pk_add_perm_only = "33".repeat(32);
        let pk_rem_perm_only = "44".repeat(32);
        let pk_multi_role_target = "55".repeat(32);
        let pk_roleless_admin = "66".repeat(32);
        let pk_regular_member = "77".repeat(32);

        let admins = vec![
            GroupAdmin {
                pubkey: pk_full_admin.clone(),
                role: "admin".to_string(),
                roles: vec!["admin".to_string()],
                permissions: Vec::new(),
            },
            GroupAdmin {
                pubkey: pk_moderator.clone(),
                role: "moderator".to_string(),
                roles: vec!["moderator".to_string()],
                permissions: Vec::new(),
            },
            GroupAdmin {
                pubkey: pk_add_perm_only.clone(),
                role: String::new(),
                roles: Vec::new(),
                permissions: vec![GroupAdminPermission::AddPermission],
            },
            GroupAdmin {
                pubkey: pk_rem_perm_only.clone(),
                role: String::new(),
                roles: Vec::new(),
                permissions: vec![GroupAdminPermission::RemovePermission],
            },
            GroupAdmin {
                pubkey: pk_multi_role_target.clone(),
                role: "moderator".to_string(),
                roles: vec!["moderator".to_string(), "editor".to_string()],
                permissions: Vec::new(),
            },
            GroupAdmin {
                pubkey: pk_roleless_admin.clone(),
                role: String::new(),
                roles: Vec::new(),
                permissions: vec![GroupAdminPermission::DeleteEvent],
            },
        ];

        // Moderator (has AddUser) CAN add a regular non-admin user with empty roles.
        assert!(authorize_put_user(&admins, &pk_moderator, &pk_regular_member, &[]).is_ok());

        // Moderator MUST NOT promote a member or demote/strip roles from any admin.
        assert!(authorize_put_user(
            &admins,
            &pk_moderator,
            &pk_regular_member,
            &["moderator".to_string()]
        )
        .is_err());
        assert!(authorize_put_user(&admins, &pk_moderator, &pk_full_admin, &[]).is_err());
        assert!(authorize_put_user(&admins, &pk_moderator, &pk_roleless_admin, &[]).is_err());
        assert!(authorize_put_user(
            &admins,
            &pk_moderator,
            &pk_multi_role_target,
            &["moderator".to_string()]
        )
        .is_err());

        // AddPermission-only actor CAN promote non-admin and add a role while preserving existing roles...
        assert!(authorize_put_user(
            &admins,
            &pk_add_perm_only,
            &pk_regular_member,
            &["editor".to_string()]
        )
        .is_ok());
        assert!(authorize_put_user(
            &admins,
            &pk_add_perm_only,
            &pk_multi_role_target,
            &[
                "moderator".to_string(),
                "editor".to_string(),
                "inviter".to_string()
            ]
        )
        .is_ok());
        // ...but CANNOT demote, strip an existing role, or swap roles (loses "editor").
        assert!(authorize_put_user(&admins, &pk_add_perm_only, &pk_full_admin, &[]).is_err());
        assert!(authorize_put_user(
            &admins,
            &pk_add_perm_only,
            &pk_multi_role_target,
            &["moderator".to_string()]
        )
        .is_err());
        assert!(authorize_put_user(
            &admins,
            &pk_add_perm_only,
            &pk_multi_role_target,
            &["moderator".to_string(), "inviter".to_string()]
        )
        .is_err());

        // RemovePermission-only actor CAN demote an admin or strip roles, but CANNOT add roles.
        assert!(authorize_put_user(&admins, &pk_rem_perm_only, &pk_full_admin, &[]).is_ok());
        assert!(authorize_put_user(
            &admins,
            &pk_rem_perm_only,
            &pk_multi_role_target,
            &["moderator".to_string()]
        )
        .is_ok());
        assert!(authorize_put_user(
            &admins,
            &pk_rem_perm_only,
            &pk_multi_role_target,
            &["moderator".to_string(), "inviter".to_string()]
        )
        .is_err());

        // Full admin can perform role assignment, stripping, replacement, and demotion via canonical kind:9000.
        assert!(authorize_put_user(&admins, &pk_full_admin, &pk_multi_role_target, &[]).is_ok());
        assert!(authorize_put_user(
            &admins,
            &pk_full_admin,
            &pk_multi_role_target,
            &["inviter".to_string()]
        )
        .is_ok());

        let keys = Keys::generate();
        let demote_ev = build_put_user_builder("rust", &pk_multi_role_target, &[])
            .finalize(&keys)
            .unwrap();
        assert_eq!(demote_ev.kind.as_u16(), KIND_PUT_USER);
        let demote_tags: Vec<Vec<String>> = demote_ev
            .tags
            .iter()
            .map(|t| t.as_slice().to_vec())
            .collect();
        assert!(demote_tags.contains(&vec!["h".to_string(), "rust".to_string()]));
        assert!(demote_tags.contains(&vec!["p".to_string(), pk_multi_role_target]));
    }

    #[test]
    fn join_group_pending_cache_never_downgrades_member_or_admin() {
        assert!(should_cache_pending_membership(None));
        assert!(should_cache_pending_membership(Some(
            &GroupMembershipStatus::NotInGroup
        )));
        assert!(should_cache_pending_membership(Some(
            &GroupMembershipStatus::NotInGroupButKnown
        )));
        assert!(should_cache_pending_membership(Some(
            &GroupMembershipStatus::Pending
        )));
        assert!(!should_cache_pending_membership(Some(
            &GroupMembershipStatus::Member
        )));
        assert!(!should_cache_pending_membership(Some(
            &GroupMembershipStatus::Admin {
                role: "admin".to_string()
            }
        )));
    }

    #[test]
    fn plain_join_approval_refuses_to_strip_existing_admin_roles() {
        let admin_pk = "aa".repeat(32);
        let new_user_pk = "bb".repeat(32);
        let admins = vec![GroupAdmin {
            pubkey: admin_pk.clone(),
            role: "moderator".to_string(),
            roles: vec!["moderator".to_string(), "editor".to_string()],
            permissions: Vec::new(),
        }];
        assert!(ensure_plain_join_preserves_admin_roles(&admins, &admin_pk).is_err());
        assert!(ensure_plain_join_preserves_admin_roles(&admins, &admin_pk.to_uppercase()).is_err());
        assert!(ensure_plain_join_preserves_admin_roles(&admins, &new_user_pk).is_ok());
    }
}
