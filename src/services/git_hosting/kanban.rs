//! Kanban Project Boards Service (Draft NIP-100)
//!
//! Fetches and publishes addressable Kanban boards (Kind `30301`) and cards
//! (Kind `30302`) scoped to NIP-34 repositories, with optional status sync when
//! moving cards linked to NIP-34 issues (`1621`) or pull requests (`1617`/`1618`).
use nostrblue_protocol::CompactSortExt;
use crate::services::git_hosting::relay_routing::{
    dedup_addressable_events, fetch_code_events_with_db_merge, publish_code_event,
    repo_relays_for_coordinate,
};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{IssueStatus, KanbanBoard, KanbanCard};
use nostr_sdk::prelude::*;

/// Fetch Kanban boards (Kind 30301) linked to a repository naddr.
pub async fn fetch_repo_boards(naddr: &str) -> Result<Vec<KanbanBoard>, String> {
    let (coord, hint_relays) =
        crate::utils::nip34::decode_repo_naddr(naddr).map_err(|e| format!("Invalid naddr: {e}"))?;
    let mut relays: Vec<String> = hint_relays.into_iter().map(|r| r.to_string()).collect();
    relays.extend(repo_relays_for_coordinate(&coord));

    let filter = Filter::new()
        .kind(Kind::Custom(KanbanBoard::KIND))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), coord.to_string())
        .limit(50);
    let events = fetch_code_events_with_db_merge(filter, &relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch project boards: {e}"))?;
    let deduped = dedup_addressable_events(events);
    let mut boards: Vec<KanbanBoard> = deduped.iter().filter_map(KanbanBoard::from_event).collect();
    boards.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(boards)
}

/// Fetch Kanban cards (Kind 30302) for a board coordinate (`30301:<pk>:<d>`).
pub async fn fetch_board_cards(
    board_coord: &str,
    repo_relays: &[String],
) -> Result<Vec<KanbanCard>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(KanbanCard::KIND))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), board_coord)
        .limit(200);
    let events = fetch_code_events_with_db_merge(filter, repo_relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch board cards: {e}"))?;
    let deduped = dedup_addressable_events(events);
    let mut cards: Vec<KanbanCard> = deduped.iter().filter_map(KanbanCard::from_event).collect();
    cards.sort_compact_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.created_at.cmp(&b.created_at)));
    Ok(cards)
}

/// Publish or update a Kanban board (Kind 30301) for a repository.
pub async fn publish_kanban_board(
    repository: &Coordinate,
    d_tag: &str,
    title: &str,
    description: Option<&str>,
    columns: &[(String, String)],
) -> Result<KanbanBoard, String> {
    let mut builder = EventBuilder::new(Kind::Custom(KanbanBoard::KIND), "")
        .tag(Tag::identifier(d_tag))
        .tag(Tag::custom("title", [title.trim()]))
        .tag(Tag::coordinate(repository.clone(), None))
        .tag(Tag::public_key(repository.public_key));
    if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("description", [desc]));
    }
    for (col_id, col_title) in columns {
        builder = builder.tag(Tag::custom("col", [col_id.as_str(), col_title.as_str()]));
    }
    builder = builder.tag(Tag::custom("alt", [format!("Kanban board: {}", title.trim())]));

    let relays = repo_relays_for_coordinate(repository);
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    KanbanBoard::from_event(&event).ok_or_else(|| "Failed to parse published board".to_string())
}

/// Publish or move a Kanban card (Kind 30302) on a board.
#[allow(clippy::too_many_arguments)]
pub async fn publish_kanban_card(
    repository: &Coordinate,
    board_coord: &str,
    d_tag: &str,
    title: &str,
    content: &str,
    column_id: &str,
    rank: u32,
    tracked_event_id: Option<&str>,
    tracked_kind: Option<u16>,
) -> Result<KanbanCard, String> {
    let mut builder = EventBuilder::new(Kind::Custom(KanbanCard::KIND), content)
        .tag(Tag::identifier(d_tag))
        .tag(Tag::custom("a", [board_coord]))
        .tag(Tag::coordinate(repository.clone(), None))
        .tag(Tag::custom("title", [title.trim()]))
        .tag(Tag::custom("s", [column_id.trim().to_ascii_lowercase()]))
        .tag(Tag::custom("rank", [rank.to_string()]));
    if let Some(eid_str) = tracked_event_id
        && let Ok(eid) = EventId::from_hex(eid_str)
    {
        builder = builder.tag(Tag::event(eid));
    }
    if let Some(k) = tracked_kind {
        builder = builder.tag(Tag::custom("k", [k.to_string()]));
    }
    builder = builder.tag(Tag::custom("alt", [format!("Kanban card: {}", title.trim())]));

    let relays = repo_relays_for_coordinate(repository);
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    KanbanCard::from_event(&event).ok_or_else(|| "Failed to parse published card".to_string())
}

/// Move a Kanban card to a new column and optionally synchronize the linked
/// NIP-34 issue/PR status (`"done"` → `Closed`/`Applied`, `"todo"`/`"in_progress"` → `Open`).
pub async fn move_kanban_card(
    repository: &Coordinate,
    card: &KanbanCard,
    new_column_id: &str,
    new_rank: u32,
    sync_item_status: bool,
) -> Result<KanbanCard, String> {
    let updated = publish_kanban_card(
        repository,
        &card.board_coord,
        &card.d_tag,
        &card.title,
        &card.content,
        new_column_id,
        new_rank,
        card.tracked_event_id.as_deref(),
        card.tracked_kind,
    )
    .await?;

    if sync_item_status
        && let Some(ref tracked_hex) = card.tracked_event_id
        && let Ok(eid) = EventId::from_hex(tracked_hex)
    {
        let col_lower = new_column_id.trim().to_ascii_lowercase();
        let is_pr = matches!(card.tracked_kind, Some(1617) | Some(1618));
        if col_lower == "done" || col_lower == "closed" {
            if is_pr {
                let _ = crate::services::git_hosting::pull_requests::update_pr_status(
                    eid,
                    IssueStatus::Applied,
                )
                .await;
            } else {
                let _ = crate::services::git_hosting::issues::update_issue_status(
                    eid,
                    IssueStatus::Closed,
                )
                .await;
            }
        } else if col_lower == "todo" || col_lower == "in_progress" {
            if is_pr {
                let _ = crate::services::git_hosting::pull_requests::update_pr_status(
                    eid,
                    IssueStatus::Open,
                )
                .await;
            } else {
                let _ = crate::services::git_hosting::issues::update_issue_status(
                    eid,
                    IssueStatus::Open,
                )
                .await;
            }
        }
    }

    Ok(updated)
}

/// Delete a Kanban card (NIP-09 Kind 5 carrying `a` + `e` + `k = 30302`).
pub async fn delete_kanban_card(
    repository: &Coordinate,
    card: &KanbanCard,
) -> Result<(), String> {
    use nostr::nips::nip09::EventDeletionRequest;
    let mut request = EventDeletionRequest::new().reason("Kanban card deleted");
    if let Ok(eid) = EventId::from_hex(&card.event_id) {
        request = request.id(eid);
    }
    if let Ok(pk) = PublicKey::from_hex(&card.pubkey) {
        request =
            request.coordinate(Coordinate::new(Kind::Custom(KanbanCard::KIND), pk).identifier(&card.d_tag));
    }
    let builder = request
        .into_event_builder()
        .tag(Tag::custom("k", [KanbanCard::KIND.to_string()]));
    let relays = repo_relays_for_coordinate(repository);
    publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    Ok(())
}
