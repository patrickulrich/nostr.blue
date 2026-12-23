//! Code Snippets Service
//!
//! Handles fetching and publishing NIP-C0 Code Snippet events (Kind 1337).
use crate::services::git_hosting::relay_routing::{
    fetch_code_events_with_db_merge, publish_code_event, search_code_events,
};
use crate::stores::code_store::{cache_snippet_events, get_cached_snippet};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{decode_event_id, DisplaySnippet};
use nostr_sdk::prelude::*;

/// Fetch a snippet by its event ID (`note1`, `nevent1`, or hex), normalizing the
/// cache lookup to hex so bech32 refs hit the in-memory cache immediately.
pub async fn fetch_snippet(event_ref: &str) -> Result<DisplaySnippet, String> {
    let event_id =
        decode_event_id(event_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    let hex_id = event_id.to_hex();
    if let Some(snippet) = get_cached_snippet(&hex_id) {
        return Ok(snippet);
    }
    let mut relays = Vec::new();
    if let Ok((_, _, _, hints)) = crate::utils::nip34::decode_nevent(event_ref) {
        relays.extend(hints.into_iter().map(|r| r.to_string()));
    }
    let filter = Filter::new().id(event_id).kind(Kind::CodeSnippet);
    let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch snippet: {e}"))?;
    cache_snippet_events(&events);
    get_cached_snippet(&hex_id).ok_or_else(|| "Snippet not found".to_string())
}

/// Alias for fetch_snippet - fetch by event ID
pub async fn fetch_snippet_by_id(event_ref: &str) -> Result<DisplaySnippet, String> {
    fetch_snippet(event_ref).await
}

/// Fetch snippets by author
pub async fn fetch_user_snippets(
    pubkey: &PublicKey,
    limit: usize,
) -> Result<Vec<DisplaySnippet>, String> {
    let filter = Filter::new()
        .kind(Kind::CodeSnippet)
        .author(*pubkey)
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch snippets: {e}"))?;
    cache_snippet_events(&events);
    Ok(events
        .iter()
        .filter_map(DisplaySnippet::from_event)
        .collect())
}

/// Fetch recent snippets
pub async fn fetch_recent_snippets(limit: usize) -> Result<Vec<DisplaySnippet>, String> {
    let filter = Filter::new().kind(Kind::CodeSnippet).limit(limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch snippets: {e}"))?;
    cache_snippet_events(&events);
    Ok(events
        .iter()
        .filter_map(DisplaySnippet::from_event)
        .collect())
}

/// Fetch snippets by language
pub async fn fetch_snippets_by_language(
    language: &str,
    limit: usize,
) -> Result<Vec<DisplaySnippet>, String> {
    let filter = Filter::new()
        .kind(Kind::CodeSnippet)
        .custom_tag(
            SingleLetterTag::from_char('l').unwrap(),
            language.to_ascii_lowercase(),
        )
        .limit(limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch snippets: {e}"))?;
    cache_snippet_events(&events);
    Ok(events
        .iter()
        .filter_map(DisplaySnippet::from_event)
        .collect())
}

/// Search snippets by text via NIP-50 search relays
pub async fn search_snippets(
    query: Option<&str>,
    limit: usize,
) -> Result<Vec<DisplaySnippet>, String> {
    let mut filter = Filter::new().kind(Kind::CodeSnippet).limit(limit);
    if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
        filter = filter.search(q);
    }
    let events = search_code_events(filter)
        .await
        .map_err(|e| format!("Failed to search snippets: {e}"))?;
    cache_snippet_events(&events);
    Ok(events
        .iter()
        .filter_map(DisplaySnippet::from_event)
        .collect())
}

/// Publish a new code snippet (NIP-C0 Kind 1337)
#[allow(clippy::too_many_arguments)]
pub async fn publish_snippet(
    code: &str,
    language: Option<&str>,
    name: Option<&str>,
    extension: Option<&str>,
    description: Option<&str>,
    runtime: Option<&str>,
    license: Option<&str>,
    dependencies: &[&str],
    repo_url: Option<&str>,
) -> Result<EventId, String> {
    publish_snippet_with_tags(
        code,
        language,
        name,
        extension,
        description,
        runtime,
        license,
        dependencies,
        repo_url,
        &[],
    )
    .await
}

/// Publish a new code snippet (NIP-C0 Kind 1337) with extra Nostr options tags
#[allow(clippy::too_many_arguments)]
pub async fn publish_snippet_with_tags(
    code: &str,
    language: Option<&str>,
    name: Option<&str>,
    extension: Option<&str>,
    description: Option<&str>,
    runtime: Option<&str>,
    license: Option<&str>,
    dependencies: &[&str],
    repo_url: Option<&str>,
    extra_tags: &[Tag],
) -> Result<EventId, String> {
    use nostr::nips::nipc0::CodeSnippet;
    let mut snippet = CodeSnippet::new(code);
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        snippet = snippet.language(lang.to_ascii_lowercase());
    }
    if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) {
        snippet = snippet.name(n);
    }
    if let Some(ext) = extension
        .map(|e| e.trim().trim_start_matches('.'))
        .filter(|s| !s.is_empty())
    {
        snippet = snippet.extension(ext.to_ascii_lowercase());
    }
    if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
        snippet = snippet.description(desc);
    }
    if let Some(rt) = runtime.map(str::trim).filter(|s| !s.is_empty()) {
        snippet = snippet.runtime(rt);
    }
    if let Some(lic) = license.map(str::trim).filter(|s| !s.is_empty()) {
        snippet = snippet.license(lic);
    }
    for dep in dependencies {
        let cleaned = dep.trim();
        if !cleaned.is_empty() {
            snippet = snippet.dependencies(cleaned);
        }
    }
    if let Some(repo) = repo_url.map(str::trim).filter(|s| !s.is_empty()) {
        snippet = snippet.repo(repo);
    }
    let builder = snippet
        .into_event_builder()
        .tag(Tag::custom(
            "alt",
            [format!("Code snippet: {}", name.unwrap_or("Untitled"))],
        ))
        .tags(extra_tags.iter().cloned());
    let event = publish_code_event(builder, &[], QueueEventType::GitHosting).await?;
    cache_snippet_events(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Delete a snippet (publish NIP-09 deletion event with `e` + `k = 1337`)
pub async fn delete_snippet(event_id: EventId) -> Result<(), String> {
    use nostr::nips::nip09::EventDeletionRequest;
    let request = EventDeletionRequest::new()
        .id(event_id)
        .reason("Snippet deleted");
    let builder = request
        .into_event_builder()
        .tag(Tag::custom("k", [Kind::CodeSnippet.as_u16().to_string()]));
    publish_code_event(builder, &[], QueueEventType::GitHosting).await?;
    crate::stores::code_store::CODE_SNIPPETS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(&event_id.to_hex());
    Ok(())
}
