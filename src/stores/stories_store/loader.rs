//! Story fetching: one readiness-gated facade call for the last 24 hours of
//! story-labeled media from the people you follow (everyone's, for guests).
//!
//! Relays are selected by the client's gossip engine: the followed authors'
//! NIP-65 write relays are included automatically for plain-filter fetches,
//! so stories are found where their authors publish them.

use super::{group_stories, now_secs, StoryPost, STORIES, STORIES_LOADED};
use crate::stores::auth_store;
use crate::utils::stories as wire;
use dioxus::prelude::*;
use nostr::event::Kind;
use nostr::filter::SingleLetterTag;
use nostr_sdk::prelude::{Filter, PublicKey, Timestamp};
use std::sync::atomic::{AtomicBool, Ordering};

/// Authors per filter chunk. Keeps REQ sizes bounded for large follow sets.
const AUTHORS_PER_FILTER: usize = 80;
/// Result cap per filter chunk / guest fetch.
const LIMIT_PER_FILTER: usize = 100;
const GUEST_LIMIT: usize = 200;

/// Serializes refreshes: whoever holds it runs the fetch.
static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Set by a caller that arrives while a refresh is in flight, so the running
/// refresh performs one trailing pass.
static REFRESH_DIRTY: AtomicBool = AtomicBool::new(false);

/// The authors whose stories belong in the rail: whoever you follow, plus
/// you. `None` for guests — they see everyone's.
async fn rail_authors() -> Option<Vec<String>> {
    let me = auth_store::get_pubkey()?;
    let mut authors = Vec::new();
    if let Some(client) = crate::stores::nostr_client::get_client()
        && let Ok(pk) = PublicKey::parse(&me) {
            match crate::stores::nostr_client::compat::db_contacts_public_keys(&client, pk).await {
                Ok(follows) => {
                    authors.extend(follows.into_iter().map(|p| p.to_hex()));
                }
                Err(e) => {
                    // The kind 3 may not be cached yet; the post-login
                    // follow-list load will populate it and the next
                    // refresh picks it up.
                    log::debug!("Stories: contact DB query failed: {e}");
                }
            }
        }
    authors.push(me);
    Some(authors)
}

fn story_filters(authors: &Option<Vec<String>>, since: u64) -> Vec<Filter> {
    let kinds = vec![
        Kind::Custom(wire::KIND_PICTURE),
        Kind::Custom(wire::KIND_SHORT_VIDEO),
    ];
    let labels: Vec<String> = wire::STORY_LABELS.iter().map(|l| l.to_string()).collect();
    match authors {
        None => vec![Filter::new()
            .kinds(kinds)
            .custom_tags(SingleLetterTag::UPPERCASE_L, labels)
            .since(Timestamp::from(since))
            .limit(GUEST_LIMIT)],
        Some(authors) if !authors.is_empty() => authors
            .as_slice()
            .chunks(AUTHORS_PER_FILTER)
            .filter_map(|chunk| {
                let pks: Vec<PublicKey> = chunk
                    .iter()
                    .filter_map(|a| PublicKey::parse(a).ok())
                    .collect();
                if pks.is_empty() {
                    return None;
                }
                Some(
                    Filter::new()
                        .kinds(kinds.clone())
                        .authors(pks)
                        .custom_tags(SingleLetterTag::UPPERCASE_L, labels.clone())
                        .since(Timestamp::from(since))
                        .limit(LIMIT_PER_FILTER),
                )
            })
            .collect(),
        Some(_) => Vec::new(),
    }
}

/// Fetches the last 24 hours of stories and replaces the store's groups.
///
/// Single-flight with a trailing dirty flag: a caller that arrives while a
/// refresh is in flight only flags one more pass and returns. Callers
/// coalesce, none is dropped, and at most one trailing refresh is queued.
pub async fn refresh_stories() {
    loop {
        let Ok(_guard) = REFRESH_LOCK.try_lock() else {
            REFRESH_DIRTY.store(true, Ordering::Release);
            return;
        };
        let mut run = true;
        while run {
            REFRESH_DIRTY.store(false, Ordering::Release);
            if let Err(e) = do_refresh().await {
                log::warn!("Stories refresh failed: {e}");
            }
            run = REFRESH_DIRTY.load(Ordering::Acquire);
        }
        drop(_guard);
        // A request may have landed between the last check and the drop;
        // honor it by taking the lock again (whoever gets it runs the pass).
        if !REFRESH_DIRTY.load(Ordering::Acquire) {
            return;
        }
    }
}

async fn do_refresh() -> Result<(), String> {
    let session_gen = super::session_generation();
    let since = now_secs().saturating_sub(wire::STORY_WINDOW_SECS);
    let authors = rail_authors().await;
    if super::session_generation() != session_gen {
        return Ok(());
    }
    let filters = story_filters(&authors, since);
    if filters.is_empty() {
        return Ok(());
    }
    let allowed: Option<std::collections::HashSet<String>> =
        authors.map(|a| a.into_iter().collect());
    // The facade gates on signer/relay readiness, dedups across relays and
    // re-validates every event against these filters. `Discovery`: stories
    // are sparse, and a fast-EOSE relay with none must not satisfy the
    // quorum before the relays that hold them finish streaming.
    let events = crate::stores::nostr_client::fetch(
        filters,
        crate::stores::nostr_client::FetchProfile::Discovery,
    )
    .await
    .map_err(|e| e.to_string())?;
    if super::session_generation() != session_gen {
        log::debug!("Stories: discarding refresh result from previous session");
        return Ok(());
    }
    let now = now_secs();
    let posts: Vec<StoryPost> = events
        .iter()
        .filter_map(StoryPost::parse)
        .filter(|p| {
            // Defense in depth: only follows (+ me) belong in the rail.
            allowed
                .as_ref()
                .map(|a| a.contains(&p.author))
                .unwrap_or(true)
        })
        // Expired by the time the fetch landed: drop now, not at render.
        .filter(|p| !p.is_expired(now))
        .collect();
    log::debug!("Stories: {} posts from {} events", posts.len(), events.len());
    STORIES.with_mut(|groups| *groups = group_stories(posts));
    STORIES_LOADED.with_mut(|loaded| *loaded = true);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::Keys;

    #[test]
    fn story_filters_includes_single_author_for_zero_follow_accounts() {
        let me = Keys::generate().public_key().to_hex();
        let filters = story_filters(&Some(vec![me]), 1_700_000_000);
        assert_eq!(filters.len(), 1);
    }
}
