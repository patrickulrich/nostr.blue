//! Discussions Service
//!
//! Dual-reads NIP-23 long-form repository discussions (Kind 30023 with
//! `a = 30617:...`) and legacy Kind 9805 discussions. Publishes new discussions
//! as standard NIP-23 Kind 30023 events with `d`, `title`, `published_at`, `a`,
//! `p`, `category`, `status`, and `#t` tags.
use nostrblue_protocol::CompactSortExt;
use crate::services::git_hosting::relay_routing::{
    dedup_addressable_events, fetch_code_events_multi, fetch_code_events_with_db_merge,
    publish_code_event, repo_relays_for_coordinate, repo_relays_for_naddr,
};
use crate::stores::code_store::{cache_discussion_events, get_cached_discussion};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{decode_event_id, Discussion, GitComment};
use nostr_sdk::prelude::*;
use std::collections::HashMap;

fn discussion_repo_context(event_id_hex: &str) -> (Option<Coordinate>, Vec<String>, Kind) {
    if let Some(d) = get_cached_discussion(event_id_hex) {
        let relays = repo_relays_for_naddr(&d.repository_naddr);
        let coord = crate::utils::nip34::decode_naddr(&d.repository_naddr).ok();
        return (coord, relays, Kind::from(d.kind));
    }
    (None, Vec::new(), Kind::LongFormTextNote)
}

/// Fetch a discussion by its event ID (`hex`, `note1`, `nevent1`) or NIP-23 `naddr1`.
pub async fn fetch_discussion(event_ref: &str) -> Result<Discussion, String> {
    if event_ref.starts_with("naddr1")
        && let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(event_ref)
        && let Ok(pk) = PublicKey::from_hex(&parsed.pubkey)
    {
        let filter = Filter::new()
            .kind(Kind::from(parsed.kind))
            .author(pk)
            .identifier(parsed.identifier)
            .limit(5);
        let events = fetch_code_events_with_db_merge(filter, &parsed.relay_hints, FetchProfile::Std)
            .await
            .map_err(|e| format!("Failed to fetch discussion: {e}"))?;
        let deduped = dedup_addressable_events(events);
        cache_discussion_events(&deduped);
        if let Some(ev) = deduped.first()
            && let Some(d) = Discussion::from_event(ev)
        {
            return Ok(d);
        }
        return Err("Discussion not found".to_string());
    }

    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let hex_id = event_id.to_hex();
    if let Some(discussion) = get_cached_discussion(&hex_id) {
        return Ok(discussion);
    }
    let mut relays = Vec::new();
    if let Ok((_, _, _, hints)) = crate::utils::nip34::decode_nevent(event_ref) {
        relays.extend(hints.into_iter().map(|r| r.to_string()));
    }
    let filter = Filter::new().id(event_id).kinds(vec![
        Kind::LongFormTextNote,
        Kind::Custom(Discussion::KIND),
    ]);
    let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch discussion: {e}"))?;
    cache_discussion_events(&events);
    get_cached_discussion(&hex_id).ok_or_else(|| "Discussion not found".to_string())
}

/// Fetch discussions (NIP-23 Kind 30023 + legacy Kind 9805) for a repository by naddr,
/// hydrating reply counts in a single batch query.
pub async fn fetch_repo_discussions(naddr: &str) -> Result<Vec<Discussion>, String> {
    let (coord, hint_relays) =
        crate::utils::nip34::decode_repo_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let mut relays: Vec<String> = hint_relays.into_iter().map(|r| r.to_string()).collect();
    relays.extend(repo_relays_for_coordinate(&coord));

    let filter = Filter::new()
        .kinds(vec![
            Kind::LongFormTextNote,
            Kind::Custom(Discussion::KIND),
        ])
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), coord.to_string())
        .limit(100);
    let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch discussions: {e}"))?;
    let deduped = dedup_addressable_events(events);
    cache_discussion_events(&deduped);

    let mut discussions: Vec<Discussion> = deduped.iter().filter_map(Discussion::from_event).collect();

    // Hydrate reply counts via a single batch query over all returned discussion IDs.
    let disc_ids: Vec<EventId> = deduped.iter().map(|e| e.id).collect();
    if !disc_ids.is_empty() {
        let hex_ids: Vec<String> = disc_ids.iter().map(|id| id.to_hex()).collect();
        let f_upper = Filter::new()
            .kinds(vec![Kind::Comment, Kind::GitReply])
            .custom_tags(SingleLetterTag::from_char('E').unwrap(), hex_ids);
        let f_lower = Filter::new()
            .kinds(vec![Kind::Comment, Kind::GitReply])
            .events(disc_ids);
        if let Ok(reply_events) =
            fetch_code_events_multi(vec![f_upper, f_lower], &relays, FetchProfile::Ui).await
        {
            let mut counts: HashMap<String, u32> = HashMap::new();
            for ev in &reply_events {
                if let Some(c) = GitComment::from_event(ev) {
                    let root = c.root_event_id.unwrap_or(c.target_event_id);
                    *counts.entry(root).or_insert(0) += 1;
                }
            }
            for disc in &mut discussions {
                if let Some(&cnt) = counts.get(&disc.event_id) {
                    disc.comment_count = cnt;
                    crate::stores::code_store::cache_discussion(disc.clone());
                }
            }
        }
    }

    discussions.sort_compact_by_key(|d| std::cmp::Reverse(d.created_at));
    Ok(discussions)
}

fn slugify_discussion_id(subject: Option<&str>) -> String {
    let now_ms = crate::platform::timestamp::now_millis();
    let base: String = subject
        .unwrap_or("discussion")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let compact: String = base
        .split('-')
        .filter(|s| !s.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    if compact.is_empty() {
        format!("discussion-{now_ms}")
    } else {
        format!("{compact}-{now_ms}")
    }
}

/// Publish a new repository discussion (Kind 30023) with extra Nostr options tags
pub async fn publish_discussion_with_tags(
    repository: &Coordinate,
    subject: Option<&str>,
    content: &str,
    category: Option<&str>,
    labels: &[&str],
    extra_tags: &[Tag],
) -> Result<EventId, String> {
    let d_tag = slugify_discussion_id(subject);
    let now_secs = crate::platform::timestamp::now_secs();
    let mut builder = EventBuilder::new(Kind::LongFormTextNote, content)
        .tag(Tag::identifier(d_tag))
        .tag(Tag::custom("published_at", [now_secs.to_string()]))
        .tag(Tag::coordinate(repository.clone(), None))
        .tag(Tag::public_key(repository.public_key))
        .tag(Tag::custom("status", ["open"]));

    if let Some(s) = subject.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder
            .tag(Tag::custom("title", [s]))
            .tag(Tag::custom("subject", [s]));
    }
    if let Some(cat) = category.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = cat.to_ascii_lowercase();
        builder = builder
            .tag(Tag::custom("category", [lower.clone()]))
            .tag(Tag::hashtag(lower));
    }
    for label in labels {
        let cleaned = label.trim().to_ascii_lowercase();
        if !cleaned.is_empty() {
            builder = builder.tag(Tag::hashtag(cleaned));
        }
    }
    builder = builder
        .tag(Tag::custom(
            "alt",
            [format!(
                "Repository discussion: {}",
                subject.unwrap_or("Untitled")
            )],
        ))
        .tags(extra_tags.iter().cloned());

    let relays = repo_relays_for_coordinate(repository);
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    cache_discussion_events(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Build a NIP-22 `Kind::Comment` (1111) event for a discussion comment.
///
/// Uses uppercase `A`/`K`/`P` for the repository root scope (when known) and
/// lowercase `e`/`k`/`p` for the discussion parent, never attaching an invalid
/// lowercase `a` parent tag.
fn build_discussion_comment_builder(
    discussion_id: EventId,
    disc_kind: Kind,
    discussion_author: PublicKey,
    repository: Option<&Coordinate>,
    content: &str,
) -> EventBuilder {
    use nostr::nips::nip22::CommentTarget;
    use std::borrow::Cow;

    let root_target = match repository {
        Some(coord) => CommentTarget::coordinate(Cow::Owned(coord.clone()), None),
        None => CommentTarget::event(discussion_id, disc_kind, Some(discussion_author), None),
    };
    let comment_to = CommentTarget::event(discussion_id, disc_kind, Some(discussion_author), None);
    CommentBuilder::new(content, comment_to)
        .root(root_target)
        .into_event_builder()
}

/// Publish a comment on a discussion (NIP-22 Comment, Kind 1111)
pub async fn publish_discussion_comment(
    discussion_id: EventId,
    discussion_author: PublicKey,
    repository: Option<&Coordinate>,
    content: &str,
) -> Result<EventId, String> {
    let (cached_coord, cached_relays, disc_kind) =
        discussion_repo_context(&discussion_id.to_hex());
    let (resolved_coord, relays) = if let Some(coord) = repository {
        (Some(coord.clone()), repo_relays_for_coordinate(coord))
    } else {
        (cached_coord, cached_relays)
    };
    let builder = build_discussion_comment_builder(
        discussion_id,
        disc_kind,
        discussion_author,
        resolved_coord.as_ref(),
        content,
    );
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    Ok(event.id)
}

/// Fetch comments for a discussion (reads both NIP-22 Kind 1111 and legacy Kind 1622)
pub async fn fetch_discussion_comments(discussion_id: EventId) -> Result<Vec<GitComment>, String> {
    let (_, relays, _) = discussion_repo_context(&discussion_id.to_hex());
    let filter_upper = Filter::new()
        .kinds(vec![Kind::Comment, Kind::GitReply])
        .custom_tag(SingleLetterTag::from_char('E').unwrap(), discussion_id.to_hex());
    let filter_lower = Filter::new()
        .kinds(vec![Kind::Comment, Kind::GitReply])
        .event(discussion_id);
    let events =
        fetch_code_events_multi(vec![filter_upper, filter_lower], &relays, FetchProfile::Std)
            .await
            .map_err(|e| format!("Failed to fetch comments: {e}"))?;
    let mut comments: Vec<GitComment> = events
        .iter()
        .filter_map(GitComment::from_event)
        .collect();
    comments.sort_compact_by_key(|c| c.created_at);
    Ok(comments)
}

/// Publish discussion by naddr string with extra Nostr options tags
pub async fn publish_discussion_by_naddr_with_tags(
    naddr: &str,
    subject: Option<&str>,
    content: &str,
    category: Option<&str>,
    labels: &[&str],
    extra_tags: &[Tag],
) -> Result<String, String> {
    use crate::utils::nip34::decode_naddr;
    let coord = decode_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let result =
        publish_discussion_with_tags(&coord, subject, content, category, labels, extra_tags)
            .await?;
    Ok(result.to_hex())
}

/// Publish comment on discussion by event ID string
pub async fn publish_discussion_comment_by_id(
    event_ref: &str,
    author_hex: &str,
    content: &str,
) -> Result<String, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let discussion_author =
        PublicKey::from_hex(author_hex).map_err(|e| format!("Invalid author pubkey: {e}"))?;
    let (repo_coord, _, _) = discussion_repo_context(&event_id.to_hex());
    let result = publish_discussion_comment(
        event_id,
        discussion_author,
        repo_coord.as_ref(),
        content,
    )
    .await?;
    Ok(result.to_hex())
}

/// Fetch comments for discussion by event ID string
pub async fn fetch_discussion_comments_by_id(event_ref: &str) -> Result<Vec<GitComment>, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    fetch_discussion_comments(event_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn discussion_comment_uses_uppercase_repo_root_and_no_lowercase_a() {
        let owner = Keys::generate();
        let author = Keys::generate();
        let commenter = Keys::generate();
        let coord =
            Coordinate::new(Kind::GitRepoAnnouncement, owner.public_key()).identifier("forum");
        let disc_ev = EventBuilder::new(Kind::Custom(1622), "RFC discussion")
            .finalize(&author)
            .unwrap();

        let comment_ev = build_discussion_comment_builder(
            disc_ev.id,
            Kind::Custom(1622),
            author.public_key(),
            Some(&coord),
            "Great proposal!",
        )
        .finalize(&commenter)
        .unwrap();

        let tag_kinds: Vec<&str> = comment_ev.tags.iter().map(|t| t.kind()).collect();
        assert!(!tag_kinds.contains(&"a"), "must never emit lowercase a tag");
        assert!(tag_kinds.contains(&"A"));
        assert!(tag_kinds.contains(&"K"));
        assert!(tag_kinds.contains(&"P"));
        assert!(tag_kinds.contains(&"e"));

        let parsed = GitComment::from_event(&comment_ev).expect("parses discussion comment");
        assert_eq!(parsed.target_event_id, disc_ev.id.to_hex());
        assert!(parsed.repository_naddr.is_some());
    }
}
