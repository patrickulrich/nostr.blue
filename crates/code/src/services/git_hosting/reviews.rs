//! Reviews Service
//!
//! Dual-reads structured NIP-22 PR reviews (`Kind::Comment` = 1111 tagged with
//! `L = "nostr.git.review"` + `l = approved|changes_requested|commented`) and
//! legacy Kind 9807 reviews. Publishes new reviews as structured NIP-22 Kind 1111.
use nostrblue_protocol::CompactSortExt;
use crate::services::git_hosting::relay_routing::{
    fetch_code_events_multi, publish_code_event, repo_relays_for_coordinate,
    repo_relays_for_naddr,
};
use crate::stores::code_store::get_cached_pr;
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{PersistedReview, ReviewState, REVIEW_LABEL_NAMESPACE};
use nostr_sdk::prelude::*;

/// Fetch persisted reviews (structured NIP-22 Kind 1111 + legacy Kind 9807) for a PR.
pub async fn fetch_pr_reviews(pr_event_id_hex: &str) -> Result<Vec<PersistedReview>, String> {
    let event_id =
        EventId::from_hex(pr_event_id_hex).map_err(|e| format!("Invalid event ID: {e}"))?;
    let relays = get_cached_pr(pr_event_id_hex)
        .map(|pr| repo_relays_for_naddr(&pr.repository_naddr))
        .unwrap_or_default();

    let legacy_filter = Filter::new()
        .kind(Kind::Custom(PersistedReview::KIND))
        .event(event_id);
    let nip22_upper = Filter::new()
        .kind(Kind::Comment)
        .custom_tag(SingleLetterTag::from_char('E').unwrap(), event_id.to_hex());
    let nip22_lower = Filter::new().kind(Kind::Comment).event(event_id);

    let events = fetch_code_events_multi(
        vec![legacy_filter, nip22_upper, nip22_lower],
        &relays,
        FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch reviews: {e}"))?;

    let mut reviews: Vec<PersistedReview> = events
        .iter()
        .filter_map(PersistedReview::from_event)
        .collect();
    reviews.sort_compact_by_key(|r| r.created_at);
    Ok(reviews)
}

/// Build a structured NIP-22 PR review `EventBuilder` (`Kind::Comment` = 1111).
///
/// Uses uppercase `A`/`K`/`P` for the repository root scope (when known) and
/// lowercase `e`/`k`/`p` for the PR event parent, never attaching an invalid
/// lowercase `a` parent tag.
fn build_pr_review_builder(
    pr_event_id: EventId,
    pr_kind: Kind,
    resolved_author: Option<PublicKey>,
    repository: Option<&Coordinate>,
    state: ReviewState,
    content: &str,
) -> EventBuilder {
    use nostr::nips::nip22::CommentTarget;
    use std::borrow::Cow;

    let root_target = match repository {
        Some(coord) => CommentTarget::coordinate(Cow::Owned(coord.clone()), None),
        None => CommentTarget::event(pr_event_id, pr_kind, resolved_author, None),
    };
    let comment_to = CommentTarget::event(pr_event_id, pr_kind, resolved_author, None);
    CommentBuilder::new(content, comment_to)
        .root(root_target)
        .into_event_builder()
        .tag(Tag::custom("L", [REVIEW_LABEL_NAMESPACE]))
        .tag(Tag::custom("l", [state.as_str(), REVIEW_LABEL_NAMESPACE]))
        .tag(Tag::custom("state", [state.as_str()]))
        .tag(Tag::custom(
            "alt",
            [format!("Pull request review: {}", state.label())],
        ))
}

/// Publish a structured NIP-22 PR review (Kind 1111 with `L = nostr.git.review`
/// and `l = <state>`) targeted to the repository's relays + WRITE fallback.
pub async fn publish_pr_review(
    pr_event_id: EventId,
    pr_author: Option<PublicKey>,
    repository: Option<&Coordinate>,
    state: ReviewState,
    content: &str,
) -> Result<EventId, String> {
    let cached_pr = get_cached_pr(&pr_event_id.to_hex());
    let pr_kind = cached_pr
        .as_ref()
        .map(|p| Kind::from(p.kind))
        .unwrap_or(Kind::GitPatch);
    let resolved_author = pr_author.or_else(|| {
        cached_pr
            .as_ref()
            .and_then(|p| PublicKey::from_hex(&p.pubkey).ok())
    });

    let (resolved_coord, relays) = if let Some(coord) = repository {
        (Some(coord.clone()), repo_relays_for_coordinate(coord))
    } else if let Some(ref pr) = cached_pr {
        (
            crate::utils::nip34::decode_naddr(&pr.repository_naddr).ok(),
            repo_relays_for_naddr(&pr.repository_naddr),
        )
    } else {
        (None, Vec::new())
    };
    let builder = build_pr_review_builder(
        pr_event_id,
        pr_kind,
        resolved_author,
        resolved_coord.as_ref(),
        state,
        content,
    );

    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    Ok(event.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn pr_review_uses_uppercase_repo_root_and_no_lowercase_a() {
        let owner = Keys::generate();
        let author = Keys::generate();
        let reviewer = Keys::generate();
        let coord =
            Coordinate::new(Kind::GitRepoAnnouncement, owner.public_key()).identifier("repo");
        let pr_ev = EventBuilder::new(Kind::GitPatch, "patch")
            .finalize(&author)
            .unwrap();

        let review_ev = build_pr_review_builder(
            pr_ev.id,
            Kind::GitPatch,
            Some(author.public_key()),
            Some(&coord),
            ReviewState::Approved,
            "LGTM",
        )
        .finalize(&reviewer)
        .unwrap();

        let tag_kinds: Vec<&str> = review_ev.tags.iter().map(|t| t.kind()).collect();
        assert!(!tag_kinds.contains(&"a"), "must never emit lowercase a tag");
        assert!(tag_kinds.contains(&"A"));
        assert!(tag_kinds.contains(&"K"));
        assert!(tag_kinds.contains(&"P"));
        assert!(tag_kinds.contains(&"e"));

        let parsed = PersistedReview::from_event(&review_ev).expect("parses review");
        assert_eq!(parsed.pr_event_id, pr_ev.id.to_hex());
        assert_eq!(parsed.state, ReviewState::Approved);
    }
}
