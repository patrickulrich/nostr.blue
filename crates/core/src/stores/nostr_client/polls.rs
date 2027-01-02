//! Polls (kind 1068)
//!
//! Functions for creating and voting on polls (NIP-88).
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
/// Get user's public key from cache (no signer call needed)
///
/// This is much faster than calling signer().get_public_key() especially for:
/// - NIP-46 remote signers (avoids network roundtrip)
/// - Browser extensions (avoids extension API call)
///
/// Use this when you just need the pubkey, not for signing operations.
pub fn get_cached_pubkey() -> std::result::Result<PublicKey, String> {
    let pubkey_str = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid cached pubkey: {}", e))
}
/// Resolve the timestamp for a NIP-88 poll vote (`kind:1018`).
///
/// When changing an existing vote (`prev_vote_created_at = Some(prev)`),
/// advances monotonically via `next_monotonic_created_at` so same-second
/// vote changes satisfy NIP-88's strict `created_at > prev.created_at` rule,
/// while refusing any vote at/past `ends_at`.
fn resolve_poll_vote_timestamp(
    prev_vote_created_at: Option<u64>,
    now_secs: u64,
    ends_at: Option<u64>,
) -> std::result::Result<nostr::types::Timestamp, String> {
    if let Some(end) = ends_at
        && now_secs >= end
        && prev_vote_created_at.is_some()
    {
        return Err("This poll has ended; votes can no longer be changed.".to_string());
    }
    let ts = match prev_vote_created_at {
        Some(prev) => nostrblue_protocol::event::next_monotonic_created_at(prev, now_secs),
        None => nostr::types::Timestamp::from(now_secs),
    };
    if let Some(end) = ends_at
        && ts.as_secs() > end
    {
        return Err("This poll has ended; vote timestamp would exceed end time.".to_string());
    }
    Ok(ts)
}

/// Filter untrusted poll relay URLs from `kind:1068` events to connectable public
/// relays only (blocking private/loopback/SSRF URLs).
fn filter_connectable_poll_relays(poll_relays: &[nostr::types::url::RelayUrl]) -> Vec<String> {
    let mut out = Vec::new();
    for r in poll_relays {
        let s = r.to_string();
        if crate::stores::relay::coverage::is_connectable_public_relay_url(&s)
            && !out
                .iter()
                .any(|u: &String| u.trim_end_matches('/') == s.trim_end_matches('/'))
        {
            out.push(s);
        }
    }
    out
}

/// Publish a poll vote (Kind 1018) with relay feedback
/// NIP-88: https://github.com/nostr-protocol/nips/blob/master/88.md
/// Votes are published to the relays specified in the poll event
pub async fn publish_poll_vote_tracked(
    poll_id: nostr::event::EventId,
    response: nostr::nips::nip88::PollResponse,
    poll_relays: Vec<nostr::types::url::RelayUrl>,
    prev_vote_created_at: Option<u64>,
    ends_at: Option<u64>,
) -> std::result::Result<PublishResult, String> {
    if !*HAS_SIGNER.peek() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let referenced_poll_id = match &response {
        nostr::nips::nip88::PollResponse::SingleChoice {
            poll_id: ref_id, ..
        } => ref_id,
        nostr::nips::nip88::PollResponse::MultipleChoice {
            poll_id: ref_id, ..
        } => ref_id,
    };
    if *referenced_poll_id != poll_id {
        return Err(format!(
            "Poll ID mismatch: expected {}, but PollResponse references {}",
            poll_id.to_hex(),
            referenced_poll_id.to_hex(),
        ));
    }
    let vote_ts = resolve_poll_vote_timestamp(
        prev_vote_created_at,
        crate::platform::timestamp::now_secs(),
        ends_at,
    )?;
    log::info!("Publishing poll vote for poll: {}", poll_id.to_hex());
    let builder = response.into_event_builder().custom_created_at(vote_ts);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign poll vote: {}", e))?;
    let event_id = event.id.to_hex();
    let mut metadata = std::collections::HashMap::new();
    let safe_poll_relays = filter_connectable_poll_relays(&poll_relays);
    let target_relays: Option<Vec<String>> = if !safe_poll_relays.is_empty() {
        let mut combined = safe_poll_relays;
        for w in crate::stores::relay::get_write_relays() {
            if !combined.iter().any(|u| u.trim_end_matches('/') == w.trim_end_matches('/')) {
                combined.push(w);
            }
        }
        metadata.insert(
            crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
            "1".to_string(),
        );
        Some(combined)
    } else {
        None
    };
    let queue_id = crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Poll,
        target_relays,
        metadata,
    ).await;
    log::info!("Poll vote enqueued: {} (queue: {})", event_id, queue_id);
    Ok(PublishResult::queued(queue_id, event_id))
}
/// Publish a poll vote (Kind 1018) following NIP-88
/// For relay feedback, use publish_poll_vote_tracked instead
pub async fn publish_poll_vote(
    poll_id: nostr::event::EventId,
    response: nostr::nips::nip88::PollResponse,
    poll_relays: Vec<nostr::types::url::RelayUrl>,
    prev_vote_created_at: Option<u64>,
    ends_at: Option<u64>,
) -> std::result::Result<String, String> {
    publish_poll_vote_tracked(poll_id, response, poll_relays, prev_vote_created_at, ends_at)
        .await
        .map(|result| result.event_id)
}
/// Publish a poll (Kind 1068) with relay feedback and optional [`PublishOptions`].
pub async fn publish_poll_with_options(
    title: String,
    poll_type: nostr::nips::nip88::PollType,
    options: Vec<nostr::nips::nip88::PollOption>,
    relays: Vec<String>,
    ends_at: Option<nostr::types::time::Timestamp>,
    hashtags: Vec<String>,
    publish_opts: super::publish_options::PublishOptions,
) -> std::result::Result<PublishResult, String> {
    if !*HAS_SIGNER.peek() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    if title.trim().is_empty() {
        return Err("Poll title cannot be empty".to_string());
    }
    if options.len() < 2 {
        return Err("Poll must have at least 2 options".to_string());
    }
    if options.len() > 10 {
        return Err("Poll cannot have more than 10 options".to_string());
    }
    log::info!("Publishing poll: {}", title);
    let relay_urls: Vec<nostr::types::url::RelayUrl> = relays
        .into_iter()
        .filter_map(|r| match nostr::types::url::RelayUrl::parse(&r) {
            Ok(url) => Some(url),
            Err(e) => {
                log::warn!("Invalid relay URL skipped: {} ({})", r, e);
                None
            }
        })
        .collect();
    let poll = nostr::nips::nip88::Poll {
        title: title.clone(),
        r#type: poll_type,
        options,
        relays: relay_urls.clone(),
        ends_at,
    };
    use nostr::event::Tag;
    let clean_tags = super::publish_options::normalize_hashtags(hashtags);
    let mut extra_tags: Vec<Tag> = clean_tags.iter().cloned().map(Tag::hashtag).collect();
    extra_tags.extend(super::publish_options::extract_text_enrichment_tags(&title));
    extra_tags.extend(publish_opts.to_nostr_tags());
    super::publish_options::dedupe_p_tags(&mut extra_tags);
    let builder = poll.into_event_builder().tags(extra_tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign poll: {}", e))?;
    let event_id = event.id.to_hex();
    let mut metadata = std::collections::HashMap::new();
    let target_relays: Option<Vec<String>> = if !relay_urls.is_empty() {
        let mut combined: Vec<String> = relay_urls.iter().map(|r| r.to_string()).collect();
        for w in crate::stores::relay::get_write_relays() {
            if !combined.iter().any(|u| u.trim_end_matches('/') == w.trim_end_matches('/')) {
                combined.push(w);
            }
        }
        metadata.insert(
            crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
            "1".to_string(),
        );
        Some(combined)
    } else {
        None
    };
    let queue_id = crate::stores::publish_queue::enqueue(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Poll,
        target_relays,
        metadata,
    ).await;
    if publish_opts.promote_to_feed
        && let Ok(bech) = nostr::nips::nip19::Nip19Event::new(event.id)
            .author(event.pubkey)
            .to_bech32()
    {
        let _ = super::publish_options::promote_event_to_feed(
            &title,
            &bech,
            &clean_tags,
            publish_opts.content_warning.clone(),
        )
        .await;
    }
    log::info!(
        "Poll '{}' enqueued: {} (queue: {})",
        title,
        event_id,
        queue_id
    );
    Ok(PublishResult::queued_with_event(queue_id, event))
}
/// Publish a poll (Kind 1068) with relay feedback
/// NIP-88: https://github.com/nostr-protocol/nips/blob/master/88.md
pub async fn publish_poll_tracked(
    title: String,
    poll_type: nostr::nips::nip88::PollType,
    options: Vec<nostr::nips::nip88::PollOption>,
    relays: Vec<String>,
    ends_at: Option<nostr::types::time::Timestamp>,
    hashtags: Vec<String>,
) -> std::result::Result<PublishResult, String> {
    publish_poll_with_options(
        title,
        poll_type,
        options,
        relays,
        ends_at,
        hashtags,
        super::publish_options::PublishOptions::default(),
    )
    .await
}
/// Publish a poll (Kind 1068) following NIP-88
/// For relay feedback, use publish_poll_tracked instead
pub async fn publish_poll(
    title: String,
    poll_type: nostr::nips::nip88::PollType,
    options: Vec<nostr::nips::nip88::PollOption>,
    relays: Vec<String>,
    ends_at: Option<nostr::types::time::Timestamp>,
    hashtags: Vec<String>,
) -> std::result::Result<String, String> {
    publish_poll_tracked(title, poll_type, options, relays, ends_at, hashtags)
        .await
        .map(|result| result.event_id)
}

/// Publish a zap poll (Kind 6969) with optional [`PublishOptions`].
pub async fn publish_zap_poll_with_options(
    params: crate::utils::nips::zap_poll::ZapPollBuildParams,
    relays: Vec<String>,
    publish_opts: super::publish_options::PublishOptions,
) -> std::result::Result<PublishResult, String> {
    if !*HAS_SIGNER.peek() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let question_for_promote = params.question.clone();
    let hashtags_for_promote = params.hashtags.clone();
    let mut builder = crate::utils::nips::zap_poll::build_zap_poll_event(&params)?;
    let extra_tags = publish_opts.to_nostr_tags();
    if !extra_tags.is_empty() {
        builder = builder.tags(extra_tags);
    }
    let relay_urls: Vec<nostr::types::url::RelayUrl> = relays
        .into_iter()
        .filter_map(|r| match nostr::types::url::RelayUrl::parse(&r) {
            Ok(url) => Some(url),
            Err(e) => {
                log::warn!("Invalid relay URL skipped: {} ({})", r, e);
                None
            }
        })
        .collect();
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign zap poll: {}", e))?;
    let event_id = event.id.to_hex();
    let target_relays: Option<Vec<String>> = if !relay_urls.is_empty() {
        Some(relay_urls.iter().map(|r| r.to_string()).collect())
    } else {
        None
    };
    let queue_id = crate::stores::publish_queue::enqueue(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Poll,
        target_relays,
        std::collections::HashMap::new(),
    )
    .await;
    if publish_opts.promote_to_feed
        && let Ok(bech) = nostr::nips::nip19::Nip19Event::new(event.id)
            .author(event.pubkey)
            .to_bech32()
    {
        let _ = super::publish_options::promote_event_to_feed(
            &question_for_promote,
            &bech,
            &hashtags_for_promote,
            publish_opts.content_warning.clone(),
        )
        .await;
    }
    log::info!(
        "Zap poll '{}' enqueued: {} (queue: {})",
        params.question,
        event_id,
        queue_id
    );
    Ok(PublishResult::queued_with_event(queue_id, event))
}

/// Publish a zap poll (Kind 6969) with relay feedback.
pub async fn publish_zap_poll_tracked(
    params: crate::utils::nips::zap_poll::ZapPollBuildParams,
    relays: Vec<String>,
) -> std::result::Result<PublishResult, String> {
    publish_zap_poll_with_options(
        params,
        relays,
        super::publish_options::PublishOptions::default(),
    )
    .await
}

/// Publish a zap poll (Kind 6969).
pub async fn publish_zap_poll(
    params: crate::utils::nips::zap_poll::ZapPollBuildParams,
    relays: Vec<String>,
) -> std::result::Result<String, String> {
    publish_zap_poll_tracked(params, relays)
        .await
        .map(|result| result.event_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_poll_vote_timestamp_bumps_monotonically_and_caps_at_ends_at() {
        let ts = resolve_poll_vote_timestamp(Some(1_700_000_000), 1_700_000_000, Some(1_700_000_100))
            .expect("monotonic bump within ends_at");
        assert_eq!(ts.as_secs(), 1_700_000_001);

        assert!(resolve_poll_vote_timestamp(Some(1_700_000_000), 1_700_000_100, Some(1_700_000_100)).is_err());
        assert!(resolve_poll_vote_timestamp(Some(1_700_000_100), 1_700_000_050, Some(1_700_000_100)).is_err());

        let first = resolve_poll_vote_timestamp(None, 1_700_000_050, Some(1_700_000_100))
            .expect("first vote");
        assert_eq!(first.as_secs(), 1_700_000_050);

        assert!(resolve_poll_vote_timestamp(None, 1_700_000_101, Some(1_700_000_100)).is_err());
    }

    #[test]
    fn filter_connectable_poll_relays_drops_private_and_local_urls() {
        let relays = vec![
            nostr::types::url::RelayUrl::parse("wss://relay.damus.io").unwrap(),
            nostr::types::url::RelayUrl::parse("ws://127.0.0.1:7777").unwrap(),
            nostr::types::url::RelayUrl::parse("wss://192.168.1.10/relay").unwrap(),
            nostr::types::url::RelayUrl::parse("wss://relay.damus.io/").unwrap(),
        ];
        let safe = filter_connectable_poll_relays(&relays);
        assert_eq!(safe, vec!["wss://relay.damus.io".to_string()]);
    }
}
