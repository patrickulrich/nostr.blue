use super::*;

pub async fn publish_pinboard(
    input: PinboardInput,
    existing_d_tag: Option<&str>,
) -> std::result::Result<String, String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish pinboard.".to_string());
    }
    let d_tag = existing_d_tag
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            // Titles made only of symbols (or empty) would slugify to "";
            // fall back to a random id so boards don't collide on "".
            let slug = crate::utils::slugify(&input.title);
            if slug.is_empty() {
                crate::utils::generate_option_id()
            } else {
                slug
            }
        });
    let mut tags: Vec<Tag> = vec![
        Tag::identifier(&d_tag),
        Tag::custom("title", vec![input.title.clone()]),
    ];
    if let Some(ref desc) = input.description {
        tags.push(Tag::custom("description",
            vec![desc.clone()],
        ));
    }
    if let Some(ref img) = input.image {
        tags.push(Tag::custom("image",
            vec![img.clone()],
        ));
    }
    for tag in &input.tags {
        tags.push(Tag::hashtag(tag));
    }
    for &kind_hint in &input.kind_hints {
        tags.push(Tag::custom("k", vec![kind_hint.to_string()]));
    }
    for attachment in &input.attachments {
        match attachment {
            BoardAttachment::Soundtrack {
                coordinate,
                relay_hint,
            } => {
                let canon =
                    canonicalize_coordinate(coordinate).unwrap_or_else(|| coordinate.clone());
                tags.push(Tag::custom(
                    "a",
                    vec![
                        canon,
                        relay_hint.clone().unwrap_or_default(),
                        "soundtrack".to_string(),
                    ],
                ));
            }
            BoardAttachment::Event {
                coordinate,
                relay_hint,
            } => {
                let canon =
                    canonicalize_coordinate(coordinate).unwrap_or_else(|| coordinate.clone());
                tags.push(Tag::custom(
                    "a",
                    vec![
                        canon,
                        relay_hint.clone().unwrap_or_default(),
                        "event".to_string(),
                    ],
                ));
            }
        }
    }
    if input.collaborative {
        tags.push(Tag::custom("collaborative",
            Vec::<String>::new(),
        ));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_PINBOARD), "").tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::PinBoard,
    )
    .await
    .map_err(|e| format!("Failed to sign pinboard: {}", e))?;
    let event_id = event.id.to_hex();
    log::info!("Pinboard published: {}", event_id);
    let pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get pubkey: {}", e))?;
    let naddr = nostr_client::make_naddr_with_hints(KIND_PINBOARD, &pubkey, &d_tag).await?;
    Ok(naddr)
}

/// Find the current user's existing pin for the same content reference
/// (same `d` coordinate). Pins are addressable (NIP-01), so re-pinning
/// replaces the prior event; the caller merges board A tags to avoid
/// silently removing the pin from earlier boards.
///
/// Always checks local DB + relay lookup (never trusting a stale partial
/// in-memory cache alone) and fails closed (`Err`) on read error so an
/// additive merge never silently overwrites earlier board memberships.
async fn fetch_my_existing_pin_boards(d_tag: &str) -> std::result::Result<Vec<String>, String> {
    let pubkey = match crate::stores::auth_store::get_pubkey() {
        Some(p) => p,
        None => return Ok(Vec::new()),
    };
    let pubkey = nostr::key::PublicKey::from_hex(&pubkey)
        .map_err(|e| format!("Invalid active pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_PIN))
        .author(pubkey)
        .identifier(d_tag)
        .limit(5);
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(5))
        .await
        .map_err(|e| format!("Failed to fetch existing pin boards before merging: {e}"))?;
    // Pick the newest addressable version by `(created_at, Reverse(id))`.
    let newest = events
        .iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)));
    let mut boards: Vec<String> = newest
        .and_then(parse_pin_event)
        .map(|pin| {
            pin.board_addresses
                .into_iter()
                .filter(|a| a.starts_with("30067:"))
                .collect()
        })
        .unwrap_or_default();
    // Also fold in any newer local optimistic state recorded in USER_PINS_BY_TARGET.
    if dioxus_core::Runtime::try_current().is_some()
        && let Some(local_boards) = USER_PINS_BY_TARGET.resolve().peek_entry(d_tag)
    {
        boards = union_board_addresses(boards, local_boards);
    }
    Ok(boards)
}

/// Resolve the final board set for a pin publish. Additive intent
/// (`merge_boards: true`, selector modals) unions the selection with the
/// pin's existing boards; authoritative intent (`merge_boards: false`, the
/// full pin form) uses the selection as-is so deselection actually removes
/// boards.
fn resolve_board_addresses(
    selected: Vec<String>,
    existing: Vec<String>,
    merge_boards: bool,
) -> Vec<String> {
    if merge_boards {
        union_board_addresses(selected, existing)
    } else {
        selected
    }
}

pub async fn publish_pin(input: PinInput) -> std::result::Result<String, String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish pin.".to_string());
    }
    // Spec: the pin d tag is derived from the referenced content and is
    // the first tag.
    let d_tag = input.reference.d_tag_value();
    // Re-pinning the same content replaces the prior pin event (addressable).
    // Additive callers (merge_boards=true — selector modals that only know
    // their own selection) union with the existing boards so the pin stays
    // on earlier boards; authoritative callers (merge_boards=false — the
    // full pin form) use their selection as-is so deselection works.
    let existing_boards = if input.merge_boards {
        fetch_my_existing_pin_boards(&d_tag).await?
    } else {
        Vec::new()
    };
    let board_addresses = resolve_board_addresses(
        input.board_addresses.clone(),
        existing_boards,
        input.merge_boards,
    );
    let mut tags: Vec<Tag> = vec![Tag::identifier(&d_tag)];
    for board_addr in &board_addresses {
        let coord_opt = if board_addr.starts_with("naddr1") {
            Coordinate::from_bech32(board_addr).ok()
        } else {
            Coordinate::parse(board_addr).ok()
        };
        if let Some(coord) = coord_opt {
            // Uppercase `A` tag (board reference); 0.45 Nip01Tag cannot
            // express uppercase, so emit the raw tag directly.
            tags.push(Tag::custom("A", vec![coord.to_string()]));
        } else {
            log::warn!("Failed to parse board address: {}", board_addr);
            tags.push(Tag::custom('A',
                vec![board_addr.clone()],
            ));
        }
    }
    match &input.reference {
        PinReference::Event { id, relay_hint } => {
            let mut vals = vec![id.clone()];
            if let Some(relay) = relay_hint {
                vals.push(relay.clone());
            }
            tags.push(Tag::custom('e',
                vals,
            ));
        }
        PinReference::Coordinate {
            address,
            relay_hint,
        } => {
            // NBIP-01 v1.1: always emit canonical `<kind>:<hex_pubkey>:<d>` in `a` tags
            // (never raw bech32 `naddr1...`).
            let canonical = canonicalize_coordinate(address).unwrap_or_else(|| address.clone());
            let mut vals = vec![canonical];
            if let Some(relay) = relay_hint {
                vals.push(relay.clone());
            }
            tags.push(Tag::custom('a', vals));
        }
        PinReference::External { content, hint } => {
            tags.push(Tag::from(nostr::nips::nip73::Nip73Tag::ExternalContent {
                content: content.clone(),
                hint: hint.as_ref().and_then(|h| Url::parse(h).ok()),
            }));
            tags.push(Tag::from(nostr::nips::nip73::Nip73Tag::Kind(content.kind())));
        }
    }
    if let Some(ref title) = input.title {
        tags.push(Tag::custom("title",
            vec![title.clone()],
        ));
    }
    if let Some(ref image) = input.image {
        tags.push(Tag::custom("image",
            vec![image.clone()],
        ));
    }
    if let Some(geo) = input.geo {
        tags.push(Tag::custom(
            "location",
            vec![format!("{:.6}", geo.lat), format!("{:.6}", geo.lon)],
        ));
        if let Some(hash) = geo.geohash(6) {
            tags.push(Tag::custom("g", vec![hash]));
        }
    }
    for tag in &input.tags {
        tags.push(Tag::hashtag(tag));
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_PIN), input.content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::PinBoard,
    )
    .await
    .map_err(|e| format!("Failed to sign pin: {}", e))?;
    let event_id = event.id.to_hex();
    if let Some(parsed) = parse_pin_event(&event) {
        cache_pin(parsed);
    }
    record_user_pin(d_tag, board_addresses);
    log::info!("Pin published: {}", event_id);
    Ok(event_id)
}

/// Remove a pin from a single board without deleting it from other boards or Pin Inbox.
///
/// Republishes `kind 39067` with the same `d`, target ref, metadata, and `A` tags
/// minus `board_a_tag`. Leaving zero `A` tags moves the pin into Pin Inbox.
pub async fn remove_pin_from_board(pin: &Pin, board_a_tag: &str) -> std::result::Result<String, String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached. Cannot update pin.".to_string());
    }
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if pin.pubkey != current_pubkey {
        return Err("You can only remove your own pins from a board".to_string());
    }
    let d_tag = if pin.d_tag.is_empty() {
        pin.reference.d_tag_value()
    } else {
        pin.d_tag.clone()
    };
    let latest_boards = fetch_my_existing_pin_boards(&d_tag)
        .await
        .unwrap_or_else(|_| pin.board_addresses.clone());
    let remaining = remove_board_from_addresses(&latest_boards, board_a_tag);
    let input = PinInput {
        board_addresses: remaining,
        merge_boards: false,
        reference: pin.reference.clone(),
        title: pin.title.clone(),
        image: pin.image.clone(),
        geo: pin.geo,
        content: pin.content.clone(),
        tags: pin.tags.clone(),
    };
    publish_pin(input).await
}

/// Delete a pin globally across ALL boards using NIP-09 (`a` + `e` + `k` tags).
pub async fn delete_pin(pin_event_id: &str) -> std::result::Result<(), String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached. Cannot delete pin.".to_string());
    }
    let event_id =
        EventId::from_hex(pin_event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    let cached_pin = PINS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(pin_event_id)
        .cloned();
    let mut deletion_request = EventDeletionRequest::new().id(event_id);
    if let Some(ref pin) = cached_pin
        && let Ok(pk) = PublicKey::from_hex(&pin.pubkey)
        && !pin.d_tag.is_empty()
    {
        let coord = Coordinate::new(Kind::Custom(KIND_PIN), pk).identifier(&pin.d_tag);
        deletion_request = deletion_request.coordinate(coord);
    }
    let builder = deletion_request
        .into_event_builder()
        .tag(Tag::custom("k", vec![KIND_PIN.to_string()]));
    crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::PinBoard,
    )
    .await
    .map_err(|e| format!("Failed to sign pin deletion: {}", e))?;
    if let Some(ref pin) = cached_pin {
        let d_tag = if pin.d_tag.is_empty() {
            pin.reference.d_tag_value()
        } else {
            pin.d_tag.clone()
        };
        remove_user_pin_from_registry(&d_tag);
    }
    remove_pin_from_cache(pin_event_id);
    log::info!("Pin deleted: {}", pin_event_id);
    Ok(())
}

/// Remix someone's (or your own) board: creates a new board under your key and
/// pins the selected items to it as your own `kind 39067` pins.
pub async fn remix_pinboard(
    source_board: &Pinboard,
    pins_to_copy: &[Pin],
    new_title: String,
    new_description: Option<String>,
) -> std::result::Result<String, String> {
    let board_input = PinboardInput {
        title: new_title,
        description: new_description.or_else(|| source_board.description.clone()),
        image: source_board.image.clone(),
        tags: source_board.tags.clone(),
        kind_hints: source_board.kind_hints.clone(),
        attachments: source_board.attachments.clone(),
        collaborative: false,
    };
    let new_naddr = publish_pinboard(board_input, None).await?;
    let new_board_a_tag = canonicalize_coordinate(&new_naddr)
        .ok_or_else(|| format!("Failed to derive board coordinate from {new_naddr}"))?;
    for pin in pins_to_copy {
        // Guard against cyclic self-pinning when remixing nested boards.
        if let PinReference::Coordinate { address, .. } = &pin.reference
            && is_cyclic_board_pin(&new_board_a_tag, address)
        {
            continue;
        }
        let pin_input = PinInput {
            board_addresses: vec![new_board_a_tag.clone()],
            merge_boards: true,
            reference: pin.reference.clone(),
            title: pin.title.clone(),
            image: pin.image.clone(),
            geo: pin.geo,
            content: pin.content.clone(),
            tags: pin.tags.clone(),
        };
        if let Err(e) = publish_pin(pin_input).await {
            log::warn!("Remix skipped pin {} due to error: {}", pin.event_id, e);
        }
    }
    Ok(new_naddr)
}

pub async fn delete_pinboard(board: &Pinboard) -> std::result::Result<String, String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached. Cannot delete pinboard.".to_string());
    }
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if board.pubkey != current_pubkey {
        return Err("You can only delete your own pinboards".to_string());
    }
    let coord =
        Coordinate::new(Kind::Custom(KIND_PINBOARD), board.event.pubkey).identifier(&board.d_tag);
    let deletion_request = EventDeletionRequest::new().coordinate(coord);
    let builder = deletion_request.into_event_builder();
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::PinBoard,
    )
    .await
    .map_err(|e| format!("Failed to sign pinboard deletion: {}", e))?;
    let event_id = event.id.to_hex();
    remove_pinboard_from_cache(&board.a_tag);
    log::info!("Pinboard deleted: {}", event_id);
    Ok(event_id)
}

pub async fn update_pinboard_metadata(
    naddr: &str,
    title: Option<String>,
    description: Option<String>,
    image: Option<String>,
    tags: Option<Vec<String>>,
) -> std::result::Result<String, String> {
    let board = fetch_pinboard_by_naddr(naddr)
        .await?
        .ok_or("Pinboard not found")?;
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    if board.pubkey != current_pubkey {
        return Err("You can only edit your own pinboards".to_string());
    }
    let input = PinboardInput {
        title: title.unwrap_or(board.title.clone()),
        description: description.or(board.description.clone()),
        image: image.or(board.image.clone()),
        tags: tags.unwrap_or(board.tags.clone()),
        kind_hints: board.kind_hints.clone(),
        attachments: board.attachments.clone(),
        collaborative: board.collaborative,
    };
    publish_pinboard(input, Some(&board.d_tag)).await
}

pub async fn toggle_pinboard_reaction(
    board: &Pinboard,
    content: &str,
) -> std::result::Result<bool, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let reactions = fetch_pinboard_reactions(&board.a_tag).await?;
    let existing_reaction = reactions.iter().find(|r| r.pubkey == current_pubkey);
    if let Some(reaction) = existing_reaction {
        let event_id = EventId::from_hex(&reaction.event_id)
            .map_err(|e| format!("Invalid event ID: {}", e))?;
        let deletion_request = EventDeletionRequest::new().id(event_id);
        let builder = deletion_request.into_event_builder();
        crate::stores::publish_queue::enqueue_builder(
            builder,
            crate::stores::publish_queue::types::QueueEventType::PinBoard,
        )
        .await
        .map_err(|e| format!("Failed to sign reaction deletion: {}", e))?;
        Ok(false)
    } else {
        let author_pubkey = PublicKey::from_hex(&board.pubkey)
            .map_err(|e| format!("Invalid author pubkey: {}", e))?;
        let tags = vec![
            Tag::from(nostr::nips::nip01::Nip01Tag::Coordinate {
                coordinate: Coordinate::new(Kind::Custom(KIND_PINBOARD), author_pubkey)
                    .identifier(&board.d_tag),
                relay_hint: None,
            }),
            Tag::public_key(author_pubkey),
        ];
        let builder = EventBuilder::new(Kind::Reaction, content).tags(tags);
        crate::stores::publish_queue::enqueue_builder(
            builder,
            crate::stores::publish_queue::types::QueueEventType::PinBoard,
        )
        .await
        .map_err(|e| format!("Failed to sign reaction: {}", e))?;
        Ok(true)
    }
}

pub async fn get_shareable_naddr(board: &Pinboard) -> std::result::Result<String, String> {
    let pubkey =
        nostr::key::PublicKey::from_hex(&board.pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    nostr_client::make_naddr_with_hints(KIND_PINBOARD, &pubkey, &board.d_tag).await
}

#[cfg(test)]
mod tests {
    use super::union_board_addresses;

    #[test]
    fn test_union_merges_without_duplicates() {
        let new = vec!["30067:a:board1".to_string()];
        let existing = vec!["30067:a:board1".to_string(), "30067:a:board2".to_string()];
        assert_eq!(
            union_board_addresses(new, existing),
            vec!["30067:a:board1".to_string(), "30067:a:board2".to_string()]
        );
    }

    #[test]
    fn test_union_keeps_all_when_disjoint() {
        let new = vec!["30067:a:x".to_string()];
        let existing = vec!["30067:a:y".to_string(), "30067:a:z".to_string()];
        assert_eq!(
            union_board_addresses(new, existing),
            vec![
                "30067:a:x".to_string(),
                "30067:a:y".to_string(),
                "30067:a:z".to_string()
            ]
        );
    }

    #[test]
    fn test_union_empty_existing_keeps_new() {
        assert_eq!(
            union_board_addresses(vec!["30067:a:x".to_string()], vec![]),
            vec!["30067:a:x".to_string()]
        );
    }

    #[test]
    fn test_union_filters_empty_strings() {
        assert_eq!(
            union_board_addresses(
                vec!["".to_string(), "30067:a:x".to_string()],
                vec!["".to_string()]
            ),
            vec!["30067:a:x".to_string()]
        );
    }
}

#[cfg(test)]
mod merge_flag_tests {
    use super::resolve_board_addresses;

    /// The merge_boards contract: the additive path unions the selection
    /// with existing boards; the authoritative path passes the selection
    /// through untouched — that's what makes deselection from the full pin
    /// form actually remove a board.
    #[test]
    fn authoritative_selection_bypasses_union() {
        let selection = vec!["30067:a:board2".to_string()];
        let existing = vec!["30067:a:board1".to_string()];
        // merge_boards=false: board1 (deselected) is dropped.
        assert_eq!(
            resolve_board_addresses(selection.clone(), existing.clone(), false),
            vec!["30067:a:board2".to_string()]
        );
        // merge_boards=true: board1 is re-added (additive intent).
        assert_eq!(
            resolve_board_addresses(selection, existing, true),
            vec!["30067:a:board2".to_string(), "30067:a:board1".to_string()]
        );
    }
}
