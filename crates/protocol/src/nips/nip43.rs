//! NIP-43 Relay Access Metadata & Membership codecs
//! (`kinds 33534` / `13534` / `10010` / `8000` / `8001` / `28934` / `28936`).
//!
//! Invite codes are minted via NIP-86 `createclaim` (deprecated `kind:28935`
//! is intentionally omitted). Relay-authored membership metadata (`13534`,
//! `33534`, `8000`, `8001`) MUST carry the NIP-70 `["-"]` protected tag and
//! be verified against the relay's NIP-11 `"self"` pubkey.

use std::fmt;

use nostr::event::{Event, EventBuilder, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::PublicKey;

/// Addressable relay-signed role definition (`["-"]` protected, `d` = role ID).
pub const KIND_ROLE_DEFINITION: u16 = 33_534;
/// Replaceable relay-signed membership list (`["-"]` protected).
pub const KIND_MEMBERSHIP_LIST: u16 = 13_534;
/// Replaceable user-signed list of relays where the user holds membership.
pub const KIND_USER_RELAY_MEMBERSHIP_LIST: u16 = 10_010;
/// Relay-signed notification that a user was added to the relay (`["-"]` protected).
pub const KIND_ADD_USER: u16 = 8_000;
/// Relay-signed notification that a user was removed from the relay (`["-"]` protected).
pub const KIND_REMOVE_USER: u16 = 8_001;
/// Ephemeral user-signed request to join a relay (with optional `claim` code).
pub const KIND_JOIN_REQUEST: u16 = 28_934;
/// Ephemeral user-signed request to leave a relay.
pub const KIND_LEAVE_REQUEST: u16 = 28_936;

/// Typed validation/parse error for NIP-43 events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Nip43Error {
    WrongKind { expected: u16, actual: u16 },
    MissingProtectedTag,
    MissingTag(&'static str),
    InvalidPubkey(String),
    RelayPubkeyMismatch { expected: String, actual: String },
    InvalidSignature(String),
}

impl fmt::Display for Nip43Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongKind { expected, actual } => {
                write!(f, "Expected NIP-43 kind {expected}, got {actual}")
            }
            Self::MissingProtectedTag => {
                f.write_str("NIP-43 event is missing required NIP-70 [\"-\"] protected tag")
            }
            Self::MissingTag(tag) => write!(f, "NIP-43 event is missing required '{tag}' tag"),
            Self::InvalidPubkey(raw) => write!(f, "Invalid pubkey in NIP-43 event: {raw}"),
            Self::RelayPubkeyMismatch { expected, actual } => write!(
                f,
                "NIP-43 event author {actual} does not match relay NIP-11 self pubkey {expected}"
            ),
            Self::InvalidSignature(e) => write!(f, "NIP-43 event signature invalid: {e}"),
        }
    }
}

impl std::error::Error for Nip43Error {}

/// Returns `true` when `event` carries the exact NIP-70 `["-"]` protected tag.
pub fn is_protected_event(event: &Event) -> bool {
    event.is_protected()
}

/// Strictly verify that `event` is authored by the relay's NIP-11 `"self"`
/// pubkey, carries the NIP-70 `["-"]` protected tag, and passes cryptographic
/// ID + Schnorr signature verification.
pub fn verify_relay_authored(
    event: &Event,
    expected_relay_self_pubkey: &PublicKey,
) -> Result<(), Nip43Error> {
    if event.pubkey != *expected_relay_self_pubkey {
        return Err(Nip43Error::RelayPubkeyMismatch {
            expected: expected_relay_self_pubkey.to_hex(),
            actual: event.pubkey.to_hex(),
        });
    }
    if !is_protected_event(event) {
        return Err(Nip43Error::MissingProtectedTag);
    }
    event
        .verify()
        .map_err(|e| Nip43Error::InvalidSignature(e.to_string()))
}

fn require_kind(event: &Event, expected: u16) -> Result<(), Nip43Error> {
    let actual = event.kind.as_u16();
    if actual != expected {
        return Err(Nip43Error::WrongKind { expected, actual });
    }
    Ok(())
}

fn first_tag_value(event: &Event, name: &str) -> Option<String> {
    event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some(name) {
            slice
                .get(1)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        } else {
            None
        }
    })
}

/// Parsed NIP-43 `kind:33534` Role Definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayRoleDefinition {
    pub id: String,
    /// Official NIP-43 `label` tag (falling back to legacy `name` tag when absent).
    pub label: Option<String>,
    /// Alias preserved for callers reading display name (`label` or `name`).
    pub name: Option<String>,
    pub description: Option<String>,
    pub permissions: Vec<String>,
    /// Official NIP-43 `color` tag (hue `0..=360` string).
    pub color: Option<String>,
    /// Official NIP-43 `order` integer tag (for client display ordering).
    pub order: Option<i64>,
    pub icon: Option<String>,
    pub relay_pubkey: PublicKey,
    pub created_at: u64,
}

impl RelayRoleDefinition {
    /// Human-readable role label, preferring official `label`, then `name`, then `id`.
    pub fn display_label(&self) -> &str {
        self.label
            .as_deref()
            .or(self.name.as_deref())
            .unwrap_or(&self.id)
    }
}

/// Build a NIP-43 `kind:33534` Role Definition event (`["-"]` protected)
/// matching official NIP-43 tags (`d`, `label`, `description`, `color`, `order`).
pub fn build_role_definition(
    role_id: &str,
    label: Option<&str>,
    description: Option<&str>,
    color: Option<u16>,
    order: Option<i64>,
) -> EventBuilder {
    let mut tags = vec![Tag::protected(), Tag::identifier(role_id.trim())];
    if let Some(l) = label.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("label", vec![l.to_string()]));
    }
    if let Some(d) = description.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("description", vec![d.to_string()]));
    }
    if let Some(hue) = color {
        tags.push(Tag::custom("color", vec![hue.min(360).to_string()]));
    }
    if let Some(ord) = order {
        tags.push(Tag::custom("order", vec![ord.to_string()]));
    }
    EventBuilder::new(Kind::Custom(KIND_ROLE_DEFINITION), "").tags(tags)
}

/// Parse a `kind:33534` Role Definition event (requiring `["-"]` protected tag).
pub fn parse_role_definition(event: &Event) -> Result<RelayRoleDefinition, Nip43Error> {
    require_kind(event, KIND_ROLE_DEFINITION)?;
    if !is_protected_event(event) {
        return Err(Nip43Error::MissingProtectedTag);
    }
    let id = event
        .tags
        .identifier()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or(Nip43Error::MissingTag("d"))?;
    let label = first_tag_value(event, "label");
    let name = label.clone().or_else(|| first_tag_value(event, "name"));
    let description = first_tag_value(event, "description").or_else(|| {
        let trimmed = event.content.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    });
    let color = first_tag_value(event, "color");
    let order = first_tag_value(event, "order").and_then(|v| v.parse::<i64>().ok());
    let icon = first_tag_value(event, "icon");
    let mut permissions = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(tag_name) = slice.first().map(String::as_str) else {
            continue;
        };
        if matches!(tag_name, "permission" | "cap" | "capability") {
            for val in slice.iter().skip(1) {
                let v = val.trim();
                if !v.is_empty() && !permissions.iter().any(|p| p == v) {
                    permissions.push(v.to_string());
                }
            }
        }
    }
    Ok(RelayRoleDefinition {
        id,
        label,
        name,
        description,
        permissions,
        color,
        order,
        icon,
        relay_pubkey: event.pubkey,
        created_at: event.created_at.as_secs(),
    })
}

/// Verify `event` against the relay's NIP-11 `"self"` pubkey and parse `kind:33534`.
pub fn verify_and_parse_role_definition(
    event: &Event,
    relay_self_pubkey: &PublicKey,
) -> Result<RelayRoleDefinition, Nip43Error> {
    verify_relay_authored(event, relay_self_pubkey)?;
    parse_role_definition(event)
}

/// One member row in a NIP-43 `kind:13534` Membership List.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayMemberEntry {
    pub pubkey: PublicKey,
    pub roles: Vec<String>,
}

/// Parsed NIP-43 `kind:13534` Membership List.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayMembershipList {
    pub relay_pubkey: PublicKey,
    pub members: Vec<RelayMemberEntry>,
    pub created_at: u64,
}

impl RelayMembershipList {
    pub fn contains_member(&self, pubkey: &PublicKey) -> bool {
        self.members.iter().any(|m| m.pubkey == *pubkey)
    }

    pub fn roles_for(&self, pubkey: &PublicKey) -> Option<&[String]> {
        self.members
            .iter()
            .find(|m| m.pubkey == *pubkey)
            .map(|m| m.roles.as_slice())
    }
}

/// Build a NIP-43 `kind:13534` Membership List event (`["-"]` protected).
pub fn build_membership_list(members: &[RelayMemberEntry]) -> EventBuilder {
    let mut tags = Vec::with_capacity(1 + members.len());
    tags.push(Tag::protected());
    for entry in members {
        let mut values = Vec::with_capacity(1 + entry.roles.len());
        values.push(entry.pubkey.to_hex());
        let mut seen_roles: Vec<&str> = Vec::new();
        for role in &entry.roles {
            let trimmed = role.trim();
            if !trimmed.is_empty() && !seen_roles.contains(&trimmed) {
                seen_roles.push(trimmed);
                values.push(trimmed.to_string());
            }
        }
        tags.push(Tag::custom("member", values));
    }
    EventBuilder::new(Kind::Custom(KIND_MEMBERSHIP_LIST), "").tags(tags)
}

/// Parse a `kind:13534` Membership List event (requiring `["-"]` protected tag).
pub fn parse_membership_list(event: &Event) -> Result<RelayMembershipList, Nip43Error> {
    require_kind(event, KIND_MEMBERSHIP_LIST)?;
    if !is_protected_event(event) {
        return Err(Nip43Error::MissingProtectedTag);
    }
    let mut members: Vec<RelayMemberEntry> = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(tag_name) = slice.first().map(String::as_str) else {
            continue;
        };
        if !matches!(tag_name, "member" | "p") {
            continue;
        }
        let Some(pk_str) = slice.get(1) else {
            continue;
        };
        let Ok(pk) = PublicKey::from_hex(pk_str.trim()) else {
            continue;
        };
        let mut tag_roles: Vec<String> = Vec::new();
        for role in slice.iter().skip(2).map(|s| s.trim()).filter(|s| !s.is_empty()) {
            if !tag_roles.iter().any(|existing| existing == role) {
                tag_roles.push(role.to_string());
            }
        }
        if let Some(existing) = members.iter_mut().find(|m| m.pubkey == pk) {
            for role in tag_roles {
                if !existing.roles.contains(&role) {
                    existing.roles.push(role);
                }
            }
        } else {
            members.push(RelayMemberEntry {
                pubkey: pk,
                roles: tag_roles,
            });
        }
    }
    Ok(RelayMembershipList {
        relay_pubkey: event.pubkey,
        members,
        created_at: event.created_at.as_secs(),
    })
}

/// Strictly verify `kind:13534` against the relay's NIP-11 `"self"` pubkey and parse it.
pub fn verify_and_parse_membership_list(
    event: &Event,
    relay_self_pubkey: &PublicKey,
) -> Result<RelayMembershipList, Nip43Error> {
    verify_relay_authored(event, relay_self_pubkey)?;
    parse_membership_list(event)
}

/// Parsed NIP-43 `kind:10010` User Relay Membership List.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserRelayMembershipList {
    pub pubkey: PublicKey,
    pub relays: Vec<String>,
    pub created_at: u64,
}

/// Build a user's `kind:10010` relay membership list event.
pub fn build_user_relay_membership_list(relay_urls: &[String]) -> EventBuilder {
    let mut tags = Vec::new();
    let mut seen = Vec::new();
    for url in relay_urls {
        let trimmed = url.trim();
        if trimmed.is_empty() || seen.iter().any(|u: &String| u == trimmed) {
            continue;
        }
        seen.push(trimmed.to_string());
        tags.push(Tag::custom("r", vec![trimmed.to_string()]));
    }
    EventBuilder::new(Kind::Custom(KIND_USER_RELAY_MEMBERSHIP_LIST), "").tags(tags)
}

/// Parse a user's `kind:10010` relay membership list event.
pub fn parse_user_relay_membership_list(
    event: &Event,
) -> Result<UserRelayMembershipList, Nip43Error> {
    require_kind(event, KIND_USER_RELAY_MEMBERSHIP_LIST)?;
    let mut relays = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if matches!(slice.first().map(String::as_str), Some("r" | "relay"))
            && let Some(url) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty())
            && !relays.iter().any(|existing: &String| existing == url)
        {
            relays.push(url.to_string());
        }
    }
    Ok(UserRelayMembershipList {
        pubkey: event.pubkey,
        relays,
        created_at: event.created_at.as_secs(),
    })
}

/// Parsed NIP-43 `kind:8000` Add User notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddUserEvent {
    pub relay_pubkey: PublicKey,
    pub user_pubkey: PublicKey,
    pub roles: Vec<String>,
    pub created_at: u64,
}

/// Build a relay-authored `kind:8000` Add User notification (`["-"]` protected).
pub fn build_add_user(user_pubkey: PublicKey, roles: &[String]) -> EventBuilder {
    let mut tags = vec![Tag::protected(), Tag::public_key(user_pubkey)];
    let mut seen_roles: Vec<&str> = Vec::new();
    for role in roles {
        let trimmed = role.trim();
        if !trimmed.is_empty() && !seen_roles.contains(&trimmed) {
            seen_roles.push(trimmed);
            tags.push(Tag::custom("role", vec![trimmed.to_string()]));
        }
    }
    EventBuilder::new(Kind::Custom(KIND_ADD_USER), "").tags(tags)
}

/// Parse a `kind:8000` Add User notification (requiring `["-"]` protected tag).
pub fn parse_add_user(event: &Event) -> Result<AddUserEvent, Nip43Error> {
    require_kind(event, KIND_ADD_USER)?;
    if !is_protected_event(event) {
        return Err(Nip43Error::MissingProtectedTag);
    }
    let pk_hex = first_tag_value(event, "p").ok_or(Nip43Error::MissingTag("p"))?;
    let user_pubkey =
        PublicKey::from_hex(&pk_hex).map_err(|_| Nip43Error::InvalidPubkey(pk_hex))?;
    let mut roles = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("role") {
            for role in slice.iter().skip(1) {
                let r = role.trim();
                if !r.is_empty() && !roles.iter().any(|existing| existing == r) {
                    roles.push(r.to_string());
                }
            }
        }
    }
    Ok(AddUserEvent {
        relay_pubkey: event.pubkey,
        user_pubkey,
        roles,
        created_at: event.created_at.as_secs(),
    })
}

/// Verify `kind:8000` against the relay's NIP-11 `"self"` pubkey and parse it.
pub fn verify_and_parse_add_user(
    event: &Event,
    relay_self_pubkey: &PublicKey,
) -> Result<AddUserEvent, Nip43Error> {
    verify_relay_authored(event, relay_self_pubkey)?;
    parse_add_user(event)
}

/// Parsed NIP-43 `kind:8001` Remove User notification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoveUserEvent {
    pub relay_pubkey: PublicKey,
    pub user_pubkey: PublicKey,
    pub reason: Option<String>,
    pub created_at: u64,
}

/// Build a relay-authored `kind:8001` Remove User notification (`["-"]` protected).
pub fn build_remove_user(user_pubkey: PublicKey, reason: Option<&str>) -> EventBuilder {
    let mut tags = vec![Tag::protected(), Tag::public_key(user_pubkey)];
    if let Some(r) = reason.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("reason", vec![r.to_string()]));
    }
    EventBuilder::new(Kind::Custom(KIND_REMOVE_USER), "").tags(tags)
}

/// Parse a `kind:8001` Remove User notification (requiring `["-"]` protected tag).
pub fn parse_remove_user(event: &Event) -> Result<RemoveUserEvent, Nip43Error> {
    require_kind(event, KIND_REMOVE_USER)?;
    if !is_protected_event(event) {
        return Err(Nip43Error::MissingProtectedTag);
    }
    let pk_hex = first_tag_value(event, "p").ok_or(Nip43Error::MissingTag("p"))?;
    let user_pubkey =
        PublicKey::from_hex(&pk_hex).map_err(|_| Nip43Error::InvalidPubkey(pk_hex))?;
    let reason = first_tag_value(event, "reason").or_else(|| {
        let trimmed = event.content.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    });
    Ok(RemoveUserEvent {
        relay_pubkey: event.pubkey,
        user_pubkey,
        reason,
        created_at: event.created_at.as_secs(),
    })
}

/// Verify `kind:8001` against the relay's NIP-11 `"self"` pubkey and parse it.
pub fn verify_and_parse_remove_user(
    event: &Event,
    relay_self_pubkey: &PublicKey,
) -> Result<RemoveUserEvent, Nip43Error> {
    verify_relay_authored(event, relay_self_pubkey)?;
    parse_remove_user(event)
}

/// Parsed NIP-43 `kind:28934` Join Request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinRequestEvent {
    pub user_pubkey: PublicKey,
    pub claim_code: Option<String>,
    pub message: String,
    pub created_at: u64,
}

/// Build a user-signed `kind:28934` Join Request (`["-"]` protected, optional
/// invite `claim` code minted via NIP-86 `createclaim`).
pub fn build_join_request(claim_code: Option<&str>, message: Option<&str>) -> EventBuilder {
    let mut tags = vec![Tag::protected()];
    if let Some(code) = claim_code.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("claim", vec![code.to_string()]));
    }
    EventBuilder::new(Kind::Custom(KIND_JOIN_REQUEST), message.unwrap_or("")).tags(tags)
}

/// Parse a `kind:28934` Join Request event.
pub fn parse_join_request(event: &Event) -> Result<JoinRequestEvent, Nip43Error> {
    require_kind(event, KIND_JOIN_REQUEST)?;
    if !is_protected_event(event) {
        return Err(Nip43Error::MissingProtectedTag);
    }
    Ok(JoinRequestEvent {
        user_pubkey: event.pubkey,
        claim_code: first_tag_value(event, "claim"),
        message: event.content.clone(),
        created_at: event.created_at.as_secs(),
    })
}

/// Parsed NIP-43 `kind:28936` Leave Request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeaveRequestEvent {
    pub user_pubkey: PublicKey,
    pub message: String,
    pub created_at: u64,
}

/// Build a user-signed `kind:28936` Leave Request (`["-"]` protected).
pub fn build_leave_request(message: Option<&str>) -> EventBuilder {
    EventBuilder::new(Kind::Custom(KIND_LEAVE_REQUEST), message.unwrap_or(""))
        .tag(Tag::protected())
}

/// Parse a `kind:28936` Leave Request event.
pub fn parse_leave_request(event: &Event) -> Result<LeaveRequestEvent, Nip43Error> {
    require_kind(event, KIND_LEAVE_REQUEST)?;
    if !is_protected_event(event) {
        return Err(Nip43Error::MissingProtectedTag);
    }
    Ok(LeaveRequestEvent {
        user_pubkey: event.pubkey,
        message: event.content.clone(),
        created_at: event.created_at.as_secs(),
    })
}

/// Filter to fetch the relay's `kind:13534` membership list.
pub fn membership_list_filter(relay_self_pubkey: Option<PublicKey>) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_MEMBERSHIP_LIST))
        .limit(5);
    if let Some(pk) = relay_self_pubkey {
        filter = filter.author(pk);
    }
    filter
}

/// Filter to fetch the relay's `kind:33534` role definitions.
pub fn role_definitions_filter(relay_self_pubkey: Option<PublicKey>) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_ROLE_DEFINITION))
        .limit(50);
    if let Some(pk) = relay_self_pubkey {
        filter = filter.author(pk);
    }
    filter
}

/// Filter to fetch recent `kind:8000` / `kind:8001` relay membership events.
pub fn membership_notifications_filter(relay_self_pubkey: Option<PublicKey>) -> Filter {
    let mut filter = Filter::new()
        .kinds([Kind::Custom(KIND_ADD_USER), Kind::Custom(KIND_REMOVE_USER)])
        .limit(50);
    if let Some(pk) = relay_self_pubkey {
        filter = filter.author(pk);
    }
    filter
}

/// Filter to fetch a user's `kind:10010` relay membership list.
pub fn user_relay_membership_filter(user_pubkey: PublicKey) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_USER_RELAY_MEMBERSHIP_LIST))
        .author(user_pubkey)
        .limit(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;

    #[test]
    fn role_definition_33534_roundtrip_and_nip11_self_verification() {
        let relay_keys = Keys::generate();
        let imposter = Keys::generate();

        let ev = build_role_definition(
            "28b7e50f",
            Some("king"),
            Some("ruler of the relay"),
            Some(37),
            Some(1),
        )
        .finalize(&relay_keys)
        .unwrap();

        assert!(is_protected_event(&ev));
        let parsed =
            verify_and_parse_role_definition(&ev, &relay_keys.public_key()).expect("verified");
        assert_eq!(parsed.id, "28b7e50f");
        assert_eq!(parsed.label.as_deref(), Some("king"));
        assert_eq!(parsed.display_label(), "king");
        assert_eq!(parsed.description.as_deref(), Some("ruler of the relay"));
        assert_eq!(parsed.color.as_deref(), Some("37"));
        assert_eq!(parsed.order, Some(1));

        // Spoofed NIP-11 self pubkey must fail verification.
        assert!(matches!(
            verify_and_parse_role_definition(&ev, &imposter.public_key()),
            Err(Nip43Error::RelayPubkeyMismatch { .. })
        ));

        // Unprotected event without `["-"]` must be rejected.
        let unprotected = EventBuilder::new(Kind::Custom(KIND_ROLE_DEFINITION), "")
            .tag(Tag::identifier("mod"))
            .finalize(&relay_keys)
            .unwrap();
        assert_eq!(
            verify_and_parse_role_definition(&unprotected, &relay_keys.public_key()),
            Err(Nip43Error::MissingProtectedTag)
        );
    }

    #[test]
    fn membership_list_13534_verifies_against_nip11_self_and_parses_roles() {
        let relay_keys = Keys::generate();
        let stranger_relay = Keys::generate();
        let alice = Keys::generate().public_key();
        let bob = Keys::generate().public_key();

        let ev = build_membership_list(&[
            RelayMemberEntry {
                pubkey: alice,
                roles: vec!["admin".to_string(), "member".to_string()],
            },
            RelayMemberEntry {
                pubkey: bob,
                roles: vec![],
            },
        ])
        .finalize(&relay_keys)
        .unwrap();

        let list =
            verify_and_parse_membership_list(&ev, &relay_keys.public_key()).expect("valid 13534");
        assert_eq!(list.members.len(), 2);
        assert!(list.contains_member(&alice));
        assert_eq!(
            list.roles_for(&alice),
            Some(&["admin".to_string(), "member".to_string()][..])
        );
        assert!(list.contains_member(&bob));
        assert_eq!(list.roles_for(&bob), Some(&[][..]));

        // Must reject when event author does not match NIP-11 self pubkey.
        assert!(matches!(
            verify_and_parse_membership_list(&ev, &stranger_relay.public_key()),
            Err(Nip43Error::RelayPubkeyMismatch { .. })
        ));
    }

    #[test]
    fn user_relay_membership_10010_roundtrip_deduplicates_relays() {
        let user = Keys::generate();
        let ev = build_user_relay_membership_list(&[
            "wss://members.example.com".to_string(),
            "wss://members.example.com".to_string(),
            "wss://private.example.org".to_string(),
        ])
        .finalize(&user)
        .unwrap();

        let parsed = parse_user_relay_membership_list(&ev).expect("valid 10010");
        assert_eq!(parsed.pubkey, user.public_key());
        assert_eq!(
            parsed.relays,
            vec!["wss://members.example.com", "wss://private.example.org"]
        );
    }

    #[test]
    fn add_8000_and_remove_8001_notifications_verify_and_parse() {
        let relay_keys = Keys::generate();
        let user_pk = Keys::generate().public_key();

        let add_ev = build_add_user(user_pk, &["member".to_string()])
            .finalize(&relay_keys)
            .unwrap();
        let added =
            verify_and_parse_add_user(&add_ev, &relay_keys.public_key()).expect("valid 8000");
        assert_eq!(added.user_pubkey, user_pk);
        assert_eq!(added.roles, vec!["member"]);

        let rm_ev = build_remove_user(user_pk, Some("expired"))
            .finalize(&relay_keys)
            .unwrap();
        let removed =
            verify_and_parse_remove_user(&rm_ev, &relay_keys.public_key()).expect("valid 8001");
        assert_eq!(removed.user_pubkey, user_pk);
        assert_eq!(removed.reason.as_deref(), Some("expired"));
    }

    #[test]
    fn join_28934_and_leave_28936_requests_carry_protected_tag_and_claim() {
        let user = Keys::generate();

        let join_ev = build_join_request(Some("invite-abc-123"), Some("Hello!"))
            .finalize(&user)
            .unwrap();
        let join = parse_join_request(&join_ev).expect("valid 28934");
        assert_eq!(join.user_pubkey, user.public_key());
        assert_eq!(join.claim_code.as_deref(), Some("invite-abc-123"));
        assert_eq!(join.message, "Hello!");

        let open_join = build_join_request(None, None).finalize(&user).unwrap();
        assert_eq!(parse_join_request(&open_join).unwrap().claim_code, None);

        let leave_ev = build_leave_request(Some("Goodbye")).finalize(&user).unwrap();
        let leave = parse_leave_request(&leave_ev).expect("valid 28936");
        assert_eq!(leave.user_pubkey, user.public_key());
        assert_eq!(leave.message, "Goodbye");
    }

    #[test]
    fn p3_02_membership_list_deduplicates_roles_and_enforces_exact_protected_tag() {
        let relay_keys = Keys::generate();
        let alice = Keys::generate().public_key();

        // 1. Builder deduplicates repeated roles preserving first-seen order.
        let built = build_membership_list(&[RelayMemberEntry {
            pubkey: alice,
            roles: vec![
                "admin".to_string(),
                "mod".to_string(),
                " admin ".to_string(),
                "".to_string(),
                "mod".to_string(),
            ],
        }])
        .finalize(&relay_keys)
        .unwrap();
        let member_tag = built
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(String::as_str) == Some("member"))
            .unwrap();
        assert_eq!(
            member_tag.as_slice(),
            &["member", &alice.to_hex(), "admin", "mod"]
        );

        // 2. Parser deduplicates repeated roles on first-occurrence member tag too.
        let raw_ev = EventBuilder::new(Kind::Custom(KIND_MEMBERSHIP_LIST), "")
            .tags([
                Tag::protected(),
                Tag::custom(
                    "member",
                    vec![
                        alice.to_hex(),
                        "admin".to_string(),
                        "admin".to_string(),
                        "writer".to_string(),
                        "admin".to_string(),
                    ],
                ),
            ])
            .finalize(&relay_keys)
            .unwrap();
        let parsed = parse_membership_list(&raw_ev).expect("valid membership list");
        assert_eq!(
            parsed.roles_for(&alice),
            Some(&["admin".to_string(), "writer".to_string()][..])
        );

        // 3. Malformed protected tag `["-", "extra"]` does NOT satisfy NIP-70 `event.is_protected()`.
        let fake_protected = EventBuilder::new(Kind::Custom(KIND_MEMBERSHIP_LIST), "")
            .tags([
                Tag::custom("-", vec!["extra".to_string()]),
                Tag::custom("member", vec![alice.to_hex()]),
            ])
            .finalize(&relay_keys)
            .unwrap();
        assert!(!is_protected_event(&fake_protected));
        assert_eq!(
            parse_membership_list(&fake_protected),
            Err(Nip43Error::MissingProtectedTag)
        );
    }
}
