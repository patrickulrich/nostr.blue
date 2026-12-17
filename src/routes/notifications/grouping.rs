//! Pure notification bundling logic: groups bursts of reactions, reposts,
//! and zaps per `(kind_bucket, target_event_id, epoch_day)` (chunked at 30
//! actors) into `MultiSetCard`s and profile-level zaps into `ProfileZapSetCard`s.

use super::loader::{extract_zap_amount, get_event_id, get_timestamp};
use super::NotificationType;
use crate::utils::nips::dip03;
use nostr_sdk::prelude::Event as NostrEvent;
use std::collections::{BTreeMap, HashSet};

/// Maximum actors per bundled notification card before rolling into a second card.
pub const MAX_GROUP_ACTORS: usize = 30;
const SECS_PER_DAY: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MultiSetKind {
    Reaction,
    Repost,
    Zap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActorSummary {
    /// Hex pubkey of the actor (empty for anonymous zaps).
    pub pubkey: String,
    pub emoji: Option<String>,
    pub custom_emoji_url: Option<String>,
    pub zap_sats: Option<u64>,
    pub created_at: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NotificationMultiSet {
    pub key: String,
    pub kind: MultiSetKind,
    pub target_event_id: String,
    pub epoch_day: u64,
    pub latest_timestamp: u64,
    pub total_zap_sats: u64,
    pub actors: Vec<ActorSummary>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileZapGroup {
    pub key: String,
    pub epoch_day: u64,
    pub latest_timestamp: u64,
    pub total_zap_sats: u64,
    pub actors: Vec<ActorSummary>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NotificationDisplayItem {
    Single(NotificationType),
    MultiSet(NotificationMultiSet),
    ProfileZapSet(ProfileZapGroup),
}

impl NotificationDisplayItem {
    pub fn key(&self) -> String {
        match self {
            Self::Single(n) => format!("single-{}", get_event_id(n)),
            Self::MultiSet(m) => m.key.clone(),
            Self::ProfileZapSet(p) => p.key.clone(),
        }
    }

    pub fn latest_timestamp(&self) -> u64 {
        match self {
            Self::Single(n) => get_timestamp(n),
            Self::MultiSet(m) => m.latest_timestamp,
            Self::ProfileZapSet(p) => p.latest_timestamp,
        }
    }
}

fn first_e_tag_hex(event: &NostrEvent) -> Option<String> {
    event
        .tags
        .iter()
        .find(|tag| tag.single_letter_tag() == nostr::filter::SingleLetterTag::from_char('e').ok())
        .and_then(|tag| tag.content())
        .filter(|id| nostr::event::EventId::from_hex(id).is_ok())
        .map(|s| s.to_ascii_lowercase())
}

fn extract_reaction_emoji(event: &NostrEvent) -> (String, Option<String>) {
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
        "❤️".to_string()
    } else if event.content == "-" {
        "👎".to_string()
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
            let sender = req
                .map(|r| r.pubkey.to_hex())
                .unwrap_or_default();
            (sender, false)
        }
    }
}

/// Group raw notifications into display items (`Single`, `MultiSet`, or `ProfileZapSet`),
/// chunked at [`MAX_GROUP_ACTORS`] and sorted newest-first.
pub fn group_notifications(
    items: &[NotificationType],
    my_pubkey: Option<&nostr::key::PublicKey>,
) -> Vec<NotificationDisplayItem> {
    let mut output: Vec<NotificationDisplayItem> = Vec::with_capacity(items.len());
    // `(kind, target_event_id, epoch_day)` -> raw events (newest-first preserved)
    let mut multi_buckets: BTreeMap<(MultiSetKind, String, u64), Vec<NotificationType>> =
        BTreeMap::new();
    // `epoch_day` -> profile-level zap events (no `e` tag)
    let mut profile_zap_buckets: BTreeMap<u64, Vec<NotificationType>> = BTreeMap::new();

    for item in items {
        match item {
            NotificationType::Mention(_)
            | NotificationType::Reply(_)
            | NotificationType::Quote(_)
            | NotificationType::AttestationRequest(_) => {
                output.push(NotificationDisplayItem::Single(item.clone()));
            }
            NotificationType::Reaction(ev) => {
                if let Some(target_id) = first_e_tag_hex(ev) {
                    let day = ev.created_at.as_secs() / SECS_PER_DAY;
                    multi_buckets
                        .entry((MultiSetKind::Reaction, target_id, day))
                        .or_default()
                        .push(item.clone());
                } else {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                }
            }
            NotificationType::Repost(ev) => {
                if let Some(target_id) = first_e_tag_hex(ev) {
                    let day = ev.created_at.as_secs() / SECS_PER_DAY;
                    multi_buckets
                        .entry((MultiSetKind::Repost, target_id, day))
                        .or_default()
                        .push(item.clone());
                } else {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                }
            }
            NotificationType::Zap(ev) => {
                let (_, is_private) = extract_zap_actor_and_private(ev);
                // Keep DIP-03 private zaps ungrouped so each can decrypt its private sender & note.
                if is_private {
                    output.push(NotificationDisplayItem::Single(item.clone()));
                    continue;
                }
                let day = ev.created_at.as_secs() / SECS_PER_DAY;
                if let Some(target_id) = first_e_tag_hex(ev) {
                    multi_buckets
                        .entry((MultiSetKind::Zap, target_id, day))
                        .or_default()
                        .push(item.clone());
                } else {
                    profile_zap_buckets
                        .entry(day)
                        .or_default()
                        .push(item.clone());
                }
            }
        }
    }

    for ((kind, target_event_id, epoch_day), mut bucket) in multi_buckets {
        bucket.sort_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
        for (chunk_idx, chunk) in bucket.chunks(MAX_GROUP_ACTORS).enumerate() {
            if chunk.len() == 1 {
                output.push(NotificationDisplayItem::Single(chunk[0].clone()));
                continue;
            }
            let latest_timestamp = chunk.iter().map(get_timestamp).max().unwrap_or(0);
            let mut total_zap_sats = 0u64;
            let mut seen_pubkeys = HashSet::new();
            let mut actors = Vec::with_capacity(chunk.len());

            for entry in chunk {
                match entry {
                    NotificationType::Reaction(ev) => {
                        let pk = ev.pubkey.to_hex();
                        if seen_pubkeys.insert(pk.clone()) {
                            let (emoji, custom_url) = extract_reaction_emoji(ev);
                            actors.push(ActorSummary {
                                pubkey: pk,
                                emoji: Some(emoji),
                                custom_emoji_url: custom_url,
                                zap_sats: None,
                                created_at: ev.created_at.as_secs(),
                            });
                        }
                    }
                    NotificationType::Repost(ev) => {
                        let pk = ev.pubkey.to_hex();
                        if seen_pubkeys.insert(pk.clone()) {
                            actors.push(ActorSummary {
                                pubkey: pk,
                                emoji: None,
                                custom_emoji_url: None,
                                zap_sats: None,
                                created_at: ev.created_at.as_secs(),
                            });
                        }
                    }
                    NotificationType::Zap(ev) => {
                        let sats = extract_zap_amount(ev, my_pubkey).unwrap_or(0);
                        total_zap_sats = total_zap_sats.saturating_add(sats);
                        let (sender, _) = extract_zap_actor_and_private(ev);
                        // Keep anonymous zaps as distinct entries; deduplicate named senders.
                        if sender.is_empty() || seen_pubkeys.insert(sender.clone()) {
                            actors.push(ActorSummary {
                                pubkey: sender,
                                emoji: None,
                                custom_emoji_url: None,
                                zap_sats: (sats > 0).then_some(sats),
                                created_at: ev.created_at.as_secs(),
                            });
                        }
                    }
                    _ => {}
                }
            }

            if actors.len() <= 1 && kind != MultiSetKind::Zap {
                output.push(NotificationDisplayItem::Single(chunk[0].clone()));
                continue;
            }

            output.push(NotificationDisplayItem::MultiSet(NotificationMultiSet {
                key: format!("multi-{kind:?}-{target_event_id}-{epoch_day}-{chunk_idx}"),
                kind,
                target_event_id: target_event_id.clone(),
                epoch_day,
                latest_timestamp,
                total_zap_sats,
                actors,
            }));
        }
    }

    for (epoch_day, mut bucket) in profile_zap_buckets {
        bucket.sort_by_key(|n| std::cmp::Reverse(get_timestamp(n)));
        for (chunk_idx, chunk) in bucket.chunks(MAX_GROUP_ACTORS).enumerate() {
            if chunk.len() == 1 {
                output.push(NotificationDisplayItem::Single(chunk[0].clone()));
                continue;
            }
            let latest_timestamp = chunk.iter().map(get_timestamp).max().unwrap_or(0);
            let mut total_zap_sats = 0u64;
            let mut actors = Vec::with_capacity(chunk.len());
            for entry in chunk {
                if let NotificationType::Zap(ev) = entry {
                    let sats = extract_zap_amount(ev, my_pubkey).unwrap_or(0);
                    total_zap_sats = total_zap_sats.saturating_add(sats);
                    let (sender, _) = extract_zap_actor_and_private(ev);
                    actors.push(ActorSummary {
                        pubkey: sender,
                        emoji: None,
                        custom_emoji_url: None,
                        zap_sats: (sats > 0).then_some(sats),
                        created_at: ev.created_at.as_secs(),
                    });
                }
            }
            output.push(NotificationDisplayItem::ProfileZapSet(ProfileZapGroup {
                key: format!("profile-zaps-{epoch_day}-{chunk_idx}"),
                epoch_day,
                latest_timestamp,
                total_zap_sats,
                actors,
            }));
        }
    }

    output.sort_by_key(|item| std::cmp::Reverse(item.latest_timestamp()));
    output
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
    fn groups_reactions_by_target_and_day_and_chunks_at_30() {
        let target_id = nostr::event::EventId::from_slice(&[0x11; 32]).unwrap();
        let day1 = 1_700_000_000u64;
        let day2 = day1 + SECS_PER_DAY;
        let mut notifs = Vec::new();
        // 35 likes on day 1 -> should split into 30 + 5
        for i in 0..35u64 {
            let ev = signed_event(
                Kind::Reaction,
                "+",
                vec![Tag::event(target_id)],
                day1 + i,
            );
            notifs.push(NotificationType::Reaction(ev));
        }
        // 2 likes on day 2 -> separate MultiSet
        for i in 0..2u64 {
            let ev = signed_event(
                Kind::Reaction,
                "🔥",
                vec![Tag::event(target_id)],
                day2 + i,
            );
            notifs.push(NotificationType::Reaction(ev));
        }

        let grouped = group_notifications(&notifs, None);
        assert_eq!(grouped.len(), 3);
        // Sorted newest-first: day2 (2 actors), day1 chunk 0 (30 actors), day1 chunk 1 (5 actors)
        match &grouped[0] {
            NotificationDisplayItem::MultiSet(m) => {
                assert_eq!(m.kind, MultiSetKind::Reaction);
                assert_eq!(m.actors.len(), 2);
            }
            other => panic!("expected MultiSet for day2, got {other:?}"),
        }
        match &grouped[1] {
            NotificationDisplayItem::MultiSet(m) => assert_eq!(m.actors.len(), 30),
            other => panic!("expected 30-actor MultiSet, got {other:?}"),
        }
        match &grouped[2] {
            NotificationDisplayItem::MultiSet(m) => assert_eq!(m.actors.len(), 5),
            other => panic!("expected 5-actor MultiSet, got {other:?}"),
        }
    }

    #[test]
    fn groups_profile_zaps_and_keeps_replies_and_mentions_ungrouped() {
        let ts = 1_700_000_100u64;
        let reply = signed_event(Kind::TextNote, "reply", vec![], ts + 10);
        let mention = signed_event(Kind::TextNote, "mention", vec![], ts + 20);
        let pzap1 = signed_event(Kind::ZapReceipt, "", vec![], ts + 1);
        let pzap2 = signed_event(Kind::ZapReceipt, "", vec![], ts + 2);

        let grouped = group_notifications(
            &[
                NotificationType::Reply(reply),
                NotificationType::Mention(mention),
                NotificationType::Zap(pzap1),
                NotificationType::Zap(pzap2),
            ],
            None,
        );
        assert_eq!(grouped.len(), 3);
        assert!(matches!(
            grouped[0],
            NotificationDisplayItem::Single(NotificationType::Mention(_))
        ));
        assert!(matches!(
            grouped[1],
            NotificationDisplayItem::Single(NotificationType::Reply(_))
        ));
        match &grouped[2] {
            NotificationDisplayItem::ProfileZapSet(g) => assert_eq!(g.actors.len(), 2),
            other => panic!("expected ProfileZapSet, got {other:?}"),
        }
    }
}
