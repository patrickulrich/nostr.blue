//! NIP-58 Badge Event Parsing Utilities
//!
//! Handles parsing and creation of badge events:
//! - Kind 30009: Badge Definition (addressable)
//! - Kind 8: Badge Award (regular)
//! - Kind 10008: Profile Badges (replaceable) — the current form, and the
//!   only one written
//! - Kind 30008 (`d` = `profile_badges`): the deprecated Profile Badges form,
//!   still read and carried over by the next write
//!
//! NIP-58 defines a standard for badges that can be issued, awarded, and
//! displayed on user profiles. Anyone can publish a kind-8 award naming
//! anyone, so an award is only trusted when it was signed by the issuer
//! named in its `a` tag ([`badge_award_is_authentic`]) and lists the profile
//! among its `p` tags ([`badge_award_recipient`]). A badge is shown only
//! when the award it references passes both checks ([`badge_award_proves`]).
use nostrblue_protocol::CompactSortExt;
use crate::utils::event::{first_tag, tag_value, tag_values, build_naddr};
use crate::stores::nostr_client::{self, FetchProfile};
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation};
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
/// Badge definition event kind (addressable)
pub const KIND_BADGE_DEFINITION: u16 = 30009;
/// Badge award event kind (regular)
pub const KIND_BADGE_AWARD: u16 = 8;
/// Profile badges event kind (replaceable): the current NIP-58 form, and
/// the only one written.
pub const KIND_PROFILE_BADGES: u16 = 10008;
/// Profile badges event kind before NIP-58 moved it to
/// [`KIND_PROFILE_BADGES`]: addressable, `d` = [`PROFILE_BADGES_D_TAG`].
/// Deprecated, but NIP-58 says to treat it as equivalent, so it is still
/// read (the newest of the two forms wins) and migrated by the next write.
pub const KIND_PROFILE_BADGES_DEPRECATED: u16 = 30008;
/// `d` tag of the deprecated kind-30008 profile badges event
pub const PROFILE_BADGES_D_TAG: &str = "profile_badges";
/// Badge definition parsed from a Kind 30009 event
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BadgeDefinition {
    /// Unique badge ID (d-tag)
    pub id: String,
    /// Badge name (name tag)
    pub name: Option<String>,
    /// Badge description (description tag)
    pub description: Option<String>,
    /// High-res image URL (image tag)
    pub image: Option<String>,
    /// Image dimensions (WxH from image tag)
    pub image_dimensions: Option<String>,
    /// Thumbnail image URL (thumb tag)
    pub thumb: Option<String>,
    /// Thumbnail dimensions (WxH from thumb tag)
    pub thumb_dimensions: Option<String>,
    /// Event ID (hex)
    pub event_id: String,
    /// Issuer pubkey (hex)
    pub pubkey: String,
    /// NIP-19 naddr for this badge
    pub naddr: String,
    /// Coordinate string: "30009:pubkey:d-tag"
    pub coordinate: String,
    /// Created timestamp
    pub created_at: u64,
}
impl BadgeDefinition {
    /// Get the best image URL (prefer thumb, fall back to image)
    pub fn get_thumbnail(&self) -> Option<&str> {
        self.thumb.as_deref().or(self.image.as_deref())
    }
    /// Get the full image URL (prefer image, fall back to thumb)
    pub fn get_image(&self) -> Option<&str> {
        self.image.as_deref().or(self.thumb.as_deref())
    }
    /// Get display name (prefer name, fall back to id)
    pub fn get_display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
}
/// Badge award parsed from a Kind 8 event
///
/// Only produced for awards that were signed by the badge's issuer
/// ([`badge_award_is_authentic`]), so `issuer` is always the pubkey that the
/// badge definition coordinate names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BadgeAward {
    /// Event ID (hex)
    pub event_id: String,
    /// Issuer pubkey (hex)
    pub issuer: String,
    /// Badge definition coordinate (a-tag value: "30009:pubkey:d-tag")
    pub definition_coordinate: String,
    /// Awardee pubkeys (hex)
    pub awardees: Vec<String>,
    /// Created timestamp
    pub created_at: u64,
}
/// Entry in a user's profile badges (kind 10008, or the deprecated kind 30008)
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProfileBadgeEntry {
    /// Badge definition coordinate (a-tag: "30009:issuer:badge_id")
    pub definition_coordinate: String,
    /// Award event ID (e-tag)
    pub award_event_id: String,
}
impl ProfileBadgeEntry {
    /// The `(a, e)` tag pair of this entry: NIP-58 lists profile badges as
    /// ordered consecutive pairs of the badge definition and the award that
    /// proves it.
    fn badge_pair(&self) -> [Tag; 2] {
        [
            Tag::custom("a", [self.definition_coordinate.as_str()]),
            Tag::custom("e", [self.award_event_id.as_str()]),
        ]
    }
}
/// The `(a, e)` tag pairs of a list of entries, in order.
fn badge_pairs(entries: &[ProfileBadgeEntry]) -> Vec<Tag> {
    entries.iter().flat_map(ProfileBadgeEntry::badge_pair).collect()
}
/// Parse a badge definition from a Kind 30009 event
pub fn parse_badge_definition(event: &Event) -> Result<BadgeDefinition, String> {
    if event.kind.as_u16() != KIND_BADGE_DEFINITION {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_BADGE_DEFINITION,
            event.kind.as_u16(),
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let id = tag_value(event, "d").ok_or("Missing required 'd' tag (badge ID)")?;
    let coordinate = format!("{}:{}:{}", KIND_BADGE_DEFINITION, pubkey, id);
    let naddr = build_badge_naddr(&pubkey, &id).unwrap_or_default();
    let name = tag_value(event, "name");
    let description = tag_value(event, "description");
    let (image, image_dimensions) = get_tag_with_dimensions(event, "image");
    let (thumb, thumb_dimensions) = get_tag_with_dimensions(event, "thumb");
    Ok(BadgeDefinition {
        id,
        name,
        description,
        image,
        image_dimensions,
        thumb,
        thumb_dimensions,
        event_id: event.id.to_hex(),
        pubkey,
        naddr,
        coordinate,
        created_at: event.created_at.as_secs(),
    })
}
/// The issuer a badge definition coordinate names (`30009:<issuer>:<d>`), or
/// `None` when the coordinate is malformed. The pubkey is hex, matched
/// case-insensitively.
pub fn badge_definition_issuer(coordinate: &str) -> Option<PublicKey> {
    let mut parts = coordinate.splitn(3, ':');
    let kind = parts.next()?;
    let issuer = parts.next()?;
    let identifier = parts.next()?;
    if kind.parse::<u16>() != Ok(KIND_BADGE_DEFINITION) || identifier.is_empty() {
        return None;
    }
    PublicKey::from_hex(&issuer.to_ascii_lowercase()).ok()
}
/// Whether a kind-8 badge award was signed by the issuer of the badge it
/// references. The `a` tag names the badge definition
/// (`30009:<issuer-pubkey>:<d>`), and only that pubkey may award its badge:
/// an award by anyone else is a forgery, whatever its tags claim.
pub fn badge_award_is_authentic(award: &Event) -> bool {
    award.kind.as_u16() == KIND_BADGE_AWARD
        && award.verify().is_ok()
        && tag_value(award, "a")
            .and_then(|coordinate| badge_definition_issuer(&coordinate))
            .is_some_and(|issuer| issuer == award.pubkey)
}
/// Whether `profile` is among the pubkeys a badge award names in its `p`
/// tags: the users it was awarded to.
pub fn badge_award_recipient(award: &Event, profile: &PublicKey) -> bool {
    tag_values(award, "p").iter().any(|pubkey| {
        PublicKey::from_hex(&pubkey.to_ascii_lowercase()).is_ok_and(|awardee| awardee == *profile)
    })
}
/// Normalize a badge definition coordinate (`30009:<issuer>:<d>`) so the hex
/// pubkey segment is always lowercase while preserving the `d` tag verbatim.
pub fn normalize_badge_coordinate(coordinate: &str) -> String {
    let mut parts = coordinate.splitn(3, ':');
    let (Some(kind), Some(issuer), Some(identifier)) = (parts.next(), parts.next(), parts.next())
    else {
        return coordinate.to_string();
    };
    if kind.parse::<u16>() == Ok(KIND_BADGE_DEFINITION)
        && let Ok(pk) = PublicKey::from_hex(&issuer.to_ascii_lowercase())
    {
        return format!("{KIND_BADGE_DEFINITION}:{}:{identifier}", pk.to_hex());
    }
    coordinate.to_string()
}

/// Whether the kind-8 award `award` proves that `profile` holds the badge at
/// `definition_coordinate`: the award must be signed by that badge's issuer,
/// name that same badge, and list `profile` as an awardee. This is the check
/// a displayed badge must pass.
pub fn badge_award_proves(
    award: &Event,
    definition_coordinate: &str,
    profile: &PublicKey,
) -> bool {
    let expected = normalize_badge_coordinate(definition_coordinate);
    badge_award_is_authentic(award)
        && tag_value(award, "a")
            .map(|c| normalize_badge_coordinate(&c))
            .as_deref()
            == Some(expected.as_str())
        && badge_award_recipient(award, profile)
}
/// Parse a badge award from a Kind 8 event
///
/// Fails unless the award was signed by the issuer of the badge it
/// references ([`badge_award_is_authentic`]), so a caller that skips failed
/// parses never surfaces a forged award.
pub fn parse_badge_award(event: &Event) -> Result<BadgeAward, String> {
    if event.kind.as_u16() != KIND_BADGE_AWARD {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_BADGE_AWARD,
            event.kind.as_u16()
        ));
    }
    let raw_coord =
        tag_value(event, "a").ok_or("Missing required 'a' tag (badge definition)")?;
    if badge_definition_issuer(&raw_coord).is_none() {
        return Err(format!(
            "Invalid badge definition coordinate: {}",
            raw_coord
        ));
    }
    let definition_coordinate = normalize_badge_coordinate(&raw_coord);
    let awardees = tag_values(event, "p");
    if awardees.is_empty() {
        return Err("Missing required 'p' tags (awardees)".to_string());
    }
    if !badge_award_is_authentic(event) {
        return Err(format!(
            "Badge award {} was not signed by the badge's issuer",
            event.id.to_hex()
        ));
    }
    Ok(BadgeAward {
        event_id: event.id.to_hex(),
        issuer: event.pubkey.to_hex(),
        definition_coordinate,
        awardees,
        created_at: event.created_at.as_secs(),
    })
}
/// Parse profile badges from a Profile Badges event of either form — the
/// current replaceable kind 10008, or the deprecated addressable kind 30008
/// with `d` = `profile_badges` — as ordered consecutive `a`/`e` pairs.
/// Returns pairs of (definition_coordinate, award_event_id)
pub fn parse_profile_badges(event: &Event) -> Result<Vec<ProfileBadgeEntry>, String> {
    match event.kind.as_u16() {
        KIND_PROFILE_BADGES => {}
        KIND_PROFILE_BADGES_DEPRECATED => {
            let d_tag = tag_value(event, "d");
            if d_tag.as_deref() != Some(PROFILE_BADGES_D_TAG) {
                return Err(format!(
                    "Expected d-tag '{}', got {:?}",
                    PROFILE_BADGES_D_TAG, d_tag
                ));
            }
        }
        other => {
            return Err(format!(
                "Expected kind {} or {}, got {}",
                KIND_PROFILE_BADGES, KIND_PROFILE_BADGES_DEPRECATED, other
            ));
        }
    }
    let mut entries = Vec::new();
    let tags: Vec<_> = event.tags.iter().collect();
    let mut i = 0;
    while i < tags.len() {
        let tag = &tags[i];
        let tag_slice = tag.as_slice();
        if tag_slice.first().map(|s| s.as_str()) == Some("a")
            && let Some(coordinate) = tag_slice.get(1)
            && !coordinate.trim().starts_with("30008:")
            && i + 1 < tags.len()
        {
                    let next_tag = &tags[i + 1];
                    let next_slice = next_tag.as_slice();
                    if next_slice.first().map(|s| s.as_str()) == Some("e")
                        && let Some(event_id) = next_slice.get(1) {
                            entries.push(ProfileBadgeEntry {
                                definition_coordinate: normalize_badge_coordinate(coordinate),
                                award_event_id: event_id.to_ascii_lowercase(),
                            });
                            i += 2;
                            continue;
                        }
                }
        i += 1;
    }
    Ok(entries)
}
/// Build a NIP-19 naddr for a badge definition
pub fn build_badge_naddr(pubkey: &str, badge_id: &str) -> Option<String> {
    build_naddr(KIND_BADGE_DEFINITION, pubkey, badge_id)
}
/// Parse a badge naddr back to (pubkey, badge_id)
#[cfg(test)]
pub fn parse_badge_naddr(naddr: &str) -> Result<(String, String), String> {
    let nip19 = Nip19Coordinate::from_bech32(naddr).map_err(|e| format!("Invalid naddr: {}", e))?;
    if nip19.coordinate.kind.as_u16() != KIND_BADGE_DEFINITION {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_BADGE_DEFINITION,
            nip19.coordinate.kind.as_u16(),
        ));
    }
    let pubkey = nip19.coordinate.public_key.to_hex();
    let badge_id = nip19.coordinate.identifier.clone();
    Ok((pubkey, badge_id))
}
/// Fetch a badge definition by naddr
pub async fn fetch_badge_definition(naddr: &str) -> Result<BadgeDefinition, String> {
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)?;
    if parsed.kind != KIND_BADGE_DEFINITION {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_BADGE_DEFINITION,
            parsed.kind,
        ));
    }
    let event = nostr_client::fetch_event_by_coordinate_with_relays(
        parsed.kind,
        parsed.pubkey,
        parsed.identifier,
        parsed.relay_hints,
    )
    .await?;
    event
        .and_then(|e| parse_badge_definition(&e).ok())
        .ok_or_else(|| "Badge not found".to_string())
}
/// Parse a `30009:<pubkey_hex>:<d_tag>` coordinate into `(PublicKey, d_tag)`.
fn parse_badge_coordinate(coordinate: &str) -> Option<(PublicKey, String)> {
    let mut parts = coordinate.splitn(3, ':');
    let kind = parts.next()?.parse::<u16>().ok()?;
    let pubkey_hex = parts.next()?;
    let d_tag = parts.next()?;
    if kind != KIND_BADGE_DEFINITION || d_tag.is_empty() {
        return None;
    }
    let pk = PublicKey::from_hex(&pubkey_hex.to_ascii_lowercase()).ok()?;
    Some((pk, d_tag.to_string()))
}

/// DB-first batched fetch of badge definitions for a list of `30009:pk:d` coordinates.
///
/// Queries the local SDK database first, then sends ONE batched multi-filter
/// relay REQ for any missing definitions (eliminating N+1 sequential fetches).
pub async fn fetch_badges_by_coordinates_batch(
    coordinates: &[String],
) -> HashMap<String, BadgeDefinition> {
    let mut found: HashMap<String, BadgeDefinition> = HashMap::new();
    let mut parsed: Vec<(String, PublicKey, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for coord in coordinates {
        if !seen.insert(coord.clone()) {
            continue;
        }
        if let Some((pk, d_tag)) = parse_badge_coordinate(coord) {
            parsed.push((coord.clone(), pk, d_tag));
        }
    }
    if parsed.is_empty() {
        return found;
    }

    // 1. Local DB pass first
    if let Some(client) = nostr_client::get_client() {
        let authors: Vec<PublicKey> = parsed
            .iter()
            .map(|(_, pk, _)| *pk)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let ids: Vec<String> = parsed
            .iter()
            .map(|(_, _, d)| d.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let db_filter = Filter::new()
            .kind(Kind::BadgeDefinition)
            .authors(authors)
            .identifiers(ids);
        if let Ok(db_events) = client.database().query(db_filter).await {
            for ev in db_events {
                if let Ok(def) = parse_badge_definition(&ev) {
                    let replace = found
                        .get(&def.coordinate)
                        .map(|existing| def.created_at > existing.created_at)
                        .unwrap_or(true);
                    if replace {
                        found.insert(def.coordinate.clone(), def);
                    }
                }
            }
        }
    }

    // 2. Single batched relay fetch for any coordinates still missing
    let missing_filters: Vec<Filter> = parsed
        .into_iter()
        .filter(|(coord, _, _)| !found.contains_key(coord))
        .map(|(_, pk, d_tag)| {
            Filter::new()
                .kind(Kind::BadgeDefinition)
                .author(pk)
                .identifier(d_tag)
                .limit(1)
        })
        .collect();
    if !missing_filters.is_empty()
        && let Ok(events) = nostr_client::fetch(missing_filters, FetchProfile::Fast).await
    {
        for ev in events {
            if let Ok(def) = parse_badge_definition(&ev) {
                let replace = found
                    .get(&def.coordinate)
                    .map(|existing| def.created_at > existing.created_at)
                    .unwrap_or(true);
                if replace {
                    found.insert(def.coordinate.clone(), def);
                }
            }
        }
    }

    found
}

/// Extract deduplicated authentic awardees (`(pubkey_hex, awarded_at)`) from
/// a slice of raw kind-8 events for `definition_coordinate`.
pub(crate) fn extract_authentic_awardees(
    events: &[Event],
    definition_coordinate: &str,
) -> Vec<(String, u64)> {
    let mut by_pk: HashMap<String, u64> = HashMap::new();
    for ev in events {
        if !badge_award_is_authentic(ev) {
            continue;
        }
        if tag_value(ev, "a").as_deref() != Some(definition_coordinate) {
            continue;
        }
        let ts = ev.created_at.as_secs();
        for raw_pk in tag_values(ev, "p") {
            if let Ok(pk) = PublicKey::from_hex(&raw_pk.to_ascii_lowercase()) {
                let hex = pk.to_hex();
                let entry = by_pk.entry(hex).or_insert(ts);
                if ts > *entry {
                    *entry = ts;
                }
            }
        }
    }
    let mut out: Vec<(String, u64)> = by_pk.into_iter().collect();
    out.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// Fetch authentic badge holders (`(pubkey_hex, awarded_at)`) for a badge
/// definition coordinate (`30009:<issuer>:<d>`).
pub async fn fetch_badge_awardees(
    definition_coordinate: &str,
    limit: usize,
) -> Result<Vec<(String, u64)>, String> {
    let issuer = badge_definition_issuer(definition_coordinate)
        .ok_or_else(|| format!("Invalid badge coordinate: {definition_coordinate}"))?;
    let filter = Filter::new()
        .kind(Kind::BadgeAward)
        .author(issuer)
        .custom_tag(SingleLetterTag::LOWERCASE_A, definition_coordinate)
        .limit(limit);
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await?;
    Ok(extract_authentic_awardees(&events, definition_coordinate))
}

/// Award a badge (publish NIP-58 `kind 8` `Kind::BadgeAward`) to one or more
/// recipients. Only the badge's issuer may award it.
pub async fn award_badge(
    definition_coordinate: &str,
    recipients: Vec<PublicKey>,
) -> Result<String, String> {
    if !nostr_client::has_signer() {
        return Err("Sign in required to award badges".to_string());
    }
    let unique_recipients: Vec<PublicKey> = {
        let mut seen = HashSet::new();
        recipients
            .into_iter()
            .filter(|pk| seen.insert(*pk))
            .collect()
    };
    if unique_recipients.is_empty() {
        return Err("Select at least one recipient".to_string());
    }
    let (issuer, d_tag) = parse_badge_coordinate(definition_coordinate)
        .ok_or_else(|| format!("Invalid badge coordinate: {definition_coordinate}"))?;
    let our_pubkey = nostr_client::get_cached_pubkey()?;
    if our_pubkey != issuer {
        return Err("Only the badge creator can award this badge".to_string());
    }

    // Prefer SDK 0.45 typed `nostr::nips::nip58::BadgeAward::new` when the
    // definition event is available in the local DB; otherwise emit the exact
    // same canonical NIP-58 `Kind::BadgeAward` tags (`a` coordinate + `p` tags).
    use nostr::event::IntoEventBuilder;
    let mut builder_opt: Option<EventBuilder> = None;
    if let Some(client) = nostr_client::get_client() {
        let def_filter = Filter::new()
            .kind(Kind::BadgeDefinition)
            .author(issuer)
            .identifier(&d_tag)
            .limit(1);
        if let Ok(events) = client.database().query(def_filter).await
            && let Some(def_ev) = events.into_iter().max_by_key(|e| e.created_at)
            && let Ok(typed) =
                nostr::nips::nip58::BadgeAward::new(&def_ev, unique_recipients.clone())
        {
            builder_opt = Some(typed.into_event_builder());
        }
    }
    let builder = builder_opt.unwrap_or_else(|| {
        let coord = Coordinate::new(Kind::BadgeDefinition, issuer).identifier(d_tag);
        let tags: Vec<Tag> = std::iter::once(Tag::coordinate(coord, None))
            .chain(unique_recipients.into_iter().map(Tag::public_key))
            .collect();
        EventBuilder::new(Kind::BadgeAward, "").tags(tags)
    });

    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        QueueEventType::Other("badge".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to publish badge award: {e}"))?;
    Ok(event.id.to_hex())
}
/// Fetch profile badges for a user (accepted badges)
///
/// Only entries whose award proves them are returned ([`badge_award_proves`]):
/// an award that cannot be found, was not signed by the badge's issuer, or
/// does not name this user is not a badge, and is not displayed.
pub async fn fetch_profile_badges(pubkey: &str) -> Result<Vec<ProfileBadgeEntry>, String> {
    let pk = crate::utils::nips::nip19::parse_pubkey(pubkey)
        .ok_or_else(|| format!("Invalid pubkey: {pubkey}"))?;
    let events = fetch_profile_badges_events(&pk).await;
    let entries = newest_profile_badges_event(&events)
        .and_then(|event| parse_profile_badges(event).ok())
        .unwrap_or_default();
    Ok(verified_profile_badges(&pk, entries).await)
}
/// The newest of a user's Profile Badges events across both forms. NIP-58
/// says to treat the deprecated kind-30008 event as equivalent to kind
/// 10008, so the one with the latest `created_at` is the current list.
fn newest_profile_badges_event(events: &[Event]) -> Option<&Event> {
    events.iter().max_by_key(|event| event.created_at)
}
/// Whether an event is a Profile Badges event of either form. Kind 30008
/// also carries badge sets (NIP-51 sets with any other `d` tag), which are
/// not profile badges.
fn is_profile_badges_event(event: &Event) -> bool {
    if event.kind.as_u16() == KIND_PROFILE_BADGES {
        return true;
    }
    event.kind.as_u16() == KIND_PROFILE_BADGES_DEPRECATED
        && tag_value(event, "d").as_deref() == Some(PROFILE_BADGES_D_TAG)
}
/// A user's Profile Badges events in both forms, oldest first: the relays
/// and the local database merged, so a lagging copy cannot hide a newer
/// list. Both forms go out to the relays in one REQ.
async fn fetch_profile_badges_events(pubkey: &PublicKey) -> Vec<Event> {
    let filters = vec![
        Filter::new()
            .kind(Kind::from(KIND_PROFILE_BADGES))
            .author(*pubkey)
            .limit(1),
        Filter::new()
            .kind(Kind::from(KIND_PROFILE_BADGES_DEPRECATED))
            .author(*pubkey)
            .identifier(PROFILE_BADGES_D_TAG)
            .limit(1),
    ];
    let mut events: Vec<Event> = Vec::new();
    match nostr_client::fetch(filters, FetchProfile::Fast).await {
        Ok(found) => events.extend(found),
        Err(e) => log::warn!("Profile badges: relay fetch failed, using the local database: {}", e),
    }
    if let Some(client) = nostr_client::get_client() {
        let database_filter = Filter::new().author(*pubkey).kinds([
            Kind::from(KIND_PROFILE_BADGES),
            Kind::from(KIND_PROFILE_BADGES_DEPRECATED),
        ]);
        match client.database().query(database_filter).await {
            Ok(found) => events.extend(found.into_iter().filter(is_profile_badges_event)),
            Err(e) => log::debug!("Profile badges: database query failed: {}", e),
        }
    }
    events.sort_compact_by_key(|event| event.created_at);
    events
}
/// Keep only the profile-badge entries whose award proves them for
/// `profile` ([`badge_award_proves`]); every other entry is dropped.
pub async fn verified_profile_badges(
    profile: &PublicKey,
    entries: Vec<ProfileBadgeEntry>,
) -> Vec<ProfileBadgeEntry> {
    if entries.is_empty() {
        return entries;
    }
    let awards = fetch_badge_awards(&entries).await;
    entries
        .into_iter()
        .filter(|entry| match awards.get(&entry.award_event_id.to_ascii_lowercase()) {
            Some(award) if badge_award_proves(award, &entry.definition_coordinate, profile) => true,
            Some(_) => {
                log::warn!(
                    "Badge {}: award {} was not signed by the badge's issuer or does not name this profile; not displayed",
                    entry.definition_coordinate,
                    entry.award_event_id
                );
                false
            }
            None => {
                log::warn!(
                    "Badge {}: award {} could not be found; not displayed",
                    entry.definition_coordinate,
                    entry.award_event_id
                );
                false
            }
        })
        .collect()
}
/// The kind-8 award events a profile-badge list references, by id. Local
/// database first, then one REQ for the rest, then the single-event lookup
/// ladder for whatever is still missing.
async fn fetch_badge_awards(entries: &[ProfileBadgeEntry]) -> HashMap<String, Event> {
    let mut awards: HashMap<String, Event> = HashMap::new();
    let mut missing: Vec<EventId> = Vec::new();
    for entry in entries {
        match EventId::parse(&entry.award_event_id) {
            Ok(id) => missing.push(id),
            Err(_) => log::warn!("Profile badges: malformed award id {}", entry.award_event_id),
        }
    }
    // An empty `ids` filter matches every event: with nothing to look up,
    // there is nothing to find.
    if missing.is_empty() {
        return awards;
    }
    if let Some(client) = nostr_client::get_client() {
        let filter = Filter::new()
            .ids(missing.iter().copied())
            .kind(Kind::from(KIND_BADGE_AWARD));
        if let Ok(found) = client.database().query(filter).await {
            record_awards(&mut awards, &mut missing, found);
        }
    }
    if !missing.is_empty() {
        let filter = Filter::new()
            .ids(missing.iter().copied())
            .kind(Kind::from(KIND_BADGE_AWARD));
        match nostr_client::fetch(filter, FetchProfile::Fast).await {
            Ok(found) => record_awards(&mut awards, &mut missing, found),
            Err(e) => log::debug!("Badge awards: relay fetch failed: {}", e),
        }
    }
    if !missing.is_empty() {
        let lookups = missing.iter().map(|id| async move {
            nostr_client::fetch_event_by_id(&id.to_hex(), FetchProfile::Fast)
                .await
                .ok()
                .flatten()
                .map(|located| located.event)
        });
        let found = futures::future::join_all(lookups).await;
        record_awards(&mut awards, &mut missing, found.into_iter().flatten());
    }
    awards
}
/// Record found awards and drop their ids from `missing`.
fn record_awards(
    awards: &mut HashMap<String, Event>,
    missing: &mut Vec<EventId>,
    found: impl IntoIterator<Item = Event>,
) {
    for event in found {
        if event.kind.as_u16() != KIND_BADGE_AWARD {
            continue;
        }
        missing.retain(|id| *id != event.id);
        awards.insert(event.id.to_hex(), event);
    }
}
/// Fetch badge awards where the user is an awardee
///
/// Only awards that were signed by the badge's issuer and that list the user
/// in their `p` tags are returned. The relay's `#p` filter is checked again
/// because relays are untrusted.
pub async fn fetch_pending_badge_awards(pubkey: &str) -> Result<Vec<BadgeAward>, String> {
    let pk = crate::utils::nips::nip19::parse_pubkey(pubkey)
        .ok_or_else(|| format!("Invalid pubkey: {pubkey}"))?;
    let filter = Filter::new()
        .kind(Kind::BadgeAward)
        .pubkey(pk)
        .limit(100);
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await?;
    Ok(events
        .into_iter()
        .filter(|event| badge_award_recipient(event, &pk))
        .filter_map(|event| parse_badge_award(&event).ok())
        .collect())
}
/// Fetch badge definitions (for discovery) with optional author filter & `until` cursor.
pub async fn fetch_recent_badges_paginated(
    until: Option<u64>,
    authors: Option<Vec<PublicKey>>,
    limit: usize,
) -> Result<Vec<BadgeDefinition>, String> {
    let mut filter = Filter::new().kind(Kind::BadgeDefinition).limit(limit);
    if let Some(auth) = authors {
        if auth.is_empty() {
            return Ok(Vec::new());
        }
        filter = filter.authors(auth);
    }
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts.saturating_sub(1)));
    }
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await?;
    let mut by_coord: HashMap<String, BadgeDefinition> = HashMap::new();
    for ev in events {
        if let Ok(def) = parse_badge_definition(&ev) {
            let replace = by_coord
                .get(&def.coordinate)
                .map(|existing| def.created_at > existing.created_at)
                .unwrap_or(true);
            if replace {
                by_coord.insert(def.coordinate.clone(), def);
            }
        }
    }
    let mut list: Vec<BadgeDefinition> = by_coord.into_values().collect();
    list.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(list)
}

/// Fetch badge definitions created by a specific user
pub async fn fetch_badges_by_issuer(pubkey: &str) -> Result<Vec<BadgeDefinition>, String> {
    let pk = PublicKey::from_hex(pubkey)
        .or_else(|_| PublicKey::from_bech32(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::BadgeDefinition)
        .author(pk)
        .limit(100);
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await?;
    let mut by_coord: HashMap<String, BadgeDefinition> = HashMap::new();
    for ev in events {
        if let Ok(def) = parse_badge_definition(&ev) {
            let replace = by_coord
                .get(&def.coordinate)
                .map(|existing| def.created_at > existing.created_at)
                .unwrap_or(true);
            if replace {
                by_coord.insert(def.coordinate.clone(), def);
            }
        }
    }
    let mut list: Vec<BadgeDefinition> = by_coord.into_values().collect();
    list.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(list)
}
/// Create and publish a badge definition (kind 30009)
/// Parse a "WxH" dimension string into the SDK's ImageDimensions.
pub fn parse_dimensions(dims: &str) -> Option<nostr::nips::nip58::ImageDimensions> {
    let (width, height) = crate::utils::event::parse_dimensions(dims)?;
    Some(nostr::nips::nip58::ImageDimensions { width, height })
}

pub async fn create_badge_definition(
    badge_id: &str,
    name: Option<&str>,
    description: Option<&str>,
    image_url: Option<&str>,
    image_dimensions: Option<&str>,
    thumb_url: Option<&str>,
    thumb_dimensions: Option<&str>,
) -> Result<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !nostr_client::has_signer() {
        return Err("No signer available".to_string());
    }
    // SDK 0.45 ships a typed BadgeDefinition builder (IntoEventBuilder) that
    // emits the standardized NIP-58 tags (d, name, description, image, thumb).
    let mut badge = nostr::nips::nip58::BadgeDefinition::new(badge_id);
    if let Some(name) = name {
        badge = badge.name(name);
    }
    if let Some(description) = description {
        badge = badge.description(description);
    }
    if let Some(image) = image_url {
        let url = nostr::types::url::Url::parse(image)
            .map_err(|e| format!("Invalid image URL: {e}"))?;
        let dims = image_dimensions
            .and_then(crate::utils::nips::nip58::parse_dimensions);
        badge = badge.image(url, dims);
    }
    if let Some(thumb) = thumb_url {
        let url = nostr::types::url::Url::parse(thumb)
            .map_err(|e| format!("Invalid thumb URL: {e}"))?;
        let dims = thumb_dimensions
            .and_then(crate::utils::nips::nip58::parse_dimensions);
        badge = badge.thumbnail(url, dims);
    }
    use nostr::event::IntoEventBuilder;
    let builder = badge.into_event_builder();
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("badge".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    Ok(event_id)
}
/// What a write to the user's Profile Badges event starts from.
#[derive(Debug, Default)]
struct ProfileBadgesBase {
    /// Entries of the newest event across both forms.
    entries: Vec<ProfileBadgeEntry>,
    /// Entries to carry into the kind-10008 event: those of the deprecated
    /// kind-30008 event when it is the newest form. The write supersedes it
    /// with a kind-10008 event, so without this a user's badges would vanish
    /// at the migration.
    carry_over: Vec<ProfileBadgeEntry>,
    /// True when the newest list came from deprecated kind-30008 and any
    /// older kind-10008 `a`/`e` pairs should be replaced cleanly during migration.
    migrating_from_deprecated: bool,
}
impl ProfileBadgesBase {
    /// Derived from the user's Profile Badges events in both forms
    /// (see [`fetch_profile_badges_events`]).
    fn from_events(events: &[Event]) -> Self {
        let newest = newest_profile_badges_event(events);
        let entries = newest
            .and_then(|event| parse_profile_badges(event).ok())
            .unwrap_or_default();
        let migrating_from_deprecated = matches!(
            newest,
            Some(event) if event.kind.as_u16() == KIND_PROFILE_BADGES_DEPRECATED
        );
        let carry_over = if migrating_from_deprecated {
            entries.clone()
        } else {
            Vec::new()
        };
        Self {
            entries,
            carry_over,
            migrating_from_deprecated,
        }
    }
}
/// The change a write makes to the newest Profile Badges event, as data a
/// [`ListMutation`] is built from.
#[derive(Debug, Default, PartialEq)]
struct ProfileBadgesDelta {
    /// The `(a, e)` pairs to add.
    add: Vec<Tag>,
    /// On reject: the definition coordinate whose pairs are removed.
    remove_coordinate: Option<String>,
    /// On reject: the award ids that go with `remove_coordinate`.
    remove_awards: Vec<String>,
    /// When migrating from a newer kind-30008 over an older kind-10008, strip
    /// superseded kind-10008 `a`/`e` pairs before inserting the migrated pairs.
    replace_existing_pairs: bool,
}
impl ProfileBadgesDelta {
    /// Accepting adds the badge's pair, after the carried-over entries (if
    /// the deprecated form is the newest, the write migrates them).
    fn accept(base: &ProfileBadgesBase, definition_coordinate: &str, award_event_id: &str) -> Self {
        let accepted = ProfileBadgeEntry {
            definition_coordinate: normalize_badge_coordinate(definition_coordinate),
            award_event_id: award_event_id.to_ascii_lowercase(),
        };
        let mut add = badge_pairs(&base.carry_over);
        add.extend(badge_pairs(std::slice::from_ref(&accepted)));
        Self {
            add,
            remove_coordinate: None,
            remove_awards: Vec::new(),
            replace_existing_pairs: base.migrating_from_deprecated,
        }
    }
    /// Rejecting removes every pair of the badge (its `a` tag and the `e`
    /// tags of the awards listed for it) and keeps the rest, carrying the
    /// other deprecated entries over when the deprecated form is the newest.
    fn reject(base: &ProfileBadgesBase, definition_coordinate: &str) -> Self {
        let norm_coord = normalize_badge_coordinate(definition_coordinate);
        let kept: Vec<ProfileBadgeEntry> = base
            .carry_over
            .iter()
            .filter(|entry| normalize_badge_coordinate(&entry.definition_coordinate) != norm_coord)
            .cloned()
            .collect();
        Self {
            add: badge_pairs(&kept),
            remove_coordinate: Some(norm_coord.clone()),
            remove_awards: base
                .entries
                .iter()
                .filter(|entry| {
                    normalize_badge_coordinate(&entry.definition_coordinate) == norm_coord
                })
                .map(|entry| entry.award_event_id.to_ascii_lowercase())
                .collect(),
            replace_existing_pairs: base.migrating_from_deprecated,
        }
    }
    fn into_mutation(self) -> ListMutation {
        let mut mutation = ListMutation::add_all(self.add);
        if self.replace_existing_pairs {
            mutation = mutation.and_remove_where(is_profile_badge_pair_tag);
        } else if let Some(coordinate) = self.remove_coordinate {
            let award_ids: HashSet<String> = self.remove_awards.into_iter().collect();
            let removes_definition = move |tag: &Tag| {
                tag.kind() == "a"
                    && tag
                        .content()
                        .is_some_and(|c| normalize_badge_coordinate(c) == coordinate)
            };
            let removes_award = move |tag: &Tag| {
                tag.kind() == "e"
                    && tag
                        .content()
                        .is_some_and(|id| award_ids.contains(&id.to_ascii_lowercase()))
            };
            mutation = mutation
                .and_remove_where(removes_definition)
                .and_remove_where(removes_award);
        }
        mutation
    }
}
/// Apply a change to the user's kind-10008 Profile Badges event, on its
/// newest version, or say why nothing was published.
async fn publish_profile_badges_delta(delta: ProfileBadgesDelta) -> Result<String, String> {
    let published = publish_verified_replaceable(
        Kind::from(KIND_PROFILE_BADGES),
        None,
        delta.into_mutation(),
        QueueEventType::Other("badge".to_string()),
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(published.event_id.to_hex())
}
/// Accept a badge: add its `(a, e)` pair to the user's Profile Badges event.
///
/// The pair is written to the current kind-10008 event as a delta on its
/// newest version ([`publish_verified_replaceable`]), so nothing the user —
/// or another of their devices — put there is lost, and nothing is
/// published from an unverified copy of the list. A user who still has only
/// the deprecated kind-30008 event gets its entries carried over: that write
/// is the migration.
pub async fn accept_badge(
    definition_coordinate: &str,
    award_event_id: &str,
) -> Result<String, String> {
    if !nostr_client::has_signer() {
        return Err("No signer available".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()?;
    let base = ProfileBadgesBase::from_events(&fetch_profile_badges_events(&pubkey).await);
    let norm_coord = normalize_badge_coordinate(definition_coordinate);
    if base
        .entries
        .iter()
        .any(|entry| normalize_badge_coordinate(&entry.definition_coordinate) == norm_coord)
    {
        return Err("Badge already accepted".to_string());
    }
    publish_profile_badges_delta(ProfileBadgesDelta::accept(
        &base,
        definition_coordinate,
        award_event_id,
    ))
    .await
}
/// Reject/remove a badge from profile badges
///
/// Every `(a, e)` pair of the badge is removed from the newest kind-10008
/// event as a delta ([`publish_verified_replaceable`]); like
/// [`accept_badge`], the write carries a deprecated kind-30008 list over.
pub async fn reject_badge(definition_coordinate: &str) -> Result<String, String> {
    if !nostr_client::has_signer() {
        return Err("No signer available".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()?;
    let base = ProfileBadgesBase::from_events(&fetch_profile_badges_events(&pubkey).await);
    publish_profile_badges_delta(ProfileBadgesDelta::reject(&base, definition_coordinate)).await
}

/// True for NIP-58 `kind:10008` tags that belong to `(a 30009, e)` badge pairs
/// and should be replaced during reorder or deprecated-`30008` migration.
///
/// Preserves `kind:30008` Badge Set `a` tags (and any other non-`30009` `a` tags)
/// so reordering or migrating profile badges never wipes Badge Set references.
fn is_profile_badge_pair_tag(tag: &Tag) -> bool {
    match tag.kind() {
        "e" => true,
        "a" => tag
            .content()
            .is_some_and(|c| c.trim().starts_with("30009:")),
        _ => false,
    }
}

/// Build the `ListMutation` that reorders a user's `kind 10008` Profile Badges
/// `(a, e)` pairs into `ordered_entries` while preserving all non-badge tags
/// and `kind:30008` Badge Set `a` tags.
pub(crate) fn reorder_profile_badges_mutation(
    ordered_entries: &[ProfileBadgeEntry],
) -> ListMutation {
    let pairs = badge_pairs(ordered_entries);
    ListMutation::add_all(pairs).and_remove_where(is_profile_badge_pair_tag)
}

/// Merge a UI-supplied display order with existing remote Profile Badges pairs so
/// badges whose definitions failed to load (or were accepted on another device)
/// are never dropped during a reorder, while also carrying over kind-30008 entries.
pub(crate) fn merge_reorder_preserving_unloaded(
    ordered_entries: &[ProfileBadgeEntry],
    remote_entries: &[ProfileBadgeEntry],
) -> Vec<ProfileBadgeEntry> {
    let mut merged: Vec<ProfileBadgeEntry> = Vec::with_capacity(
        ordered_entries.len().max(remote_entries.len()),
    );
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for entry in ordered_entries.iter().chain(remote_entries.iter()) {
        let norm_coord = normalize_badge_coordinate(&entry.definition_coordinate);
        let norm_award = entry.award_event_id.to_ascii_lowercase();
        if seen.insert((norm_coord.clone(), norm_award.clone())) {
            merged.push(ProfileBadgeEntry {
                definition_coordinate: norm_coord,
                award_event_id: norm_award,
            });
        }
    }
    merged
}

/// Publish a new display priority order for the signed-in user's accepted
/// `kind 10008` Profile Badges via `publish_verified_replaceable`, preserving
/// any unloaded or remote badge pairs and cleanly migrating deprecated `30008` lists.
pub async fn reorder_profile_badges(
    ordered_entries: Vec<ProfileBadgeEntry>,
) -> Result<String, String> {
    if !nostr_client::has_signer() {
        return Err("No signer available".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()?;
    let base = ProfileBadgesBase::from_events(&fetch_profile_badges_events(&pubkey).await);
    let merged = merge_reorder_preserving_unloaded(&ordered_entries, &base.entries);
    let published = publish_verified_replaceable(
        Kind::from(KIND_PROFILE_BADGES),
        None,
        reorder_profile_badges_mutation(&merged),
        QueueEventType::Other("badge".to_string()),
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(published.event_id.to_hex())
}

const HIDDEN_BADGE_AWARDS_PREFIX: &str = "nostr_blue_hidden_badge_awards_";

/// Load the set of pending badge award event IDs the user chose to dismiss/hide.
pub fn get_hidden_pending_awards(pubkey_hex: &str) -> HashSet<String> {
    let key = format!("{HIDDEN_BADGE_AWARDS_PREFIX}{pubkey_hex}");
    crate::platform::storage::get::<Vec<String>>(&key)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// Persist dismissal of a pending badge award event ID so it does not reappear.
pub fn hide_pending_award(pubkey_hex: &str, award_event_id: &str) {
    let key = format!("{HIDDEN_BADGE_AWARDS_PREFIX}{pubkey_hex}");
    let mut list: Vec<String> = crate::platform::storage::get::<Vec<String>>(&key).unwrap_or_default();
    if !list.iter().any(|id| id == award_event_id) {
        list.push(award_event_id.to_string());
        let _ = crate::platform::storage::set(&key, &list);
    }
}
/// Get tag value and optional dimensions (for image/thumb tags)
fn get_tag_with_dimensions(event: &Event, tag_name: &str) -> (Option<String>, Option<String>) {
    let Some(slice) = first_tag(&event.tags, tag_name).map(|t| t.as_slice()) else {
        return (None, None);
    };
    (slice.get(1).cloned(), slice.get(2).cloned())
}
#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    #[test]
    fn test_build_badge_naddr() {
        let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let badge_id = "bravery";
        let naddr = build_badge_naddr(pubkey, badge_id);
        assert!(naddr.is_some());
        assert!(naddr.unwrap().starts_with("naddr1"));
    }
    #[test]
    fn test_parse_badge_naddr() {
        let pubkey = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let badge_id = "bravery";
        let naddr = build_badge_naddr(pubkey, badge_id).unwrap();
        let (parsed_pubkey, parsed_id) = parse_badge_naddr(&naddr).unwrap();
        assert_eq!(parsed_pubkey, pubkey);
        assert_eq!(parsed_id, badge_id);
    }

    /// A signed event of `kind` with `tags`, created at `at`.
    fn signed(keys: &Keys, kind: u16, tags: Vec<Tag>, at: u64) -> Event {
        EventBuilder::new(Kind::from(kind), "")
            .tags(tags)
            .custom_created_at(Timestamp::from(at))
            .finalize(keys)
            .unwrap()
    }
    /// The badge definition coordinate of `id` issued by `issuer`.
    fn coordinate(issuer: &PublicKey, id: &str) -> String {
        format!("{}:{}:{}", KIND_BADGE_DEFINITION, issuer.to_hex(), id)
    }
    /// A kind-8 award of badge `a` to `awardees`, signed by `keys`.
    fn award(keys: &Keys, a: &str, awardees: &[PublicKey]) -> Event {
        let mut tags = vec![Tag::parse(["a", a]).unwrap()];
        tags.extend(awardees.iter().copied().map(Tag::public_key));
        signed(keys, KIND_BADGE_AWARD, tags, 1)
    }
    /// Profile-badge entries from `(definition coordinate, award id)` pairs.
    fn entries(pairs: &[(&str, &str)]) -> Vec<ProfileBadgeEntry> {
        pairs
            .iter()
            .map(|(a, e)| ProfileBadgeEntry {
                definition_coordinate: a.to_string(),
                award_event_id: e.to_string(),
            })
            .collect()
    }
    /// A Profile Badges event of either form listing `pairs`, created at `at`.
    fn profile_badges(keys: &Keys, kind: u16, pairs: &[(&str, &str)], at: u64) -> Event {
        let mut tags = Vec::new();
        if kind == KIND_PROFILE_BADGES_DEPRECATED {
            tags.push(Tag::identifier(PROFILE_BADGES_D_TAG));
        }
        tags.extend(badge_pairs(&entries(pairs)));
        signed(keys, kind, tags, at)
    }

    #[test]
    fn an_award_signed_by_the_badge_issuer_is_authentic() {
        let issuer = Keys::generate();
        let alice = Keys::generate().public_key();
        let bravery = coordinate(&issuer.public_key(), "bravery");
        let event = award(&issuer, &bravery, &[alice]);
        assert!(badge_award_is_authentic(&event));
        assert_eq!(badge_definition_issuer(&bravery), Some(issuer.public_key()));
        assert!(badge_award_proves(&event, &bravery, &alice));
        let parsed = parse_badge_award(&event).unwrap();
        assert_eq!(parsed.issuer, issuer.public_key().to_hex());
        assert_eq!(parsed.definition_coordinate, bravery);
        assert_eq!(parsed.awardees, vec![alice.to_hex()]);
    }

    #[test]
    fn an_award_signed_by_anyone_else_is_a_forgery() {
        let (issuer, mallory, alice) = (Keys::generate(), Keys::generate(), Keys::generate());
        let bravery = coordinate(&issuer.public_key(), "bravery");
        // Names the real badge and a real recipient; only the signer is wrong.
        let forged = award(&mallory, &bravery, &[alice.public_key()]);
        assert!(badge_award_recipient(&forged, &alice.public_key()));
        assert!(!badge_award_is_authentic(&forged));
        assert!(!badge_award_proves(&forged, &bravery, &alice.public_key()));
        // Parsing refuses it, so callers that skip failed parses never see it.
        assert!(parse_badge_award(&forged).is_err());
    }

    #[test]
    fn an_award_claiming_the_issuer_pubkey_without_their_signature_is_a_forgery() {
        let (issuer, mallory) = (Keys::generate(), Keys::generate());
        let bravery = coordinate(&issuer.public_key(), "bravery");
        // Signed by someone else, then relabelled with the issuer's pubkey:
        // the pubkey matches the badge, the signature does not.
        let mut forged = award(&mallory, &bravery, &[Keys::generate().public_key()]);
        forged.pubkey = issuer.public_key();
        assert_eq!(badge_definition_issuer(&bravery), Some(forged.pubkey));
        assert!(!badge_award_is_authentic(&forged));
    }

    #[test]
    fn an_award_with_a_malformed_definition_is_a_forgery() {
        let issuer = Keys::generate();
        let pk = issuer.public_key().to_hex();
        let truncated = &pk[..62];
        let awardees = [Keys::generate().public_key()];
        let malformed = [
            format!("{KIND_BADGE_DEFINITION}:{pk}"), // no d tag
            format!("{KIND_BADGE_DEFINITION}:{pk}:"), // empty d tag
            format!("{KIND_BADGE_DEFINITION}:not-a-pubkey:bravery"),
            format!("{KIND_BADGE_DEFINITION}:{truncated}:bravery"), // truncated pubkey
            format!("{}:{pk}:bravery", KIND_BADGE_DEFINITION + 1), // not a badge definition
            String::new(),
            "bravery".to_string(),
        ];
        for a in malformed {
            let event = award(&issuer, &a, &awardees);
            assert_eq!(badge_definition_issuer(&a), None, "{a}");
            assert!(!badge_award_is_authentic(&event), "{a}");
            assert!(parse_badge_award(&event).is_err(), "{a}");
        }
    }

    #[test]
    fn the_issuer_pubkey_is_matched_case_insensitively() {
        let issuer = Keys::generate();
        let pk = issuer.public_key().to_hex();
        let upper = format!("{KIND_BADGE_DEFINITION}:{}:bravery", pk.to_uppercase());
        let event = award(&issuer, &upper, &[Keys::generate().public_key()]);
        assert_eq!(badge_definition_issuer(&upper), Some(issuer.public_key()));
        assert!(badge_award_is_authentic(&event));
    }

    #[test]
    fn only_an_awardee_counts_as_recipient() {
        let (issuer, alice, bob) = (Keys::generate(), Keys::generate(), Keys::generate());
        let bravery = coordinate(&issuer.public_key(), "bravery");
        let event = award(&issuer, &bravery, &[alice.public_key()]);
        assert!(badge_award_recipient(&event, &alice.public_key()));
        assert!(!badge_award_recipient(&event, &bob.public_key()));
        assert!(!badge_award_recipient(&event, &issuer.public_key()));
        // `p` tag pubkeys are matched case-insensitively too.
        let tags = vec![
            Tag::parse(["a", bravery.as_str()]).unwrap(),
            Tag::custom("p", [alice.public_key().to_hex().to_uppercase()]),
        ];
        let upper = signed(&issuer, KIND_BADGE_AWARD, tags, 1);
        assert!(badge_award_recipient(&upper, &alice.public_key()));
    }

    #[test]
    fn an_award_proves_only_the_badge_it_names() {
        let (issuer, alice) = (Keys::generate(), Keys::generate());
        let bravery = coordinate(&issuer.public_key(), "bravery");
        let honor = coordinate(&issuer.public_key(), "honor");
        let event = award(&issuer, &bravery, &[alice.public_key()]);
        assert!(badge_award_proves(&event, &bravery, &alice.public_key()));
        // A genuine award for another badge of the same issuer proves nothing
        // about this one, and the issuer is not the awardee.
        assert!(!badge_award_proves(&event, &honor, &alice.public_key()));
        assert!(!badge_award_proves(&event, &bravery, &issuer.public_key()));
    }

    #[test]
    fn profile_badges_parse_from_both_forms() {
        let keys = Keys::generate();
        let pairs = [("30009:a:bravery", "11"), ("30009:a:honor", "22")];
        let current = profile_badges(&keys, KIND_PROFILE_BADGES, &pairs, 20);
        let deprecated = profile_badges(&keys, KIND_PROFILE_BADGES_DEPRECATED, &pairs, 10);
        assert_eq!(parse_profile_badges(&current).unwrap(), entries(&pairs));
        assert_eq!(parse_profile_badges(&deprecated).unwrap(), entries(&pairs));
        assert!(is_profile_badges_event(&current));
        assert!(is_profile_badges_event(&deprecated));

        // A kind-30008 badge set (any other `d`) is not a profile badges event.
        let set = signed(
            &keys,
            KIND_PROFILE_BADGES_DEPRECATED,
            vec![Tag::identifier("my-set")],
            10,
        );
        assert!(parse_profile_badges(&set).is_err());
        assert!(!is_profile_badges_event(&set));
        // Nor is any other kind.
        let other = signed(&keys, 30000, Vec::new(), 10);
        assert!(parse_profile_badges(&other).is_err());
        assert!(!is_profile_badges_event(&other));
    }

    #[test]
    fn the_newest_profile_badges_event_wins_across_both_forms() {
        let keys = Keys::generate();
        let old = [("30009:a:bravery", "11")];
        let new = [("30009:a:honor", "22")];
        let deprecated = profile_badges(&keys, KIND_PROFILE_BADGES_DEPRECATED, &old, 10);

        // Current form newer: it is the list, and there is nothing to carry over.
        let current = profile_badges(&keys, KIND_PROFILE_BADGES, &new, 20);
        let base = ProfileBadgesBase::from_events(&[deprecated.clone(), current.clone()]);
        assert_eq!(base.entries, entries(&new));
        assert!(base.carry_over.is_empty());

        // Deprecated form newer: it is the list, and its entries are carried
        // into the kind-10008 event that replaces it.
        let stale = profile_badges(&keys, KIND_PROFILE_BADGES, &new, 5);
        let base = ProfileBadgesBase::from_events(&[deprecated.clone(), stale]);
        assert_eq!(base.entries, entries(&old));
        assert_eq!(base.carry_over, entries(&old));

        // No event at all.
        let base = ProfileBadgesBase::from_events(&[]);
        assert!(base.entries.is_empty());
        assert!(base.carry_over.is_empty());
    }

    #[test]
    fn accepting_adds_the_pair_and_carries_a_deprecated_list_over() {
        let keys = Keys::generate();
        let kept = ("30009:a:bravery", "11");
        let accepted = ("30009:a:honor", "22");

        // Only the deprecated form exists: its entries precede the new pair.
        let deprecated = profile_badges(&keys, KIND_PROFILE_BADGES_DEPRECATED, &[kept], 10);
        let base = ProfileBadgesBase::from_events(&[deprecated]);
        let delta = ProfileBadgesDelta::accept(&base, accepted.0, accepted.1);
        assert_eq!(delta.add, badge_pairs(&entries(&[kept, accepted])));
        assert_eq!(delta.remove_coordinate, None);
        assert!(delta.remove_awards.is_empty());

        // On the current form, only the accepted pair is added.
        let current = profile_badges(&keys, KIND_PROFILE_BADGES, &[kept], 20);
        let base = ProfileBadgesBase::from_events(&[current]);
        let delta = ProfileBadgesDelta::accept(&base, accepted.0, accepted.1);
        assert_eq!(delta.add, badge_pairs(&entries(&[accepted])));
        assert_eq!(delta.remove_coordinate, None);
    }

    #[test]
    fn rejecting_removes_every_pair_of_the_badge_and_keeps_the_rest() {
        let keys = Keys::generate();
        let (bravery, honor) = ("30009:a:bravery", "30009:a:honor");
        let (first, second) = ("11", "22");
        let pairs = [(bravery, first), (honor, "33"), (bravery, second)];

        let current = profile_badges(&keys, KIND_PROFILE_BADGES, &pairs, 20);
        let base = ProfileBadgesBase::from_events(&[current]);
        let delta = ProfileBadgesDelta::reject(&base, bravery);
        assert!(delta.add.is_empty());
        assert_eq!(delta.remove_coordinate, Some(bravery.to_string()));
        assert_eq!(delta.remove_awards, vec![first, second]);

        // From the deprecated form, the other entries are carried over.
        let deprecated = profile_badges(&keys, KIND_PROFILE_BADGES_DEPRECATED, &pairs, 10);
        let base = ProfileBadgesBase::from_events(&[deprecated]);
        let delta = ProfileBadgesDelta::reject(&base, bravery);
        assert_eq!(delta.add, badge_pairs(&entries(&[(honor, "33")])));
        assert_eq!(delta.remove_awards, vec![first, second]);
    }

    #[test]
    fn reorder_profile_badges_preserves_order_and_replaces_all_pairs() {
        let keys = Keys::generate();
        let a = ("30009:a:alpha", "11");
        let b = ("30009:a:beta", "22");
        let c = ("30009:a:gamma", "33");
        let mut tags = badge_pairs(&entries(&[a, b, c]));
        tags.push(Tag::hashtag("keep-me"));
        let existing = signed(&keys, KIND_PROFILE_BADGES, tags, 20);

        let reordered = entries(&[c, a, b]);
        let mutation = reorder_profile_badges_mutation(&reordered);
        let (next_tags, _, changed) = crate::stores::replaceable_publish::apply_mutation(
            Some(&existing),
            &mutation,
            None,
        );
        assert!(changed);
        assert!(next_tags.contains(&Tag::hashtag("keep-me")));
        let next_event = signed(&keys, KIND_PROFILE_BADGES, next_tags, 21);
        let parsed = parse_profile_badges(&next_event).unwrap();
        assert_eq!(parsed, reordered);
    }

    #[test]
    fn reorder_and_migration_preserve_kind_30008_badge_set_a_tags() {
        let keys = Keys::generate();
        let pk = keys.public_key().to_hex();
        let badge_set_a = Tag::parse([
            "a",
            &format!("30008:{pk}:favorites"),
            "wss://relay.example",
        ])
        .unwrap();
        let badge_set_a2 = Tag::parse(["a", &format!("30008:{pk}:work")]).unwrap();
        let alpha = ("30009:a:alpha", "11");
        let beta = ("30009:a:beta", "22");
        let gamma = ("30009:a:gamma", "33");

        // 1. Reordering kind:10008 preserves kind:30008 Badge Set `a` tags (with relay hints).
        let mut tags = vec![badge_set_a.clone()];
        tags.extend(badge_pairs(&entries(&[alpha, beta])));
        tags.push(badge_set_a2.clone());
        let existing_10008 = signed(&keys, KIND_PROFILE_BADGES, tags, 20);

        let reordered = entries(&[beta, alpha]);
        let mutation = reorder_profile_badges_mutation(&reordered);
        let (next_tags, _, changed) = crate::stores::replaceable_publish::apply_mutation(
            Some(&existing_10008),
            &mutation,
            None,
        );
        assert!(changed);
        assert!(
            next_tags.contains(&badge_set_a),
            "reorder must preserve 30008 Badge Set `a` tag with relay hint"
        );
        assert!(
            next_tags.contains(&badge_set_a2),
            "reorder must preserve 30008 Badge Set `a` tag"
        );
        let next_event = signed(&keys, KIND_PROFILE_BADGES, next_tags, 21);
        assert_eq!(parse_profile_badges(&next_event).unwrap(), reordered);

        // 2. Migrating from newer deprecated kind:30008 over older kind:10008 preserves
        //    existing kind:30008 Badge Set `a` tags on the kind:10008 base event.
        let deprecated = profile_badges(&keys, KIND_PROFILE_BADGES_DEPRECATED, &[alpha], 30);
        let base = ProfileBadgesBase::from_events(&[existing_10008.clone(), deprecated]);
        assert!(base.migrating_from_deprecated);
        let migrate_mutation = ProfileBadgesDelta::accept(&base, gamma.0, gamma.1).into_mutation();
        let (migrated_tags, _, migrated_changed) =
            crate::stores::replaceable_publish::apply_mutation(
                Some(&existing_10008),
                &migrate_mutation,
                None,
            );
        assert!(migrated_changed);
        assert!(
            migrated_tags.contains(&badge_set_a),
            "migration must preserve 30008 Badge Set `a` tag with relay hint"
        );
        assert!(
            migrated_tags.contains(&badge_set_a2),
            "migration must preserve 30008 Badge Set `a` tag"
        );
        let migrated_event = signed(&keys, KIND_PROFILE_BADGES, migrated_tags, 31);
        assert_eq!(
            parse_profile_badges(&migrated_event).unwrap(),
            entries(&[alpha, gamma])
        );
    }

    #[test]
    fn extract_authentic_awardees_rejects_forged_non_issuer_awards() {
        let issuer = Keys::generate();
        let forger = Keys::generate();
        let recipient_a = Keys::generate();
        let recipient_b = Keys::generate();
        let recipient_forged = Keys::generate();
        let coord = coordinate(&issuer.public_key(), "founder");

        let authentic_award = award(
            &issuer,
            &coord,
            &[recipient_a.public_key(), recipient_b.public_key()],
        );
        let forged_award = award(&forger, &coord, &[recipient_forged.public_key()]);

        let holders: Vec<String> =
            extract_authentic_awardees(&[authentic_award, forged_award], &coord)
                .into_iter()
                .map(|(pk, _)| pk)
                .collect();
        assert_eq!(holders.len(), 2);
        assert!(holders.contains(&recipient_a.public_key().to_hex()));
        assert!(holders.contains(&recipient_b.public_key().to_hex()));
        assert!(!holders.contains(&recipient_forged.public_key().to_hex()));
    }

    #[test]
    fn parse_badge_coordinate_validates_kind_and_identifier() {
        let pk = Keys::generate().public_key().to_hex();
        let valid = format!("30009:{pk}:builder-2026");
        let parsed = parse_badge_coordinate(&valid).expect("valid coordinate");
        assert_eq!(parsed.0.to_hex(), pk);
        assert_eq!(parsed.1, "builder-2026");

        assert!(parse_badge_coordinate(&format!("30023:{pk}:wrong-kind")).is_none());
        assert!(parse_badge_coordinate(&format!("30009:{pk}:")).is_none());
        assert!(parse_badge_coordinate("30009:nothex:id").is_none());
    }
}
