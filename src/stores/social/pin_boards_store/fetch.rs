use super::*;
use crate::services::aggregation::{
    prime_zap_recipient_pubkeys, resolve_coordinate_zap_recipients,
    verified_zap_for_coordinate_recipients,
};

/// Determine the accurate content type for a pin by fetching the referenced event.
/// This is needed because Kind 30023 can be either an article or a recipe (identified by `nostrcooking` tag).
/// Returns the inferred type if fetch fails or referenced event doesn't change the inference.
pub async fn fetch_pin_content_type(pin: &Pin) -> PinContentType {
    if let PinReference::Coordinate { address, .. } = &pin.reference {
        let coord_opt = if address.starts_with("naddr1") {
            Coordinate::from_bech32(address).ok()
        } else {
            Coordinate::parse(address).ok()
        };
        if let Some(coord) = coord_opt
            && coord.kind.as_u16() == 30023 {
                let filter = Filter::new()
                    .kind(coord.kind)
                    .author(coord.public_key)
                    .identifier(&coord.identifier)
                    .limit(1);
                if let Ok(events) =
                    nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5)).await
                    && let Some(event) = events.first() {
                    if event.tags.hashtags().any(|tag| {
                        let lower = tag.to_ascii_lowercase();
                        lower == crate::utils::recipe::RECIPE_TAG_PREFIX
                            || lower == crate::utils::recipe::RECIPE_TAG_PREFIX_ALT
                    }) {
                        return PinContentType::Recipe;
                    }
                        return PinContentType::Article;
                    }
            }
    }
    pin.content_type()
}

/// Enrich a list of pins with accurate content types by fetching referenced events.
/// For Kind 30023 references, this checks if they are recipes or articles.
pub async fn enrich_pins_content_types(pins: &[Pin]) -> Vec<(String, PinContentType)> {
    use futures::future::join_all;
    let futures: Vec<_> = pins
        .iter()
        .filter(|pin| {
            if let PinReference::Coordinate { address, .. } = &pin.reference {
                if address.starts_with("30023:") {
                    return true;
                }
                if address.starts_with("naddr1")
                    && let Ok(coord) = Coordinate::from_bech32(address) {
                        return coord.kind.as_u16() == 30023;
                    }
                false
            } else {
                false
            }
        })
        .map(|pin| {
            let event_id = pin.event_id.clone();
            async move {
                let content_type = fetch_pin_content_type(pin).await;
                (event_id, content_type)
            }
        })
        .collect();
    join_all(futures).await
}

/// Fetch metadata for a pin by retrieving the referenced event.
/// Extracts title, image, and summary from the referenced event's tags.
pub async fn fetch_pin_metadata(pin: &Pin) -> PinMetadata {
    match &pin.reference {
        PinReference::Coordinate { address, .. } => {
            let coord_opt = if address.starts_with("naddr1") {
                Coordinate::from_bech32(address).ok()
            } else {
                Coordinate::parse(address).ok()
            };
            if let Some(coord) = coord_opt {
                let filter = Filter::new()
                    .kind(coord.kind)
                    .author(coord.public_key)
                    .identifier(&coord.identifier)
                    .limit(1);
                if let Ok(events) =
                    nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5)).await
                    && let Some(event) = events.first() {
                        return extract_event_metadata(event, coord.kind.as_u16());
                    }
            }
            PinMetadata::default()
        }
        PinReference::Event { id, .. } => {
            if let Ok(event_id) = EventId::from_hex(id) {
                let filter = Filter::new().id(event_id).limit(1);
                if let Ok(events) =
                    nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5)).await
                    && let Some(event) = events.first() {
                        return extract_event_metadata(event, event.kind.as_u16());
                    }
            }
            PinMetadata::default()
        }
        PinReference::External { .. } => PinMetadata::default(),
    }
}

/// Enrich a list of pins with full metadata by fetching referenced events.
/// This is more comprehensive than enrich_pins_content_types - it also gets image, title, summary.
pub async fn enrich_pins_metadata(pins: &[Pin]) -> std::collections::HashMap<String, PinMetadata> {
    use futures::future::join_all;
    use std::collections::HashMap;
    let futures: Vec<_> = pins
        .iter()
        .filter(|pin| !matches!(pin.reference, PinReference::External { .. }))
        .map(|pin| {
            let event_id = pin.event_id.clone();
            async move {
                let metadata = fetch_pin_metadata(pin).await;
                (event_id, metadata)
            }
        })
        .collect();
    let results = join_all(futures).await;
    results
        .into_iter()
        .filter(|(_, meta)| {
            meta.title.is_some() || meta.image.is_some() || meta.content_type.is_some()
        })
        .collect::<HashMap<_, _>>()
}

/// Fetch pinboards with aggregated DB + relay fetch
pub async fn fetch_pinboards(limit: usize) -> std::result::Result<Vec<Pinboard>, String> {
    *LOADING_PINBOARDS.write() = true;
    let filter = pinboards_filter(limit);
    let current_user = crate::stores::auth_store::get_pubkey();
    log::info!(
        "Discover: Fetching pinboards with filter kind={}, limit={}",
        KIND_PINBOARD,
        limit
    );
    let result = nostr_client::fetch_events_from_relays(filter, Duration::from_secs(15)).await;
    *LOADING_PINBOARDS.write() = false;
    match result {
        Ok(events) => {
            log::info!("Discover: Got {} raw events from relays", events.len());
            let unique_authors: std::collections::HashSet<_> =
                events.iter().map(|e| e.pubkey.to_hex()).collect();
            log::info!(
                "Discover: Events from {} unique authors",
                unique_authors.len()
            );
            let boards: Vec<Pinboard> = events
                .iter()
                .filter_map(|e| parse_pinboard_event(e, current_user.as_deref()))
                .collect();
            cache_pinboards(&boards);
            *PINBOARDS_INITIALIZED.write() = true;
            log::info!("Discover: Parsed {} pinboards successfully", boards.len());
            Ok(boards)
        }
        Err(e) => {
            log::error!("Discover: Failed to fetch pinboards: {}", e);
            Err(e)
        }
    }
}

/// Fetch pinboards with pagination
pub async fn fetch_pinboards_page(
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<Pinboard>, String> {
    let filter = pinboards_paginated_filter(limit, until);
    let current_user = crate::stores::auth_store::get_pubkey();
    let events = nostr_client::fetch_events_from_relays(filter, Duration::from_secs(15)).await?;
    let boards: Vec<Pinboard> = events
        .iter()
        .filter_map(|e| parse_pinboard_event(e, current_user.as_deref()))
        .collect();
    cache_pinboards(&boards);
    log::info!("Fetched {} pinboards (paginated)", boards.len());
    Ok(boards)
}

/// Fetch cookbooks (pinboards tagged with "cookbook")
pub async fn fetch_cookbooks(limit: usize) -> std::result::Result<Vec<Pinboard>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PINBOARD))
        .hashtag("cookbook")
        .limit(limit);
    let current_user = crate::stores::auth_store::get_pubkey();
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(15)).await?;
    let mut cookbooks: Vec<Pinboard> = events
        .iter()
        .filter_map(|e| parse_pinboard_event(e, current_user.as_deref()))
        .collect();
    cookbooks.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_pinboards(&cookbooks);
    log::info!("Fetched {} cookbooks", cookbooks.len());
    Ok(cookbooks)
}

/// Fetch the current user's cookbooks (pinboards tagged with "cookbook")
pub async fn fetch_user_cookbooks() -> std::result::Result<Vec<Pinboard>, String> {
    let current_user = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let pubkey = nostr::key::PublicKey::from_hex(&current_user)
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PINBOARD))
        .author(pubkey)
        .hashtag("cookbook");
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await?;
    let mut cookbooks: Vec<Pinboard> = events
        .iter()
        .filter_map(|e| parse_pinboard_event(e, Some(&current_user)))
        .collect();
    cookbooks.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_pinboards(&cookbooks);
    log::info!("Fetched {} user cookbooks", cookbooks.len());
    Ok(cookbooks)
}

/// Fetch a pinboard by naddr
pub async fn fetch_pinboard_by_naddr(naddr: &str) -> std::result::Result<Option<Pinboard>, String> {
    if let Some(cached) = get_cached_pinboard_by_naddr(naddr) {
        return Ok(Some(cached));
    }
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)?;
    let current_user = crate::stores::auth_store::get_pubkey();
    let event = nostr_client::fetch_event_by_coordinate_with_relays(
        parsed.kind,
        parsed.pubkey,
        parsed.identifier,
        parsed.relay_hints,
    )
    .await?;
    if let Some(event) = event
        && let Some(board) = parse_pinboard_event(&event, current_user.as_deref()) {
            cache_pinboard(board.clone());
            return Ok(Some(board));
        }
    Ok(None)
}

/// Fetch pins for a board
pub async fn fetch_pins_for_board(board_a_tag: &str) -> std::result::Result<Vec<Pin>, String> {
    let filter = pins_for_board_filter(board_a_tag, 500);
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(15)).await?;
    let mut pins: Vec<Pin> = events.iter().filter_map(parse_pin_event).collect();
    pins.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_pins(&pins);
    log::info!("Fetched {} pins for board {}", pins.len(), board_a_tag);
    Ok(pins)
}

/// Fetch only the board owner's pins for a board
pub async fn fetch_owner_pins_for_board(
    board_a_tag: &str,
    owner_pubkey: &str,
) -> std::result::Result<Vec<Pin>, String> {
    let pk = PublicKey::parse(owner_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = pins_by_author_for_board_filter(pk, board_a_tag, 500);
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(15)).await?;
    let mut pins: Vec<Pin> = events.iter().filter_map(parse_pin_event).collect();
    pins.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_pins(&pins);
    log::info!(
        "Fetched {} owner pins for board {}",
        pins.len(),
        board_a_tag
    );
    Ok(pins)
}

/// Fetch pins for a board with flexible author filtering
///
/// Modes:
/// - `owner_pubkey: Some(pk)` = Only owner's pins (default mode)
/// - `owner_pubkey: None` + `allowed_authors: Some(vec)` = Specific collaborators only
/// - `owner_pubkey: None` + `allowed_authors: None` = All pins (full collaborative mode)
pub async fn fetch_pins_for_board_filtered(
    board_a_tag: &str,
    owner_pubkey: Option<&str>,
    allowed_authors: Option<Vec<String>>,
) -> std::result::Result<Vec<Pin>, String> {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_PIN))
        .custom_tag(SingleLetterTag::from_char('A').unwrap(), board_a_tag)
        .limit(500);
    if let Some(owner) = owner_pubkey {
        let pk = PublicKey::parse(owner).map_err(|e| format!("Invalid owner pubkey: {}", e))?;
        filter = filter.author(pk);
    } else if let Some(ref authors) = allowed_authors {
        let pks: Vec<PublicKey> = authors
            .iter()
            .filter_map(|a| PublicKey::parse(a).ok())
            .collect();
        if pks.is_empty() {
            // Fail closed: an explicit author allowlist with zero valid pubkeys
            // must return empty rather than omitting `.authors()` and widening to all authors.
            return Ok(Vec::new());
        }
        filter = filter.authors(pks);
    }
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(15)).await?;
    let mut pins: Vec<Pin> = events.iter().filter_map(parse_pin_event).collect();
    pins.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_pins(&pins);
    let mode = if owner_pubkey.is_some() {
        "owner-only"
    } else if allowed_authors.is_some() {
        "filtered-authors"
    } else {
        "all-authors"
    };
    log::info!(
        "Fetched {} pins for board {} (mode: {})",
        pins.len(),
        board_a_tag,
        mode
    );
    Ok(pins)
}

/// Fetch a pinboard with its pins (two-stage loading)
pub async fn fetch_pinboard_with_pins(
    naddr: &str,
) -> std::result::Result<Option<PinboardWithPins>, String> {
    let board = match fetch_pinboard_by_naddr(naddr).await? {
        Some(b) => b,
        None => return Ok(None),
    };
    let pins = fetch_pins_for_board(&board.a_tag).await?;
    Ok(Some(PinboardWithPins { board, pins }))
}

/// Fetch pinboards by author
pub async fn fetch_pinboards_by_author(
    pubkey: &str,
    limit: usize,
) -> std::result::Result<Vec<Pinboard>, String> {
    let pk = PublicKey::parse(pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = pinboards_by_author_filter(pk, limit);
    let current_user = crate::stores::auth_store::get_pubkey();
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(15)).await?;
    let boards: Vec<Pinboard> = events
        .iter()
        .filter_map(|e| parse_pinboard_event(e, current_user.as_deref()))
        .collect();
    cache_pinboards(&boards);
    log::info!("Fetched {} pinboards for author {}", boards.len(), pubkey);
    Ok(boards)
}

/// Fetch current user's pinboards
pub async fn fetch_my_pinboards() -> std::result::Result<Vec<Pinboard>, String> {
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    fetch_pinboards_by_author(&pubkey, 100).await
}

/// Fetch all pins by the current user and populate the O(1) `USER_PINS_BY_TARGET` store.
pub async fn fetch_my_pins() -> std::result::Result<Vec<Pin>, String> {
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pk = PublicKey::parse(&pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = pins_by_author_filter(pk, 500);
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(15)).await?;
    // Deduplicate addressable pins by d_tag keeping newest `(created_at, Reverse(id))`.
    let mut newest_by_d: std::collections::HashMap<String, Pin> = std::collections::HashMap::new();
    let mut legacy_pins: Vec<Pin> = Vec::new();
    for ev in &events {
        if let Some(pin) = parse_pin_event(ev) {
            if pin.d_tag.is_empty() {
                legacy_pins.push(pin);
            } else {
                let replace = newest_by_d
                    .get(&pin.d_tag)
                    .map(|cur| (cur.created_at, &cur.event_id) < (pin.created_at, &pin.event_id))
                    .unwrap_or(true);
                if replace {
                    newest_by_d.insert(pin.d_tag.clone(), pin);
                }
            }
        }
    }
    let mut pins: Vec<Pin> = newest_by_d.into_values().chain(legacy_pins).collect();
    pins.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_pins(&pins);
    if dioxus_core::Runtime::try_current().is_some() {
        for pin in &pins {
            let key = if pin.d_tag.is_empty() {
                pin.reference.d_tag_value()
            } else {
                pin.d_tag.clone()
            };
            USER_PINS_BY_TARGET
                .resolve()
                .insert_entry(key, pin.board_addresses.clone());
        }
        *USER_PINS_HYDRATED.write() = true;
    }
    log::info!("Fetched {} pins for current user", pins.len());
    Ok(pins)
}

/// RAII single-flight lock guard for [`hydrate_user_pins_if_needed`].
/// Automatically releases [`USER_PINS_HYDRATING`] on completion, error, cancellation, or panic.
struct HydrationFlightGuard;

impl HydrationFlightGuard {
    fn try_acquire() -> Option<Self> {
        USER_PINS_HYDRATING
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .ok()
            .map(|_| Self)
    }
}

impl Drop for HydrationFlightGuard {
    fn drop(&mut self) {
        USER_PINS_HYDRATING.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Hydrate `USER_PINS_BY_TARGET` once per signed-in session (O(1) saved-state checks).
/// Single-flight guarded so mounting many feed cards with `PinSaveButton` at once
/// issues at most one `fetch_my_pins()` request.
pub async fn hydrate_user_pins_if_needed() {
    if !*nostr_client::CLIENT_INITIALIZED.peek()
        || !*nostr_client::HAS_SIGNER.peek()
        || *USER_PINS_HYDRATED.peek()
    {
        return;
    }
    let Some(_flight_guard) = HydrationFlightGuard::try_acquire() else {
        return;
    };
    if *USER_PINS_HYDRATED.peek() {
        return;
    }
    if let Err(e) = fetch_my_pins().await {
        log::debug!("hydrate_user_pins_if_needed skipped: {e}");
    }
}

/// Fetch pinboards tagged for a specific Design Guide §15 domain preset (Cookbooks, Trip Boards, Moodboards, etc.).
pub async fn fetch_pinboards_by_domain(
    domain: BoardDomainId,
    limit: usize,
) -> std::result::Result<Vec<Pinboard>, String> {
    let preset = preset_for(domain);
    if preset.canonical_tag.is_empty() {
        return fetch_pinboards(limit).await;
    }
    let filter = pinboards_by_hashtag_filter(preset.canonical_tag, limit);
    let current_user = crate::stores::auth_store::get_pubkey();
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(12)).await?;
    let mut boards: Vec<Pinboard> = events
        .iter()
        .filter_map(|e| parse_pinboard_event(e, current_user.as_deref()))
        .collect();
    boards.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_pinboards(&boards);
    Ok(boards)
}

/// Fetch pinboards authored by a list of pubkeys (powers Following tab).
pub async fn fetch_pinboards_by_authors(
    pubkeys: &[String],
    limit: usize,
) -> std::result::Result<Vec<Pinboard>, String> {
    let pks: Vec<PublicKey> = pubkeys
        .iter()
        .filter_map(|pk| PublicKey::parse(pk).ok())
        .collect();
    if pks.is_empty() {
        return Ok(Vec::new());
    }
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PINBOARD))
        .authors(pks)
        .limit(limit);
    let current_user = crate::stores::auth_store::get_pubkey();
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(15)).await?;
    let mut boards: Vec<Pinboard> = events
        .iter()
        .filter_map(|e| parse_pinboard_event(e, current_user.as_deref()))
        .collect();
    boards.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    cache_pinboards(&boards);
    Ok(boards)
}

/// Reverse `#d` lookup on `kind 39067` to discover other boards pinning the same target
/// ("Also pinned on N boards" in PinDetailModal).
pub async fn fetch_boards_for_target(
    d_tag: &str,
    limit: usize,
) -> std::result::Result<Vec<Pinboard>, String> {
    if d_tag.is_empty() {
        return Ok(Vec::new());
    }
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PIN))
        .identifier(d_tag)
        .limit(limit);
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(8)).await?;
    let mut board_coords: Vec<String> = Vec::new();
    for ev in &events {
        if let Some(pin) = parse_pin_event(ev) {
            for addr in pin.board_addresses {
                if addr.starts_with("30067:") && !board_coords.contains(&addr) {
                    board_coords.push(addr);
                }
            }
        }
    }
    let mut boards = Vec::new();
    for coord_str in board_coords.into_iter().take(12) {
        if let Some(cached) = get_cached_pinboard(&coord_str) {
            boards.push(cached);
            continue;
        }
        if let Ok(coord) = Coordinate::parse(&coord_str)
            && let Ok(naddr) = coord.to_bech32()
            && let Ok(Some(board)) = fetch_pinboard_by_naddr(&naddr).await
        {
            boards.push(board);
        }
    }
    Ok(boards)
}

/// NIP-50 search for pinboards combined with local cache matches.
pub async fn search_pinboards_remote(
    query: &str,
    limit: usize,
) -> std::result::Result<Vec<Pinboard>, String> {
    let trimmed = query.trim();
    if trimmed.len() < 2 {
        return Ok(Vec::new());
    }
    let mut results = search_pinboards_local(trimmed);
    let mut seen: std::collections::HashSet<String> =
        results.iter().map(|b| b.a_tag.clone()).collect();
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PINBOARD))
        .search(trimmed)
        .limit(limit);
    let current_user = crate::stores::auth_store::get_pubkey();
    if let Ok(events) = nostr_client::fetch_events_from_relays(filter, Duration::from_secs(6)).await {
        for ev in &events {
            if let Some(board) = parse_pinboard_event(ev, current_user.as_deref())
                && seen.insert(board.a_tag.clone())
            {
                cache_pinboard(board.clone());
                results.push(board);
            }
        }
    }
    results.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(results)
}

/// Search pinboards by title/description (local cache search)
pub fn search_pinboards_local(query: &str) -> Vec<Pinboard> {
    let query_lower = query.to_lowercase();
    let cache = PINBOARDS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .filter(|(_, board)| {
            board.title.to_lowercase().contains(&query_lower)
                || board
                    .description
                    .as_ref()
                    .is_some_and(|d| d.to_lowercase().contains(&query_lower))
                || board
                    .tags
                    .iter()
                    .any(|t| t.to_lowercase().contains(&query_lower))
        })
        .map(|(_, board)| board.clone())
        .collect()
}

/// Fetch reactions for a pinboard
pub async fn fetch_pinboard_reactions(
    a_tag: &str,
) -> std::result::Result<Vec<BoardReaction>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    let filter = pinboard_reactions_filter(a_tag, 500);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch reactions: {}", e))?;
    let reactions: Vec<BoardReaction> = events
        .iter()
        .map(|event| BoardReaction {
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            content: event.content.clone(),
            created_at: event.created_at.as_secs(),
        })
        .collect();
    Ok(reactions)
}

/// Fetch zap receipts for a pinboard
pub async fn fetch_pinboard_zaps(a_tag: &str) -> std::result::Result<Vec<BoardZap>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    let filter = pinboard_zaps_filter(a_tag, 500);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch zaps: {}", e))?;
    // Resolve allowed recipients (`{ board_author } ∪ zap splits`) and bind
    // BOTH the board coordinate (`a` tag) and allowed recipients.
    let allowed = resolve_coordinate_zap_recipients(Some(&client), a_tag).await;
    prime_zap_recipient_pubkeys(&allowed).await;
    let zaps: Vec<BoardZap> = events
        .iter()
        .filter_map(|event| {
            let (verified, _) =
                verified_zap_for_coordinate_recipients(event, Some(a_tag), Some(&allowed))?;
            let amount_msats = verified.amount_msats;
            if amount_msats == 0 {
                return None;
            }
            let sender_pubkey = verified.sender.map(|sender| sender.to_hex());
            let comment = extract_zap_comment(event);
            Some(BoardZap {
                event_id: event.id.to_hex(),
                sender_pubkey,
                amount_msats,
                comment,
                created_at: event.created_at.as_secs(),
            })
        })
        .collect();
    Ok(zaps)
}

/// Calculate total zap amount in sats for a pinboard
pub async fn fetch_pinboard_zap_total(a_tag: &str) -> std::result::Result<u64, String> {
    let zaps = fetch_pinboard_zaps(a_tag).await?;
    let total_msats: u64 = zaps.iter().map(|z| z.amount_msats).sum();
    Ok(total_msats / 1000)
}

/// Count reactions for a pinboard
pub async fn fetch_pinboard_reaction_count(a_tag: &str) -> std::result::Result<usize, String> {
    let reactions = fetch_pinboard_reactions(a_tag).await?;
    Ok(reactions.len())
}

/// Fetch both reaction count and current-user reacted state from a single query
pub async fn fetch_pinboard_reaction_state(
    a_tag: &str,
) -> std::result::Result<(usize, bool), String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey();
    let reactions = fetch_pinboard_reactions(a_tag).await?;
    let reacted = current_pubkey
        .as_ref()
        .map(|pubkey| reactions.iter().any(|r| &r.pubkey == pubkey))
        .unwrap_or(false);
    Ok((reactions.len(), reacted))
}

/// Check if current user has reacted to a pinboard
pub async fn has_user_reacted_to_pinboard(a_tag: &str) -> std::result::Result<bool, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let reactions = fetch_pinboard_reactions(a_tag).await?;
    Ok(reactions.iter().any(|r| r.pubkey == current_pubkey))
}

/// Extract comment from zap receipt
fn extract_zap_comment(event: &NostrEvent) -> Option<String> {
    for tag in event.tags.iter() {
        if tag.kind() == "description"
            && let Some(desc) = tag.content()
                && let Ok(zap_request) = serde_json::from_str::<serde_json::Value>(desc)
                    && let Some(content) = zap_request.get("content").and_then(|c| c.as_str())
                        && !content.is_empty() {
                            return Some(content.to_string());
                        }
    }
    None
}

/// Alias for old fetch function name
pub async fn fetch_pin_boards(limit: usize) -> std::result::Result<Vec<Pinboard>, String> {
    fetch_pinboards(limit).await
}

/// Alias for old fetch function name
pub async fn fetch_board_by_naddr(naddr: &str) -> std::result::Result<Option<Pinboard>, String> {
    fetch_pinboard_by_naddr(naddr).await
}

/// Alias for old fetch function name
pub async fn fetch_my_boards() -> std::result::Result<Vec<Pinboard>, String> {
    fetch_my_pinboards().await
}

#[cfg(test)]
mod hydration_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn single_flight_guard_deduplicates_and_resets_on_drop_and_logout() {
        clear_cache();
        assert!(!USER_PINS_HYDRATING.load(Ordering::Acquire));

        let first = HydrationFlightGuard::try_acquire();
        assert!(first.is_some(), "first caller should acquire the single-flight lock");
        assert!(USER_PINS_HYDRATING.load(Ordering::Acquire));

        let second = HydrationFlightGuard::try_acquire();
        assert!(second.is_none(), "concurrent caller must not acquire duplicate flight");

        drop(first);
        assert!(!USER_PINS_HYDRATING.load(Ordering::Acquire), "dropping guard must release lock");

        let after_drop = HydrationFlightGuard::try_acquire();
        assert!(after_drop.is_some(), "next caller after drop should acquire lock");

        clear_cache();
        assert!(!USER_PINS_HYDRATING.load(Ordering::Acquire), "logout clear_cache must reset flag");
        std::mem::forget(after_drop);
    }
}
