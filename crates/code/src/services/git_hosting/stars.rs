//! Stars & Watches Service
//!
//! Handles NIP-25 repository stars (Kind 7 reactions with `a`/`e`/`p`/`k` tags
//! and latest-per-pubkey aggregation) and NIP-51 watched repositories (Kind 10018
//! delta-synced via `replaceable_publish`).
use crate::error::NostrBlueError;
use crate::services::git_hosting::relay_routing::{
    fetch_code_events_multi, fetch_code_events_with_db_merge, publish_code_event,
    repo_relays_for_coordinate,
};
use crate::stores::auth_store;
use crate::stores::code_store::{
    get_cached_repo, is_repo_starred, set_watched_repos, star_repo, unstar_repo, unwatch_repo,
    watch_repo, STARRED_REPOS,
};
use crate::stores::nostr_client::{FetchProfile, HAS_SIGNER};
use crate::stores::publish_queue::types::QueueEventType;
use dioxus::signals::ReadableExt;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};

/// NIP-51 Watched Repositories list kind.
pub const KIND_WATCHED_REPOS: u16 = 10018;

fn is_positive_star_content(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.is_empty() || trimmed == "+" || trimmed == "⭐" || trimmed == "★"
}

fn is_negative_star_content(content: &str) -> bool {
    content.trim() == "-"
}

/// Star a repository (publish NIP-25 Kind 7 reaction with `a`, optional `e`, `p`, and `k=30617`).
pub async fn publish_star(coordinate: &Coordinate) -> Result<EventId, NostrBlueError> {
    let generation = auth_store::session_generation();
    let coord_str = format!(
        "{}:{}:{}",
        coordinate.kind.as_u16(),
        coordinate.public_key.to_hex(),
        coordinate.identifier,
    );
    if is_repo_starred(&coord_str) {
        return Err("Already starred".into());
    }
    let mut builder = EventBuilder::new(Kind::Reaction, "+")
        .tag(Tag::coordinate(coordinate.clone(), None))
        .tag(Tag::public_key(coordinate.public_key))
        .tag(Tag::custom(
            "k",
            [Kind::GitRepoAnnouncement.as_u16().to_string()],
        ));
    if let Some(repo) = get_cached_repo(&coord_str)
        && let Ok(eid) = EventId::from_hex(&repo.event_id)
    {
        builder = builder.tag(Tag::event(eid));
    }
    let relays = repo_relays_for_coordinate(coordinate);
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting)
        .await
        .map_err(NostrBlueError::from)?;
    if auth_store::session_current(generation) {
        star_repo(&coord_str);
    }
    Ok(event.id)
}

/// Unstar a repository: publishes a NIP-09 deletion for prior positive stars
/// AND a NIP-25 `"-"` reaction so relays ignoring Kind 5 still treat it as unstarred.
pub async fn remove_star(coordinate: &Coordinate) -> Result<(), NostrBlueError> {
    let generation = auth_store::session_generation();
    let coord_str = format!(
        "{}:{}:{}",
        coordinate.kind.as_u16(),
        coordinate.public_key.to_hex(),
        coordinate.identifier,
    );
    if !is_repo_starred(&coord_str) {
        return Err("Not starred".into());
    }
    let my_pubkey_str = auth_store::get_pubkey().ok_or("Not logged in")?;
    let my_pubkey = PublicKey::parse(&my_pubkey_str)?;
    let relays = repo_relays_for_coordinate(coordinate);

    let mut filters = vec![Filter::new()
        .kind(Kind::Reaction)
        .author(my_pubkey)
        .custom_tag(
            SingleLetterTag::from_char('a').unwrap(),
            coordinate.to_string(),
        )];
    if let Some(repo) = get_cached_repo(&coord_str)
        && let Ok(eid) = EventId::from_hex(&repo.event_id)
    {
        filters.push(
            Filter::new()
                .kind(Kind::Reaction)
                .author(my_pubkey)
                .event(eid),
        );
    }

    if let Ok(events) = fetch_code_events_multi(filters, &relays, FetchProfile::Ui).await {
        if !auth_store::session_current(generation) {
            return Ok(());
        }
        let positive_ids: Vec<EventId> = events
            .iter()
            .filter(|e| is_positive_star_content(&e.content))
            .map(|e| e.id)
            .collect();
        if !positive_ids.is_empty() {
            use nostr::nips::nip09::EventDeletionRequest;
            let mut request = EventDeletionRequest::new().reason("Unstarred repository");
            for id in positive_ids {
                request = request.id(id);
            }
            let del_builder = request
                .into_event_builder()
                .tag(Tag::custom("k", [Kind::Reaction.as_u16().to_string()]));
            let _ = publish_code_event(del_builder, &relays, QueueEventType::GitHosting).await;
        }
    }

    if !auth_store::session_current(generation) {
        return Ok(());
    }
    // Also emit explicit `"-"` reaction so latest-per-pubkey resolution works everywhere.
    let unstar_builder = EventBuilder::new(Kind::Reaction, "-")
        .tag(Tag::coordinate(coordinate.clone(), None))
        .tag(Tag::public_key(coordinate.public_key))
        .tag(Tag::custom(
            "k",
            [Kind::GitRepoAnnouncement.as_u16().to_string()],
        ));
    publish_code_event(unstar_builder, &relays, QueueEventType::GitHosting)
        .await
        .map_err(NostrBlueError::from)?;

    if auth_store::session_current(generation) {
        unstar_repo(&coord_str);
    }
    Ok(())
}

/// Fetch star count for a repository using latest-reaction-per-pubkey aggregation
/// across both `#a` coordinate tags and `#e` event ID tags.
pub async fn fetch_star_count(coordinate: &Coordinate) -> Result<u32, NostrBlueError> {
    let coord_str = format!(
        "{}:{}:{}",
        coordinate.kind.as_u16(),
        coordinate.public_key.to_hex(),
        coordinate.identifier,
    );
    let relays = repo_relays_for_coordinate(coordinate);
    let mut filters = vec![Filter::new().kind(Kind::Reaction).custom_tag(
        SingleLetterTag::from_char('a').unwrap(),
        coordinate.to_string(),
    )];
    if let Some(repo) = get_cached_repo(&coord_str)
        && let Ok(eid) = EventId::from_hex(&repo.event_id)
    {
        filters.push(Filter::new().kind(Kind::Reaction).event(eid));
    }

    let events = fetch_code_events_multi(filters, &relays, FetchProfile::Ui)
        .await
        .map_err(|e| NostrBlueError::from(format!("Failed to fetch stars: {e}")))?;

    let mut latest_by_author: HashMap<PublicKey, (u64, EventId, bool)> = HashMap::new();
    for ev in events {
        let state = if is_positive_star_content(&ev.content) {
            true
        } else if is_negative_star_content(&ev.content) {
            false
        } else {
            continue;
        };
        let ts = ev.created_at.as_secs();
        let replace = match latest_by_author.get(&ev.pubkey) {
            None => true,
            Some((prev_ts, prev_id, _)) => ts > *prev_ts || (ts == *prev_ts && ev.id < *prev_id),
        };
        if replace {
            latest_by_author.insert(ev.pubkey, (ts, ev.id, state));
        }
    }

    let count = latest_by_author.values().filter(|(_, _, starred)| *starred).count();
    Ok(count as u32)
}

/// Check if the current user has starred a repository (latest reaction wins).
pub async fn check_user_star(coordinate: &Coordinate) -> Result<bool, NostrBlueError> {
    let generation = auth_store::session_generation();
    let coord_str = format!(
        "{}:{}:{}",
        coordinate.kind.as_u16(),
        coordinate.public_key.to_hex(),
        coordinate.identifier,
    );
    if is_repo_starred(&coord_str) {
        return Ok(true);
    }
    let Some(my_pubkey_str) = auth_store::get_pubkey() else {
        return Ok(false);
    };
    let Ok(my_pubkey) = PublicKey::from_hex(&my_pubkey_str) else {
        return Ok(false);
    };
    let relays = repo_relays_for_coordinate(coordinate);
    let filter = Filter::new()
        .kind(Kind::Reaction)
        .author(my_pubkey)
        .custom_tag(
            SingleLetterTag::from_char('a').unwrap(),
            coordinate.to_string(),
        );
    let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Ui)
        .await
        .map_err(|e| NostrBlueError::from(format!("Failed to check star: {e}")))?;

    if !auth_store::session_current(generation) {
        return Ok(false);
    }

    let latest = events
        .into_iter()
        .filter(|e| is_positive_star_content(&e.content) || is_negative_star_content(&e.content))
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| b.id.cmp(&a.id)));

    let is_starred = latest
        .as_ref()
        .is_some_and(|e| is_positive_star_content(&e.content));
    if is_starred {
        star_repo(&coord_str);
    } else {
        unstar_repo(&coord_str);
    }
    Ok(is_starred)
}

/// Load user's starred repositories from relays (resolving latest reaction per repo).
pub async fn load_user_stars() -> Result<(), NostrBlueError> {
    let generation = auth_store::session_generation();
    let my_pubkey_str = auth_store::get_pubkey().ok_or("Not logged in")?;
    let my_pubkey = PublicKey::parse(&my_pubkey_str)?;
    let filter = Filter::new()
        .kind(Kind::Reaction)
        .author(my_pubkey)
        .limit(500);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| NostrBlueError::from(format!("Failed to fetch stars: {e}")))?;

    if !auth_store::session_current(generation) {
        return Ok(());
    }

    let mut latest_by_coord: HashMap<String, (u64, EventId, bool)> = HashMap::new();
    for event in events {
        let state = if is_positive_star_content(&event.content) {
            true
        } else if is_negative_star_content(&event.content) {
            false
        } else {
            continue;
        };
        let ts = event.created_at.as_secs();
        for tag in event.tags.iter() {
            if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(tag)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                let coord_str = format!(
                    "{}:{}:{}",
                    coordinate.kind.as_u16(),
                    coordinate.public_key.to_hex(),
                    coordinate.identifier,
                );
                let replace = match latest_by_coord.get(&coord_str) {
                    None => true,
                    Some((prev_ts, prev_id, _)) => {
                        ts > *prev_ts || (ts == *prev_ts && event.id < *prev_id)
                    }
                };
                if replace {
                    latest_by_coord.insert(coord_str, (ts, event.id, state));
                }
            }
        }
    }

    let mut starred = STARRED_REPOS.write();
    starred.clear();
    for (coord_str, (_, _, is_starred)) in latest_by_coord {
        if is_starred {
            starred.insert(coord_str);
        }
    }
    Ok(())
}

/// Load the user's NIP-51 Watched Repositories list (Kind 10018) from relays and
/// merge into `WATCHED_REPOS` + localStorage.
pub async fn load_watched_repos_from_relays() -> Result<HashSet<String>, String> {
    let generation = auth_store::session_generation();
    let Some(my_pubkey_str) = auth_store::get_pubkey() else {
        return Ok(HashSet::new());
    };
    let my_pubkey = PublicKey::parse(&my_pubkey_str).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_WATCHED_REPOS))
        .author(my_pubkey)
        .limit(5);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Ui).await?;
    if !auth_store::session_current(generation) {
        return Ok(HashSet::new());
    }
    let Some(newest) = events
        .into_iter()
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| b.id.cmp(&a.id)))
    else {
        return Ok(HashSet::new());
    };

    let mut coords = HashSet::new();
    for tag in newest.tags.iter() {
        let v = tag.as_slice();
        if v.len() >= 2 && v[0] == "a" && v[1].starts_with("30617:") {
            coords.insert(v[1].clone());
        }
    }
    set_watched_repos(coords.clone());
    Ok(coords)
}

/// Watch or unwatch a repository: updates local state optimistically and publishes
/// a delta mutation to the user's NIP-51 Kind 10018 list via `replaceable_publish`.
pub async fn toggle_watch_repo_on_relays(
    coordinate: &Coordinate,
    watching: bool,
) -> Result<(), String> {
    let coord_str = format!(
        "{}:{}:{}",
        coordinate.kind.as_u16(),
        coordinate.public_key.to_hex(),
        coordinate.identifier,
    );
    if watching {
        watch_repo(&coord_str);
    } else {
        unwatch_repo(&coord_str);
    }
    if !*HAS_SIGNER.peek() {
        return Ok(());
    }
    let mutation = if watching {
        let tag = Tag::coordinate(coordinate.clone(), None);
        crate::stores::replaceable_publish::ListMutation::add(tag)
    } else {
        let target = coord_str.clone();
        crate::stores::replaceable_publish::ListMutation::remove_where(move |t| {
            let s = t.as_slice();
            s.len() >= 2 && s[0] == "a" && s[1] == target
        })
    };
    crate::stores::replaceable_publish::publish_verified_replaceable(
        Kind::Custom(KIND_WATCHED_REPOS),
        None,
        mutation,
        QueueEventType::GitHosting,
    )
    .await
    .map(|_| ())
    .map_err(|e| format!("Failed to sync watched repositories: {e}"))
}
