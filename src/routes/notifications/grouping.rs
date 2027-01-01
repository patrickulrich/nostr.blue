//! Pure notification bundling & type-filter slicing logic:
//!
//! Groups bursts of reactions, reposts, zaps, and nutzaps targeting the same
//! post on the same **local** calendar day into a single [`UnifiedMultiSet`]
//! (chunked at [`MAX_GROUP_ACTORS`] actors per sub-bucket), eliminating repeated
//! target-post previews when a note receives mixed engagement.
//!
//! When a type filter (`Reactions`, `Reposts`, `Zaps`) is active,
//! [`slice_display_items_by_filter`] cleanly slices each [`UnifiedMultiSet`] to
//! only its matching sub-bucket and re-sorts by the newest matching timestamp.

use nostrblue_protocol::CompactSortExt;
use super::loader::{extract_zap_amount, get_event_id, get_timestamp};
use super::{NotificationFilter, NotificationType};
use crate::utils::nips::dip03;
use nostr_sdk::prelude::Event as NostrEvent;
use nostrblue_protocol::notification_policy::local_epoch_day;
use std::collections::{BTreeMap, HashSet};

/// Maximum actors per bundled sub-bucket before rolling into a second card.
pub const MAX_GROUP_ACTORS: usize = 30;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActorSummary {
    /// Hex pubkey of the actor (empty for anonymous zaps).
    pub pubkey: String,
    pub emoji: Option<String>,
    pub custom_emoji_url: Option<String>,
    pub zap_sats: Option<u64>,
    pub is_nutzap: bool,
    pub created_at: u64,
}

/// Unified per-`(target_event_id, local_day)` activity bundle combining zaps,
/// nutzaps, reposts, and reactions (or calendar RSVPs) under one target preview.
#[derive(Clone, Debug, PartialEq)]
pub struct UnifiedMultiSet {
    pub key: String,
    pub target_event_id: String,
    pub local_day: i64,
    pub latest_timestamp: u64,
    pub total_zap_sats: u64,
    pub zaps: Vec<ActorSummary>,
    pub reposts: Vec<ActorSummary>,
    pub reactions: Vec<ActorSummary>,
    pub rsvps: Vec<ActorSummary>,
    pub is_calendar_rsvp: bool,
}

impl UnifiedMultiSet {
    pub fn total_actor_count(&self) -> usize {
        self.zaps.len() + self.reposts.len() + self.reactions.len() + self.rsvps.len()
    }

    /// Recompute `latest_timestamp` across surviving sub-buckets after type slicing.
    pub fn recompute_latest_timestamp(&mut self) {
        self.latest_timestamp = self
            .zaps
            .iter()
            .chain(self.reposts.iter())
            .chain(self.reactions.iter())
            .chain(self.rsvps.iter())
            .map(|a| a.created_at)
            .max()
            .unwrap_or(0);
    }

    /// Distinct actor pubkeys (up to `limit`, ordered zaps → reposts → reactions → rsvps).
    pub fn unique_actors(&self, limit: usize) -> Vec<ActorSummary> {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(limit.min(self.total_actor_count()));
        for actor in self
            .zaps
            .iter()
            .chain(self.reposts.iter())
            .chain(self.reactions.iter())
            .chain(self.rsvps.iter())
        {
            if actor.pubkey.is_empty() || seen.insert(actor.pubkey.clone()) {
                out.push(actor.clone());
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileZapGroup {
    pub key: String,
    pub local_day: i64,
    pub latest_timestamp: u64,
    pub total_zap_sats: u64,
    pub actors: Vec<ActorSummary>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NotificationDisplayItem {
    Single(NotificationType),
    UnifiedSet(UnifiedMultiSet),
    ProfileZapSet(ProfileZapGroup),
}

impl NotificationDisplayItem {
    pub fn key(&self) -> String {
        match self {
            Self::Single(n) => format!("single-{}", get_event_id(n)),
            Self::UnifiedSet(m) => m.key.clone(),
            Self::ProfileZapSet(p) => p.key.clone(),
        }
    }

    pub fn latest_timestamp(&self) -> u64 {
        match self {
            Self::Single(n) => get_timestamp(n),
            Self::UnifiedSet(m) => m.latest_timestamp,
            Self::ProfileZapSet(p) => p.latest_timestamp,
        }
    }

    /// Representative actor pubkey (for WoT/report checks when single).
    pub fn primary_author_pubkey(&self) -> Option<String> {
        match self {
            Self::Single(n) => super::loader::extract_actor_pubkey(n),
            Self::UnifiedSet(m) => m
                .unique_actors(1)
                .into_iter()
                .next()
                .map(|a| a.pubkey)
                .filter(|pk| !pk.is_empty()),
            Self::ProfileZapSet(p) => p
                .actors
                .first()
                .map(|a| a.pubkey.clone())
                .filter(|pk| !pk.is_empty()),
        }
    }

    /// True if this item represents a verified zap (exempt from outside-network collapsing).
    /// Unverified NIP-61 Nutzaps remain subject to WoT collapsing.
    pub fn is_zap_item(&self) -> bool {
        match self {
            Self::Single(
                NotificationType::Zap(_)
                | NotificationType::Bolt12Zap(_)
                | NotificationType::OnchainZap(_),
            ) => true,
            #[cfg(feature = "scruple")]
            Self::Single(NotificationType::ScrupleTip(_)) => true,
            #[cfg(feature = "bch")]
            Self::Single(NotificationType::BchTip(_)) => true,
            #[cfg(feature = "cashu")]
            Self::Single(NotificationType::Nutzap(ev)) => {
                super::loader::extract_nutzap_amount(ev).is_some()
            }
            Self::UnifiedSet(m) => m.total_zap_sats > 0,
            Self::ProfileZapSet(p) => p.total_zap_sats > 0,
            _ => false,
        }
    }
}

fn first_e_tag_hex(event: &NostrEvent) -> Option<String> {
    event
        .tags
        .iter()
        .find(|tag| tag.kind() == "e")
        .and_then(|tag| tag.content())
        .filter(|id| nostr::event::EventId::from_hex(id).is_ok())
        .map(|s| s.to_ascii_lowercase())
}

pub(super) fn extract_reaction_emoji(event: &NostrEvent) -> (String, Option<String>) {
    let custom_url = if event.content.starts_with(':') && event.content.ends_with(':') {
        let shortcode = event.content.trim_matches(':');
        event.tags.iter().find_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(|k| k == "emoji").unwrap_or(false)
                && slice.get(1).map(|s| s == shortcode).unwrap_or(false)
            {
                slice.get(2).cloned()
            } else {
                None
            }
        })
    } else {
        None
    };
    let emoji = if event.content.is_empty() || event.content == "+" {
        "Like".to_string()
    } else if event.content == "-" {
        "Dislike".to_string()
    } else {
        event.content.clone()
    };
    (emoji, custom_url)
}

fn extract_zap_actor_and_private(event: &NostrEvent) -> (String, bool) {
    let req = dip03::parse_description_event(event);
    let anon = req
        .as_ref()
        .map(dip03::classify_anon)
        .unwrap_or(dip03::AnonKind::None);
    match anon {
        dip03::AnonKind::Private(_) => (String::new(), true),
        dip03::AnonKind::Anonymous => (String::new(), false),
        dip03::AnonKind::None => {
            let sender = req.map(|r| r.pubkey.to_hex()).unwrap_or_default();
            (sender, false)
        }
    }
}

/// Group raw notifications into display items (`Single`, `UnifiedSet`, or `ProfileZapSet`),
/// bucketed by local calendar day (`tz_offset_secs`) and sorted newest-first.
pub fn group_notifications(
    items: &[NotificationType],
    my_pubkey: Option<&nostr::key::PublicKey>,
    tz_offset_secs: i32,
    group_bursts: bool,
) -> Vec<NotificationDisplayItem> {
    if !group_bursts {
        let mut singles: Vec<NotificationDisplayItem> = items
            .iter()
            .cloned()
            .map(NotificationDisplayItem::Single)
            .collect();
        singles.sort_compact_by_key(|item| std::cmp::Reverse(item.latest_timestamp()));
        return singles;
    }

    let mut output: Vec<NotificationDisplayItem> = Vec::with_capacity(items.len());
    let mut seen_bolt12_hashes: HashSet<String> = HashSet::new();
    let mut seen_onchain_txids: HashSet<String> = HashSet::new();
    #[cfg(feature = "bch")]
    let mut seen_bch_txids: HashSet<String> = HashSet::new();
    // `(target_event_id, local_day)` -> mixed reactions, reposts, zaps, nutzaps
    let mut target_buckets: BTreeMap<(String, i64), Vec<NotificationType>> = BTreeMap::new();
    // `(calendar_coordinate, local_day)` -> calendar RSVPs
    let mut rsvp_buckets: BTreeMap<(String, i64), Vec<NotificationType>> = BTreeMap::new();
    // `local_day` -> profile-level zap/nutzap events (no `e` tag)
    let mut profile_zap_buckets: BTreeMap<i64, Vec<NotificationType>> = BTreeMap::new();

    for item in items {
        match item {
            NotificationType::Mention(_)
            | NotificationType::Reply(_)
            | NotificationType::Quote(_)
            | NotificationType::BadgeAward(_)
            | NotificationType::Highlight(_)
            | NotificationType::WikiMergeRequest(_)
            | NotificationType::AttestationRequest(_)
            | NotificationType::EventInvite(_)
            | NotificationType::EventUpdate(_) => {
                output.push(NotificationDisplayItem::Single(item.clone()));
            }
            #[cfg(feature = "scruple")]
            NotificationType::ScrupleTip(_) => {
                output.push(NotificationDisplayItem::Single(item.clone()));
            }
            NotificationType::Bolt12Zap(ev) => {
                let Some(verified) =
                    nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(ev).ok()
                else {
                    continue;
                };
                if let Some(pk) = my_pubkey
                    && !verified.recipient_pubkey.eq_ignore_ascii_case(&pk.to_hex())
                {
                    continue;
                }
                if seen_bolt12_hashes.insert(verified.payment_hash_hex.to_ascii_lowercase()) {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                }
            }
            NotificationType::OnchainZap(ev) => {
                let dedup_key = nostrblue_protocol::nips::nip_bc::parse_onchain_zap_event(ev)
                    .map(|p| p.txid.to_ascii_lowercase())
                    .unwrap_or_else(|_| ev.id.to_hex());
                if seen_onchain_txids.insert(dedup_key) {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                }
            }
            #[cfg(feature = "bch")]
            NotificationType::BchTip(ev) => {
                // Deduplicate dual-published `kind:9323` + legacy `kind:9735` `#bch-tip`
                // sharing the same on-chain txid so the user sees one clean notification.
                let dedup_key = nostrblue_protocol::bch_tips::parse_bch_tip_event(ev)
                    .map(|p| p.txid.to_ascii_lowercase())
                    .unwrap_or_else(|_| ev.id.to_hex());
                if seen_bch_txids.insert(dedup_key) {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                }
            }
            NotificationType::EventRsvp(ev) => {
                if let Ok(rsvp) = crate::utils::nip52::parse_calendar_rsvp(ev)
                    && !rsvp.event_coordinate.is_empty()
                {
                    let day = local_epoch_day(ev.created_at.as_secs(), tz_offset_secs);
                    rsvp_buckets
                        .entry((rsvp.event_coordinate, day))
                        .or_default()
                        .push(item.clone());
                } else {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                }
            }
            NotificationType::Reaction(ev) | NotificationType::Repost(ev) => {
                if let Some(target_id) = first_e_tag_hex(ev) {
                    let day = local_epoch_day(ev.created_at.as_secs(), tz_offset_secs);
                    target_buckets
                        .entry((target_id, day))
                        .or_default()
                        .push(item.clone());
                } else {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                }
            }
            NotificationType::Zap(ev) => {
                // Fail closed: exclude unverified/forged `kind 9735` zap receipts from both single and grouped sets.
                let Some(pk) = my_pubkey else {
                    continue;
                };
                if crate::services::aggregation::verified_zap_for_profile(ev, pk).is_none() {
                    continue;
                }
                let (_, is_private) = extract_zap_actor_and_private(ev);
                if is_private {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                    continue;
                }
                let day = local_epoch_day(ev.created_at.as_secs(), tz_offset_secs);
                if let Some(target_id) = first_e_tag_hex(ev) {
                    target_buckets
                        .entry((target_id, day))
                        .or_default()
                        .push(item.clone());
                } else {
                    profile_zap_buckets.entry(day).or_default().push(item.clone());
                }
            }
            #[cfg(feature = "cashu")]
            NotificationType::Nutzap(ev) => {
                let day = local_epoch_day(ev.created_at.as_secs(), tz_offset_secs);
                if let Some(target_id) = first_e_tag_hex(ev) {
                    target_buckets
                        .entry((target_id, day))
                        .or_default()
                        .push(item.clone());
                } else {
                    profile_zap_buckets.entry(day).or_default().push(item.clone());
                }
            }
        }
    }

    // Emit unified target buckets (chunked at MAX_GROUP_ACTORS total items per card).
    for ((target_event_id, local_day), mut bucket) in target_buckets {
        bucket.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
        for (chunk_idx, chunk) in bucket.chunks(MAX_GROUP_ACTORS).enumerate() {
            if chunk.len() == 1 {
                output.push(NotificationDisplayItem::Single(chunk[0].clone()));
                continue;
            }
            let latest_timestamp = chunk.iter().map(get_timestamp).max().unwrap_or(0);
            let mut total_zap_sats = 0u64;
            let mut zaps = Vec::new();
            let mut reposts = Vec::new();
            let mut reactions = Vec::new();
            let mut seen_react = HashSet::new();
            let mut seen_repost = HashSet::new();
            let mut seen_zap = HashSet::new();

            for entry in chunk {
                match entry {
                    NotificationType::Reaction(ev) => {
                        let pk = ev.pubkey.to_hex();
                        if seen_react.insert(pk.clone()) {
                            let (emoji, custom_url) = extract_reaction_emoji(ev);
                            reactions.push(ActorSummary {
                                pubkey: pk,
                                emoji: Some(emoji),
                                custom_emoji_url: custom_url,
                                zap_sats: None,
                                is_nutzap: false,
                                created_at: ev.created_at.as_secs(),
                            });
                        }
                    }
                    NotificationType::Repost(ev) => {
                        let pk = ev.pubkey.to_hex();
                        if seen_repost.insert(pk.clone()) {
                            reposts.push(ActorSummary {
                                pubkey: pk,
                                emoji: None,
                                custom_emoji_url: None,
                                zap_sats: None,
                                is_nutzap: false,
                                created_at: ev.created_at.as_secs(),
                            });
                        }
                    }
                    NotificationType::Zap(ev) => {
                        let Some(sats) = extract_zap_amount(ev, my_pubkey) else {
                            continue;
                        };
                        total_zap_sats = total_zap_sats.saturating_add(sats);
                        let (sender, _) = extract_zap_actor_and_private(ev);
                        if sender.is_empty() || seen_zap.insert(sender.clone()) {
                            zaps.push(ActorSummary {
                                pubkey: sender,
                                emoji: None,
                                custom_emoji_url: None,
                                zap_sats: (sats > 0).then_some(sats),
                                is_nutzap: false,
                                created_at: ev.created_at.as_secs(),
                            });
                        }
                    }
                    #[cfg(feature = "cashu")]
                    NotificationType::Nutzap(ev) => {
                        let sats = super::loader::extract_nutzap_amount(ev).unwrap_or(0);
                        total_zap_sats = total_zap_sats.saturating_add(sats);
                        let pk = ev.pubkey.to_hex();
                        if seen_zap.insert(pk.clone()) {
                            zaps.push(ActorSummary {
                                pubkey: pk,
                                emoji: None,
                                custom_emoji_url: None,
                                zap_sats: (sats > 0).then_some(sats),
                                is_nutzap: true,
                                created_at: ev.created_at.as_secs(),
                            });
                        }
                    }
                    _ => {}
                }
            }

            let total_entries = zaps.len() + reposts.len() + reactions.len();
            if total_entries <= 1 && zaps.is_empty() {
                output.push(NotificationDisplayItem::Single(chunk[0].clone()));
                continue;
            }

            output.push(NotificationDisplayItem::UnifiedSet(UnifiedMultiSet {
                key: format!("unified-{target_event_id}-{local_day}-{chunk_idx}"),
                target_event_id: target_event_id.clone(),
                local_day,
                latest_timestamp,
                total_zap_sats,
                zaps,
                reposts,
                reactions,
                rsvps: Vec::new(),
                is_calendar_rsvp: false,
            }));
        }
    }

    // Emit calendar RSVP bundles.
    for ((coord, local_day), mut bucket) in rsvp_buckets {
        bucket.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
        for (chunk_idx, chunk) in bucket.chunks(MAX_GROUP_ACTORS).enumerate() {
            if chunk.len() == 1 {
                output.push(NotificationDisplayItem::Single(chunk[0].clone()));
                continue;
            }
            let latest_timestamp = chunk.iter().map(get_timestamp).max().unwrap_or(0);
            let mut seen_pks = HashSet::new();
            let mut rsvps = Vec::new();
            for entry in chunk {
                if let NotificationType::EventRsvp(ev) = entry {
                    let pk = ev.pubkey.to_hex();
                    if seen_pks.insert(pk.clone()) {
                        let status_badge = crate::utils::nip52::parse_calendar_rsvp(ev)
                            .ok()
                            .map(|r| match r.status {
                                nostrblue_protocol::nip52::RsvpStatus::Accepted => {
                                    "Going".to_string()
                                }
                                nostrblue_protocol::nip52::RsvpStatus::Tentative => {
                                    "Maybe".to_string()
                                }
                                nostrblue_protocol::nip52::RsvpStatus::Declined => {
                                    "Can't go".to_string()
                                }
                            });
                        rsvps.push(ActorSummary {
                            pubkey: pk,
                            emoji: status_badge,
                            custom_emoji_url: None,
                            zap_sats: None,
                            is_nutzap: false,
                            created_at: ev.created_at.as_secs(),
                        });
                    }
                }
            }
            if rsvps.len() <= 1 {
                output.push(NotificationDisplayItem::Single(chunk[0].clone()));
                continue;
            }
            output.push(NotificationDisplayItem::UnifiedSet(UnifiedMultiSet {
                key: format!("rsvp-{coord}-{local_day}-{chunk_idx}"),
                target_event_id: coord.clone(),
                local_day,
                latest_timestamp,
                total_zap_sats: 0,
                zaps: Vec::new(),
                reposts: Vec::new(),
                reactions: Vec::new(),
                rsvps,
                is_calendar_rsvp: true,
            }));
        }
    }

    // Emit profile-level zap bundles.
    for (local_day, mut bucket) in profile_zap_buckets {
        bucket.sort_compact_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
        for (chunk_idx, chunk) in bucket.chunks(MAX_GROUP_ACTORS).enumerate() {
            if chunk.len() == 1 {
                output.push(NotificationDisplayItem::Single(chunk[0].clone()));
                continue;
            }
            let latest_timestamp = chunk.iter().map(get_timestamp).max().unwrap_or(0);
            let mut total_zap_sats = 0u64;
            let mut actors = Vec::with_capacity(chunk.len());
            for entry in chunk {
                match entry {
                    NotificationType::Zap(ev) => {
                        let Some(sats) = extract_zap_amount(ev, my_pubkey) else {
                            continue;
                        };
                        total_zap_sats = total_zap_sats.saturating_add(sats);
                        let (sender, _) = extract_zap_actor_and_private(ev);
                        actors.push(ActorSummary {
                            pubkey: sender,
                            emoji: None,
                            custom_emoji_url: None,
                            zap_sats: (sats > 0).then_some(sats),
                            is_nutzap: false,
                            created_at: ev.created_at.as_secs(),
                        });
                    }
                    #[cfg(feature = "cashu")]
                    NotificationType::Nutzap(ev) => {
                        let sats = super::loader::extract_nutzap_amount(ev).unwrap_or(0);
                        total_zap_sats = total_zap_sats.saturating_add(sats);
                        actors.push(ActorSummary {
                            pubkey: ev.pubkey.to_hex(),
                            emoji: None,
                            custom_emoji_url: None,
                            zap_sats: (sats > 0).then_some(sats),
                            is_nutzap: true,
                            created_at: ev.created_at.as_secs(),
                        });
                    }
                    _ => {}
                }
            }
            output.push(NotificationDisplayItem::ProfileZapSet(ProfileZapGroup {
                key: format!("profile-zaps-{local_day}-{chunk_idx}"),
                local_day,
                latest_timestamp,
                total_zap_sats,
                actors,
            }));
        }
    }

    output.sort_compact_by_key(|item| std::cmp::Reverse(item.latest_timestamp()));
    output
}

/// Slice grouped display items according to `filter` — preserving unified cards
/// in `All` mode while slicing mixed `UnifiedSet`s down to the active activity
/// type and re-sorting by newest matching timestamp.
pub fn slice_display_items_by_filter(
    items: Vec<NotificationDisplayItem>,
    filter: NotificationFilter,
) -> Vec<NotificationDisplayItem> {
    if filter == NotificationFilter::All {
        return items;
    }
    let mut out: Vec<NotificationDisplayItem> = items
        .into_iter()
        .filter_map(|item| match item {
            NotificationDisplayItem::Single(n) => {
                filter.matches(&n).then_some(NotificationDisplayItem::Single(n))
            }
            NotificationDisplayItem::ProfileZapSet(p) => {
                (filter == NotificationFilter::Zaps).then_some(NotificationDisplayItem::ProfileZapSet(p))
            }
            NotificationDisplayItem::UnifiedSet(mut u) => match filter {
                NotificationFilter::Reactions => {
                    if u.reactions.is_empty() {
                        return None;
                    }
                    u.zaps.clear();
                    u.reposts.clear();
                    u.rsvps.clear();
                    u.total_zap_sats = 0;
                    u.recompute_latest_timestamp();
                    Some(NotificationDisplayItem::UnifiedSet(u))
                }
                NotificationFilter::Reposts => {
                    if u.reposts.is_empty() {
                        return None;
                    }
                    u.zaps.clear();
                    u.reactions.clear();
                    u.rsvps.clear();
                    u.total_zap_sats = 0;
                    u.recompute_latest_timestamp();
                    Some(NotificationDisplayItem::UnifiedSet(u))
                }
                NotificationFilter::Zaps => {
                    if u.zaps.is_empty() {
                        return None;
                    }
                    u.reposts.clear();
                    u.reactions.clear();
                    u.rsvps.clear();
                    u.recompute_latest_timestamp();
                    Some(NotificationDisplayItem::UnifiedSet(u))
                }
                NotificationFilter::Events => {
                    if u.rsvps.is_empty() {
                        return None;
                    }
                    u.zaps.clear();
                    u.reposts.clear();
                    u.reactions.clear();
                    u.total_zap_sats = 0;
                    u.recompute_latest_timestamp();
                    Some(NotificationDisplayItem::UnifiedSet(u))
                }
                _ => None,
            },
        })
        .collect();
    out.sort_compact_by_key(|item| std::cmp::Reverse(item.latest_timestamp()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    fn signed_event(kind: Kind, content: &str, tags: Vec<Tag>, ts: u64) -> NostrEvent {
        let keys = Keys::generate();
        EventBuilder::new(kind, content)
            .tags(tags)
            .custom_created_at(Timestamp::from(ts))
            .finalize(&keys)
            .expect("sign")
    }

    #[test]
    fn bundles_mixed_reactions_and_reposts_on_same_target_and_slices_cleanly() {
        let target_id = nostr::event::EventId::from_slice(&[0x22; 32]).unwrap();
        let ts = 1_700_000_000u64;
        let react1 = signed_event(Kind::Reaction, "+", vec![Tag::event(target_id)], ts + 10);
        let react2 = signed_event(Kind::Reaction, "🔥", vec![Tag::event(target_id)], ts + 20);
        let repost1 = signed_event(Kind::Repost, "", vec![Tag::event(target_id)], ts + 5);

        let grouped = group_notifications(
            &[
                NotificationType::Reaction(react1),
                NotificationType::Reaction(react2),
                NotificationType::Repost(repost1),
            ],
            None,
            0,
            true,
        );
        assert_eq!(grouped.len(), 1, "mixed activity on same post collapses to 1 unified card");
        match &grouped[0] {
            NotificationDisplayItem::UnifiedSet(u) => {
                assert_eq!(u.reactions.len(), 2);
                assert_eq!(u.reposts.len(), 1);
                assert_eq!(u.latest_timestamp, ts + 20);
            }
            other => panic!("expected UnifiedSet, got {other:?}"),
        }

        // Slicing to Reposts keeps only reposts and updates latest_timestamp to ts + 5.
        let reposts_only = slice_display_items_by_filter(grouped, NotificationFilter::Reposts);
        assert_eq!(reposts_only.len(), 1);
        match &reposts_only[0] {
            NotificationDisplayItem::UnifiedSet(u) => {
                assert_eq!(u.reposts.len(), 1);
                assert!(u.reactions.is_empty());
                assert_eq!(u.latest_timestamp, ts + 5);
            }
            other => panic!("expected sliced UnifiedSet, got {other:?}"),
        }
    }

    #[test]
    fn chunks_large_bursts_at_30_and_keeps_replies_ungrouped() {
        let target_id = nostr::event::EventId::from_slice(&[0x11; 32]).unwrap();
        let day1 = 1_700_000_000u64;
        let mut notifs = Vec::new();
        for i in 0..35u64 {
            let ev = signed_event(Kind::Reaction, "+", vec![Tag::event(target_id)], day1 + i);
            notifs.push(NotificationType::Reaction(ev));
        }
        let reply = signed_event(Kind::TextNote, "hello", vec![], day1 + 50);
        notifs.push(NotificationType::Reply(reply));

        let grouped = group_notifications(&notifs, None, 0, true);
        assert_eq!(grouped.len(), 3);
        assert!(matches!(
            grouped[0],
            NotificationDisplayItem::Single(NotificationType::Reply(_))
        ));
        match &grouped[1] {
            NotificationDisplayItem::UnifiedSet(u) => assert_eq!(u.reactions.len(), 30),
            other => panic!("expected 30-actor UnifiedSet, got {other:?}"),
        }
        match &grouped[2] {
            NotificationDisplayItem::UnifiedSet(u) => assert_eq!(u.reactions.len(), 5),
            other => panic!("expected 5-actor UnifiedSet, got {other:?}"),
        }
    }
}
