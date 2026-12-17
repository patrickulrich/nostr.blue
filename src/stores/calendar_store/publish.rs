use crate::utils::event::build_naddr;
use super::*;

/// The date's `naddr`, or its raw `kind:pubkey:d` coordinate when the key is not hex.
pub(super) fn encode_naddr(kind: u16, pubkey: &str, d_tag: &str) -> String {
    build_naddr(kind, pubkey, d_tag).unwrap_or_else(|| format!("{}:{}:{}", kind, pubkey, d_tag))
}

async fn enqueue_event_builder(
    builder: EventBuilder,
) -> StdResult<String, String> {
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| e.to_string())?;
    let event_id = event.id.to_hex();
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Calendar,
        None,
        std::collections::HashMap::new(),
    )
    .await?;
    Ok(event_id)
}

/// Publish a comment on a calendar event
/// Uses proper NIP-22 threading tags (A/K/P for root, a/k/p for parent)
/// Author is derived from coordinate (format: kind:pubkey:d-tag) to ensure consistency
pub async fn publish_event_comment(coordinate: &str, content: &str) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    let coord = Coordinate::parse(coordinate)
        .map_err(|_| format!("Invalid coordinate format: {}", coordinate))?;
    let event_kind = coord.kind.as_u16();
    let author_hex = coord.public_key.to_hex();
    let builder = EventBuilder::new(Kind::Custom(1111), content)
        .tag(Tag::custom('A',
            vec![coordinate.to_string()],
        ))
        .tag(Tag::custom('K',
            vec![event_kind.to_string()],
        ))
        .tag(Tag::custom('P',
            vec![author_hex.clone()],
        ))
        .tag(Tag::custom('a',
            vec![coordinate.to_string()],
        ))
        .tag(Tag::custom('k',
            vec![event_kind.to_string()],
        ))
        .tag(Tag::custom('p',
            vec![author_hex],
        ));
    let event_id = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish comment: {}", e))?;
    Ok(event_id)
}

/// Publish a date-based calendar event (kind 31922)
/// participants: slice of (pubkey_hex, role) tuples
#[allow(clippy::too_many_arguments)]
pub async fn publish_date_event(
    title: &str,
    start_date: &str,
    end_date: Option<&str>,
    summary: Option<&str>,
    content: Option<&str>,
    image: Option<&str>,
    locations: &[String],
    point: Option<nostrblue_protocol::places::Point>,
    hashtags: &[String],
    participants: &[(String, String)],
    existing_d_tag: Option<&str>,
) -> StdResult<String, String> {
    // Validate date formats (NIP-52: YYYY-MM-DD)
    let parsed_start = chrono::NaiveDate::parse_from_str(start_date, "%Y-%m-%d").map_err(|_| {
        format!(
            "Invalid start date format '{}', expected YYYY-MM-DD",
            start_date
        )
    })?;
    if let Some(end) = end_date {
        let parsed_end = chrono::NaiveDate::parse_from_str(end, "%Y-%m-%d")
            .map_err(|_| format!("Invalid end date format '{}', expected YYYY-MM-DD", end))?;
        if parsed_end < parsed_start {
            return Err("End date must be on or after start date".to_string());
        }
    }

    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let d_tag = existing_d_tag
        .map(|d| d.to_string())
        .unwrap_or_else(|| {
            format!(
                "event-{}-{}",
                crate::platform::timestamp::now_millis(),
                rand::random::<f64>()
            )
        });
    let mut builder = EventBuilder::new(
        Kind::Custom(KIND_DATE_CALENDAR_EVENT),
        content.unwrap_or(""),
    )
    .tag(Tag::identifier(&d_tag))
    .tag(Tag::custom("title",
        vec![title.to_string()],
    ))
    .tag(Tag::custom("start",
        vec![start_date.to_string()],
    ));
    if let Some(end) = end_date {
        builder = builder.tag(Tag::custom("end",
            vec![end.to_string()],
        ));
    }
    if let Some(s) = summary {
        builder = builder.tag(Tag::custom("summary",
            vec![s.to_string()],
        ));
    }
    if let Some(img) = image {
        builder = builder.tag(Tag::custom("image",
            vec![img.to_string()],
        ));
    }
    if let Some(point)=point{builder=builder.tags(point.geo_tags());}
    for loc in locations {
        builder = builder.tag(Tag::custom("location",
            vec![loc.to_string()],
        ));
    }
    for tag in hashtags {
        builder = builder.tag(Tag::hashtag(tag));
    }
    let mut invalid_pubkeys = Vec::new();
    for (pubkey, role) in participants {
        match PublicKey::parse(pubkey) {
            Ok(pk) => {
                builder = builder.tag(Tag::custom(
                    "p",
                    vec![pk.to_hex(), "".to_string(), role.clone()],
                ));
            }
            Err(_) => {
                invalid_pubkeys.push(pubkey.clone());
            }
        }
    }
    if !invalid_pubkeys.is_empty() {
        return Err(format!(
            "Invalid participant pubkeys: {}",
            invalid_pubkeys.join(", ")
        ));
    }
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let _event_id = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish event: {}", e))?;
    let naddr = encode_naddr(KIND_DATE_CALENDAR_EVENT, &pubkey, &d_tag);
    Ok(naddr)
}
/// Publish a time-based calendar event (kind 31923)
/// participants: slice of (pubkey_hex, role) tuples
#[allow(clippy::too_many_arguments)]
pub async fn publish_time_event(
    title: &str,
    start_timestamp: u64,
    end_timestamp: Option<u64>,
    summary: Option<&str>,
    content: Option<&str>,
    image: Option<&str>,
    locations: &[String],
    point: Option<nostrblue_protocol::places::Point>,
    hashtags: &[String],
    participants: &[(String, String)],
    timezone: Option<&str>,
    existing_d_tag: Option<&str>,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let d_tag = existing_d_tag
        .map(|d| d.to_string())
        .unwrap_or_else(|| {
            format!(
                "event-{}-{}",
                crate::platform::timestamp::now_millis(),
                rand::random::<f64>()
            )
        });
    let mut builder = EventBuilder::new(
        Kind::Custom(KIND_TIME_CALENDAR_EVENT),
        content.unwrap_or(""),
    )
    .tag(Tag::identifier(&d_tag))
    .tag(Tag::custom("title",
        vec![title.to_string()],
    ))
    .tag(Tag::custom("start",
        vec![start_timestamp.to_string()],
    ));
    if let Some(end) = end_timestamp {
        if end < start_timestamp {
            return Err("End timestamp must be >= start timestamp".to_string());
        }
        builder = builder.tag(Tag::custom("end",
            vec![end.to_string()],
        ));
    }
    if let Some(s) = summary {
        builder = builder.tag(Tag::custom("summary",
            vec![s.to_string()],
        ));
    }
    if let Some(img) = image {
        builder = builder.tag(Tag::custom("image",
            vec![img.to_string()],
        ));
    }
    if let Some(tz) = timezone {
        builder = builder.tag(Tag::custom("start_tzid",
            vec![tz.to_string()],
        ));
    }
    if let Some(point)=point{builder=builder.tags(point.geo_tags());}
    for loc in locations {
        builder = builder.tag(Tag::custom("location",
            vec![loc.to_string()],
        ));
    }
    for tag in hashtags {
        builder = builder.tag(Tag::hashtag(tag));
    }
    let mut invalid_pubkeys = Vec::new();
    for (pubkey, role) in participants {
        match PublicKey::parse(pubkey) {
            Ok(pk) => {
                builder = builder.tag(Tag::custom(
                    "p",
                    vec![pk.to_hex(), "".to_string(), role.clone()],
                ));
            }
            Err(_) => {
                invalid_pubkeys.push(pubkey.clone());
            }
        }
    }
    if !invalid_pubkeys.is_empty() {
        return Err(format!(
            "Invalid participant pubkeys: {}",
            invalid_pubkeys.join(", ")
        ));
    }
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let _event_id = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish event: {}", e))?;
    let naddr = encode_naddr(KIND_TIME_CALENDAR_EVENT, &pubkey, &d_tag);
    Ok(naddr)
}

/// Publish a calendar event RSVP
pub async fn publish_rsvp(
    event_coordinate: &str,
    event_author: &str,
    status: crate::utils::nip52::RsvpStatus,
    note: &str,
) -> StdResult<String, String> {
    use crate::utils::nip52::FreeBusy;
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    Coordinate::parse(event_coordinate)
        .map_err(|_| format!("Invalid event coordinate: {}", event_coordinate))?;
    let d_tag = get_my_rsvp(event_coordinate)
        .map(|existing| existing.d_tag)
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| format!("rsvp-{event_coordinate}"));
    let free_busy = FreeBusy::from_rsvp_status(status);
    let event = EventBuilder::new(Kind::Custom(KIND_CALENDAR_RSVP), note)
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom(
            "a",
            vec![event_coordinate.to_string()],
        ))
        .tag(Tag::public_key(
            PublicKey::from_hex(event_author)
                .map_err(|e| format!("Invalid author pubkey: {}", e))?,
        ))
        .tag(Tag::custom("status",
            vec![status.as_str().to_string()],
        ))
        .tag(Tag::custom("fb",
            vec![free_busy.as_str().to_string()],
        ));
    let event_id = enqueue_event_builder(event)
        .await
        .map_err(|e| format!("Failed to publish RSVP: {}", e))?;
    if let Some(my_pubkey) = crate::stores::auth_store::get_pubkey() {
        let created_at = crate::platform::timestamp::now_secs();
        cache_my_rsvp(CalendarRsvp {
            d_tag: d_tag.clone(),
            event_id: event_id.clone(),
            pubkey: my_pubkey.clone(),
            coordinate: format!("{}:{}:{}", KIND_CALENDAR_RSVP, my_pubkey, d_tag),
            created_at,
            status,
            free_busy,
            event_coordinate: event_coordinate.to_string(),
            event_author: Some(event_author.to_string()),
            note: note.to_string(),
        });
    }
    Ok(event_id)
}

/// Publish an availability template (kind 31926)
#[allow(clippy::too_many_arguments)]
pub async fn publish_availability_template(
    title: &str,
    duration_minutes: u32,
    interval_minutes: Option<u32>,
    buffer_before: Option<u32>,
    buffer_after: Option<u32>,
    timezone: Option<&str>,
    min_notice_days: Option<u32>,
    max_advance_days: Option<u32>,
    amount_sats: Option<u64>,
    schedule: &[(String, String, String)],
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let d_tag = format!(
        "avail-{}-{}",
        crate::platform::timestamp::now_millis(),
        rand::random::<f64>()
    );
    let mut builder = EventBuilder::new(Kind::Custom(KIND_AVAILABILITY_TEMPLATE), "")
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom("title",
            vec![title.to_string()],
        ))
        .tag(Tag::custom("duration",
            vec![format!("PT{}M", duration_minutes)],
        ));
    if let Some(interval) = interval_minutes {
        builder = builder.tag(Tag::custom("interval",
            vec![format!("PT{}M", interval)],
        ));
    }
    if let Some(before) = buffer_before {
        builder = builder.tag(Tag::custom("buffer_before",
            vec![format!("PT{}M", before)],
        ));
    }
    if let Some(after) = buffer_after {
        builder = builder.tag(Tag::custom("buffer_after",
            vec![format!("PT{}M", after)],
        ));
    }
    if let Some(tz) = timezone {
        builder = builder.tag(Tag::custom("tzid",
            vec![tz.to_string()],
        ));
    }
    if let Some(notice) = min_notice_days {
        builder = builder.tag(Tag::custom("min_notice",
            vec![format!("P{}D", notice)],
        ));
    }
    if let Some(advance) = max_advance_days {
        builder = builder.tag(Tag::custom("max_advance",
            vec![format!("P{}D", advance)],
        ));
    }
    if let Some(amount) = amount_sats {
        builder = builder.tag(Tag::custom("amount",
            vec![amount.to_string()],
        ));
    }
    const VALID_DAYS: &[&str] = &[
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ];
    for (day, start, end) in schedule {
        let day_lower = day.to_lowercase();
        if !VALID_DAYS.contains(&day_lower.as_str()) {
            return Err(format!("Invalid day name: {}", day));
        }
        if chrono::NaiveTime::parse_from_str(start, "%H:%M").is_err()
            && chrono::NaiveTime::parse_from_str(start, "%H:%M:%S").is_err()
        {
            return Err(format!("Invalid start time format: {}", start));
        }
        if chrono::NaiveTime::parse_from_str(end, "%H:%M").is_err()
            && chrono::NaiveTime::parse_from_str(end, "%H:%M:%S").is_err()
        {
            return Err(format!("Invalid end time format: {}", end));
        }
        builder = builder.tag(Tag::custom("sch",
            vec![day_lower, start.clone(), end.clone()],
        ));
    }
    let event_id = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish availability template: {}", e))?;
    Ok(event_id)
}
/// Publish an availability block (kind 31927)
pub async fn publish_availability_block(
    start: u64,
    end: u64,
    title: Option<&str>,
) -> StdResult<String, String> {
    if end <= start {
        return Err("End time must be after start time".to_string());
    }
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let d_tag = format!(
        "block-{}-{}",
        crate::platform::timestamp::now_millis(),
        rand::random::<f64>()
    );
    let mut builder = EventBuilder::new(Kind::Custom(KIND_AVAILABILITY_BLOCK), "")
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom("start",
            vec![start.to_string()],
        ))
        .tag(Tag::custom("end",
            vec![end.to_string()],
        ));
    if let Some(t) = title {
        builder = builder.tag(Tag::custom("title",
            vec![t.to_string()],
        ));
    }
    let event_id = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish availability block: {}", e))?;
    Ok(event_id)
}

/// Publish a calendar collection (kind 31924)
pub async fn publish_calendar(
    title: &str,
    description: &str,
    event_coordinates: &[String],
) -> StdResult<String, String> {
    use crate::utils::nip52::KIND_CALENDAR;
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    let d_tag = format!(
        "calendar-{}-{}",
        crate::platform::timestamp::now_millis(),
        rand::random::<f64>()
    );
    let mut builder = EventBuilder::new(Kind::Custom(KIND_CALENDAR), description)
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom("title",
            vec![title.to_string()],
        ));
    for coord in event_coordinates {
        Coordinate::parse(coord).map_err(|_| format!("Invalid event coordinate: {}", coord))?;
        builder = builder.tag(Tag::custom("a", vec![coord.clone()]));
    }
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let _event_id = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish calendar: {}", e))?;
    let naddr = encode_naddr(KIND_CALENDAR, &pubkey, &d_tag);
    Ok(naddr)
}

/// Delete a calendar event or live activity by publishing a NIP-09 deletion request.
/// Uses coordinate-based deletion (a-tag) so relays remove all versions of the addressable event.
pub async fn delete_calendar_event(coordinate: &str) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip09::EventDeletionRequest;
    let coord = Coordinate::parse(coordinate)
        .map_err(|e| format!("Invalid coordinate '{}': {}", coordinate, e))?;
    let deletion_request = EventDeletionRequest::new().coordinate(coord);
    let builder = deletion_request.into_event_builder();
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Calendar,
    )
    .await
    .map_err(|e| format!("Failed to sign deletion: {}", e))?;
    let event_id = event.id.to_hex();
    CALENDAR_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(coordinate);
    LIVE_EVENTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(coordinate);
    Ok(event_id)
}
