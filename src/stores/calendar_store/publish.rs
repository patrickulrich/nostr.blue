use super::*;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation};
use crate::utils::event::build_naddr;

/// The date's `naddr`, or its raw `kind:pubkey:d` coordinate when the key is not hex.
pub(super) fn encode_naddr(kind: u16, pubkey: &str, d_tag: &str) -> String {
    build_naddr(kind, pubkey, d_tag).unwrap_or_else(|| format!("{}:{}:{}", kind, pubkey, d_tag))
}

async fn enqueue_event_builder(builder: EventBuilder) -> StdResult<NostrEvent, String> {
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| e.to_string())?;
    crate::stores::publish_queue::enqueue_and_await(
        event.clone(),
        QueueEventType::Calendar,
        None,
        std::collections::HashMap::new(),
    )
    .await?;
    Ok(event)
}

/// Optional extra tags & destination options for NIP-52 event publishing.
#[derive(Clone, Debug, Default)]
pub struct CalendarEventExtras {
    pub end_tzid: Option<String>,
    pub references: Vec<String>,
    pub calendar_refs: Vec<String>,
    pub place_ref: Option<String>,
    pub live_ref: Option<String>,
    pub zap_goal_ref: Option<String>,
    pub venue_name: Option<String>,
    pub location_clarification: Option<String>,
    pub map_uri: Option<String>,
    pub external_url: Option<String>,
    pub rsvp_limit: Option<u32>,
    pub status: Option<CalendarEventStatus>,
    /// Optional NIP-29 `(relay_url, group_id)` scope.
    pub nip29_group: Option<(String, String)>,
    /// Preserved unrecognized tags from an edited event (lossless edit round-trip).
    pub preserved_extra_tags: Vec<Tag>,
}

/// Publish a comment on a calendar event (NIP-22 `A/K/P` root, `a/k/p` parent).
pub async fn publish_event_comment(coordinate: &str, content: &str) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    let coord = Coordinate::parse(coordinate)
        .map_err(|_| format!("Invalid coordinate format: {}", coordinate))?;
    let event_kind = coord.kind.as_u16();
    let author_hex = coord.public_key.to_hex();
    let builder = EventBuilder::new(Kind::Custom(1111), content)
        .tag(Tag::custom('A', vec![coordinate.to_string()]))
        .tag(Tag::custom('K', vec![event_kind.to_string()]))
        .tag(Tag::custom('P', vec![author_hex.clone()]))
        .tag(Tag::custom('a', vec![coordinate.to_string()]))
        .tag(Tag::custom('k', vec![event_kind.to_string()]))
        .tag(Tag::custom('p', vec![author_hex]));
    let event = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish comment: {}", e))?;
    Ok(event.id.to_hex())
}

/// Publish an NBIP-02 Dinner Party & Potluck Calendar Event (`kind 31923`)
/// attaching one or more menu recipes (`["a", coord, "", "recipe"]`) and potluck slots
/// (`["potluck", slot_id, label]`).
pub async fn publish_dinner_party(
    title: &str,
    summary: &str,
    start_ts: u64,
    end_ts: Option<u64>,
    location: &str,
    recipe_coords: &[String],
    potluck_slots: &[(String, String)],
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let slug = format!(
        "dinner-party-{}",
        crate::platform::timestamp::now_secs()
    );
    let mut tags: Vec<Tag> = vec![
        Tag::identifier(&slug),
        Tag::custom("title", vec![title.trim().to_string()]),
        Tag::custom("start", vec![start_ts.to_string()]),
        Tag::hashtag("dinner-party"),
        Tag::hashtag("potluck"),
        Tag::hashtag("nostrcooking"),
        Tag::custom("alt", vec![format!("Dinner Party: {}", title.trim())]),
    ];
    if let Some(end) = end_ts
        && end > start_ts
    {
        tags.push(Tag::custom("end", vec![end.to_string()]));
    }
    if !location.trim().is_empty() {
        tags.push(Tag::custom("location", vec![location.trim().to_string()]));
    }
    for coord in recipe_coords {
        if !coord.trim().is_empty() {
            tags.push(Tag::custom(
                "a",
                vec![coord.trim().to_string(), String::new(), "recipe".to_string()],
            ));
        }
    }
    for (slot_id, label) in potluck_slots {
        if !label.trim().is_empty() {
            tags.push(Tag::custom(
                "potluck",
                vec![slot_id.clone(), label.trim().to_string()],
            ));
        }
    }
    let builder = EventBuilder::new(Kind::Custom(31923), summary.trim()).tags(tags);
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish dinner party: {e}"))?;
    let pk = signed.pubkey.to_hex();
    Ok(encode_naddr(31923, &pk, &slug))
}

/// Claim a Potluck dish slot on a Dinner Party Calendar Event (`kind 31925` RSVP with `["potluck", slot_id, dish]`).
pub async fn claim_potluck_slot(
    event_coordinate: &str,
    event_author: &str,
    slot_id: &str,
    dish_note: &str,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    Coordinate::parse(event_coordinate)
        .map_err(|_| format!("Invalid event coordinate: {}", event_coordinate))?;
    let d_tag = format!("rsvp-{event_coordinate}");
    let builder = EventBuilder::new(Kind::Custom(KIND_CALENDAR_RSVP), dish_note.trim())
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom("a", vec![event_coordinate.to_string()]))
        .tag(Tag::public_key(
            PublicKey::from_hex(event_author)
                .map_err(|e| format!("Invalid author pubkey: {}", e))?,
        ))
        .tag(Tag::custom("status", vec![RsvpStatus::Accepted.as_str().to_string()]))
        .tag(Tag::custom("fb", vec![FreeBusy::Busy.as_str().to_string()]))
        .tag(Tag::custom(
            "potluck",
            vec![slot_id.to_string(), dish_note.trim().to_string()],
        ));
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to claim potluck slot: {e}"))?;
    Ok(signed.id.to_hex())
}

/// Publish an Organizer Update NIP-22 announcement comment on a calendar event
/// (e.g. reschedule or cancellation notice), tagging up to 50 attendees (`p`)
/// so it surfaces in attendees' `/notifications`.
pub async fn publish_organizer_update(
    coordinate: &str,
    message: &str,
    attendee_pubkeys: &[String],
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    let coord = Coordinate::parse(coordinate)
        .map_err(|_| format!("Invalid coordinate format: {}", coordinate))?;
    let event_kind = coord.kind.as_u16();
    let author_hex = coord.public_key.to_hex();
    let mut builder = EventBuilder::new(Kind::Custom(1111), message)
        .tag(Tag::custom('A', vec![coordinate.to_string()]))
        .tag(Tag::custom('K', vec![event_kind.to_string()]))
        .tag(Tag::custom('P', vec![author_hex.clone()]))
        .tag(Tag::custom('a', vec![coordinate.to_string()]))
        .tag(Tag::custom('k', vec![event_kind.to_string()]))
        .tag(Tag::custom('p', vec![author_hex.clone()]))
        .tag(Tag::custom("t", vec!["organizer-update".to_string()]));
    let mut seen = HashSet::from([author_hex]);
    for pk_hex in attendee_pubkeys.iter().take(50) {
        if seen.insert(pk_hex.clone())
            && let Ok(pk) = PublicKey::parse(pk_hex)
        {
            builder = builder.tag(Tag::public_key(pk));
        }
    }
    let event = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish organizer update: {}", e))?;
    Ok(event.id.to_hex())
}

fn apply_event_extras(
    mut builder: EventBuilder,
    title: &str,
    extras: &CalendarEventExtras,
) -> EventBuilder {
    if let Some(end_tz) = extras.end_tzid.as_deref().filter(|s| !s.trim().is_empty()) {
        builder = builder.tag(Tag::custom("end_tzid", vec![end_tz.trim().to_string()]));
    }
    for r in &extras.references {
        if !r.trim().is_empty() {
            builder = builder.tag(Tag::custom("r", vec![r.trim().to_string()]));
        }
    }
    for cal_coord in &extras.calendar_refs {
        if !cal_coord.trim().is_empty() {
            builder = builder.tag(Tag::custom("a", vec![cal_coord.trim().to_string()]));
        }
    }
    if let Some(place) = extras.place_ref.as_deref().filter(|s| !s.trim().is_empty()) {
        builder = builder.tag(Tag::custom("a", vec![place.trim().to_string()]));
    }
    if let Some(live) = extras.live_ref.as_deref().filter(|s| !s.trim().is_empty()) {
        builder = builder.tag(Tag::custom("a", vec![live.trim().to_string()]));
    }
    if let Some(goal) = extras.zap_goal_ref.as_deref().filter(|s| !s.trim().is_empty()) {
        builder = builder.tag(Tag::custom("goal", vec![goal.trim().to_string()]));
    }
    if let Some(venue) = extras.venue_name.as_deref().filter(|s| !s.trim().is_empty()) {
        builder = builder.tag(Tag::custom("venue_name", vec![venue.trim().to_string()]));
    }
    if let Some(clar) = extras
        .location_clarification
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        builder = builder.tag(Tag::custom(
            "location_clarification",
            vec![clar.trim().to_string()],
        ));
    }
    if let Some(uri) = extras.map_uri.as_deref().filter(|s| !s.trim().is_empty()) {
        builder = builder.tag(Tag::custom("googleMapsUri", vec![uri.trim().to_string()]));
    }
    if let Some(url) = extras.external_url.as_deref().filter(|s| !s.trim().is_empty()) {
        builder = builder.tag(Tag::custom("url", vec![url.trim().to_string()]));
    }
    if let Some(limit) = extras.rsvp_limit {
        builder = builder.tag(Tag::custom("rsvp_limit", vec![limit.to_string()]));
    }
    if let Some(CalendarEventStatus::Cancelled) = extras.status {
        builder = builder.tag(Tag::custom("status", vec!["cancelled".to_string()]));
    }
    if let Some((_, group_id)) = &extras.nip29_group {
        builder = builder.tag(Tag::custom("h", vec![group_id.clone()]));
    }
    // NIP-31 human-readable fallback description.
    builder = builder.tag(Tag::custom("alt", vec![format!("Calendar event: {title}")]));
    for extra in &extras.preserved_extra_tags {
        builder = builder.tag(extra.clone());
    }
    builder
}

/// Publish a date-based calendar event (kind 31922).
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
    publish_date_event_with_extras(
        title,
        start_date,
        end_date,
        summary,
        content,
        image,
        locations,
        point,
        hashtags,
        participants,
        existing_d_tag,
        &CalendarEventExtras::default(),
    )
    .await
}

/// Publish a date-based calendar event (kind 31922) with full optional NIP-52
/// ecosystem tags, NIP-31 `alt`, and optional NIP-29 group relay targeting.
#[allow(clippy::too_many_arguments)]
pub async fn publish_date_event_with_extras(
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
    extras: &CalendarEventExtras,
) -> StdResult<String, String> {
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
    let d_tag = existing_d_tag.map(|d| d.to_string()).unwrap_or_else(|| {
        format!(
            "event-{}-{}",
            crate::platform::timestamp::now_millis(),
            rand::random::<u32>()
        )
    });
    let mut builder = EventBuilder::new(
        Kind::Custom(KIND_DATE_CALENDAR_EVENT),
        content.unwrap_or(""),
    )
    .tag(Tag::identifier(&d_tag))
    .tag(Tag::custom("title", vec![title.to_string()]))
    .tag(Tag::custom("start", vec![start_date.to_string()]));
    if let Some(end) = end_date {
        builder = builder.tag(Tag::custom("end", vec![end.to_string()]));
    }
    if let Some(s) = summary {
        builder = builder.tag(Tag::custom("summary", vec![s.to_string()]));
    }
    if let Some(img) = image {
        builder = builder.tag(Tag::custom("image", vec![img.to_string()]));
    }
    if let Some(point) = point {
        builder = builder.tags(point.geo_tags());
    }
    for loc in locations {
        builder = builder.tag(Tag::custom("location", vec![loc.to_string()]));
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
            Err(_) => invalid_pubkeys.push(pubkey.clone()),
        }
    }
    if !invalid_pubkeys.is_empty() {
        return Err(format!(
            "Invalid participant pubkeys: {}",
            invalid_pubkeys.join(", ")
        ));
    }
    builder = apply_event_extras(builder, title, extras);
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let signed = publish_for_destination(builder, extras.nip29_group.as_ref()).await?;
    if let Ok(mut parsed) = parse_calendar_event(&signed) {
        if let Some((relay_url, group_id)) = &extras.nip29_group {
            parsed.source = EventSource::Nip29Group {
                relay_url: relay_url.clone(),
                group_id: group_id.clone(),
            };
        }
        cache_event(parsed);
    }
    Ok(encode_naddr(KIND_DATE_CALENDAR_EVENT, &pubkey, &d_tag))
}

/// Publish a time-based calendar event (kind 31923).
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
    publish_time_event_with_extras(
        title,
        start_timestamp,
        end_timestamp,
        summary,
        content,
        image,
        locations,
        point,
        hashtags,
        participants,
        timezone,
        existing_d_tag,
        &CalendarEventExtras::default(),
    )
    .await
}

/// Publish a time-based calendar event (kind 31923) with full optional tags &
/// optional NIP-29 group relay targeting.
#[allow(clippy::too_many_arguments)]
pub async fn publish_time_event_with_extras(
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
    extras: &CalendarEventExtras,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let d_tag = existing_d_tag.map(|d| d.to_string()).unwrap_or_else(|| {
        format!(
            "event-{}-{}",
            crate::platform::timestamp::now_millis(),
            rand::random::<u32>()
        )
    });
    let mut builder = EventBuilder::new(
        Kind::Custom(KIND_TIME_CALENDAR_EVENT),
        content.unwrap_or(""),
    )
    .tag(Tag::identifier(&d_tag))
    .tag(Tag::custom("title", vec![title.to_string()]))
    .tag(Tag::custom("start", vec![start_timestamp.to_string()]));
    if let Some(end) = end_timestamp {
        if end < start_timestamp {
            return Err("End timestamp must be >= start timestamp".to_string());
        }
        builder = builder.tag(Tag::custom("end", vec![end.to_string()]));
    }
    if let Some(s) = summary {
        builder = builder.tag(Tag::custom("summary", vec![s.to_string()]));
    }
    if let Some(img) = image {
        builder = builder.tag(Tag::custom("image", vec![img.to_string()]));
    }
    if let Some(tz) = timezone {
        builder = builder.tag(Tag::custom("start_tzid", vec![tz.to_string()]));
    }
    if let Some(point) = point {
        builder = builder.tags(point.geo_tags());
    }
    for loc in locations {
        builder = builder.tag(Tag::custom("location", vec![loc.to_string()]));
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
            Err(_) => invalid_pubkeys.push(pubkey.clone()),
        }
    }
    if !invalid_pubkeys.is_empty() {
        return Err(format!(
            "Invalid participant pubkeys: {}",
            invalid_pubkeys.join(", ")
        ));
    }
    builder = apply_event_extras(builder, title, extras);
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let signed = publish_for_destination(builder, extras.nip29_group.as_ref()).await?;
    if let Ok(mut parsed) = parse_calendar_event(&signed) {
        if let Some((relay_url, group_id)) = &extras.nip29_group {
            parsed.source = EventSource::Nip29Group {
                relay_url: relay_url.clone(),
                group_id: group_id.clone(),
            };
        }
        cache_event(parsed);
    }
    Ok(encode_naddr(KIND_TIME_CALENDAR_EVENT, &pubkey, &d_tag))
}

async fn publish_for_destination(
    builder: EventBuilder,
    nip29_group: Option<&(String, String)>,
) -> StdResult<NostrEvent, String> {
    if let Some((relay_url, _)) = nip29_group {
        let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
            .await
            .map_err(|e| e.to_string())?;
        crate::stores::publish_queue::enqueue_and_await(
            event.clone(),
            QueueEventType::Calendar,
            Some(vec![relay_url.clone()]),
            std::collections::HashMap::new(),
        )
        .await?;
        Ok(event)
    } else {
        enqueue_event_builder(builder).await
    }
}

/// Publish a calendar event RSVP (convenience wrapper).
pub async fn publish_rsvp(
    event_coordinate: &str,
    event_author: &str,
    status: RsvpStatus,
    note: &str,
) -> StdResult<String, String> {
    let cached_event_id = get_cached_event(event_coordinate).map(|e| e.event_id);
    publish_rsvp_with_options(
        event_coordinate,
        event_author,
        cached_event_id.as_deref(),
        None,
        status,
        None,
        note,
    )
    .await
}

/// Publish a NIP-52 Kind-31925 RSVP with `e`-tag revision pinning, optional
/// relay hint on `a`, optional `fb` override, host-only `p`-tag, and instant
/// optimistic updates to BOTH `MY_RSVP_REGISTRY` and `EVENT_RSVPS_REGISTRY`.
pub async fn publish_rsvp_with_options(
    event_coordinate: &str,
    event_author: &str,
    event_id_ref: Option<&str>,
    relay_hint: Option<&str>,
    status: RsvpStatus,
    free_busy_override: Option<FreeBusy>,
    note: &str,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    Coordinate::parse(event_coordinate)
        .map_err(|_| format!("Invalid event coordinate: {}", event_coordinate))?;
    let d_tag = get_my_rsvp(event_coordinate)
        .map(|existing| existing.d_tag)
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| format!("rsvp-{event_coordinate}"));
    let free_busy = free_busy_override.unwrap_or_else(|| FreeBusy::from_rsvp_status(status));
    let mut a_vals = vec![event_coordinate.to_string()];
    if let Some(hint) = relay_hint.map(str::trim).filter(|s| !s.is_empty()) {
        a_vals.push(hint.to_string());
    }
    let mut builder = EventBuilder::new(Kind::Custom(KIND_CALENDAR_RSVP), note)
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom("a", a_vals))
        .tag(Tag::public_key(
            PublicKey::from_hex(event_author)
                .map_err(|e| format!("Invalid author pubkey: {}", e))?,
        ))
        .tag(Tag::custom("status", vec![status.as_str().to_string()]))
        .tag(Tag::custom("fb", vec![free_busy.as_str().to_string()]));
    if let Some(eid) = event_id_ref.map(str::trim).filter(|s| !s.is_empty()) {
        let mut e_vals = vec![eid.to_string()];
        if let Some(hint) = relay_hint.map(str::trim).filter(|s| !s.is_empty()) {
            e_vals.push(hint.to_string());
        }
        builder = builder.tag(Tag::custom("e", e_vals));
    }
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish RSVP: {}", e))?;
    let event_id = signed.id.to_hex();
    if let Some(my_pubkey) = crate::stores::auth_store::get_pubkey() {
        let rsvp = CalendarRsvp {
            d_tag: d_tag.clone(),
            event_id: event_id.clone(),
            pubkey: my_pubkey.clone(),
            coordinate: format!("{}:{}:{}", KIND_CALENDAR_RSVP, my_pubkey, d_tag),
            created_at: signed.created_at.as_secs(),
            status,
            free_busy,
            event_coordinate: event_coordinate.to_string(),
            relay_hint: relay_hint.map(String::from),
            event_id_ref: event_id_ref.map(String::from),
            event_author: Some(event_author.to_string()),
            note: note.to_string(),
        };
        cache_my_rsvp(rsvp.clone());
        upsert_event_rsvp(rsvp);
    }
    Ok(event_id)
}

/// Soft-cancel an addressable calendar event by republishing it with
/// `["status", "cancelled"]` (keeping attendees informed and disabling RSVPs),
/// optionally posting an Organizer Update NIP-22 announcement notifying
/// accepted/tentative attendees.
pub async fn cancel_calendar_event(
    event: &CalendarEvent,
    reason: &str,
    notify_attendees: bool,
    attendee_pubkeys: &[String],
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let mut builder = EventBuilder::new(Kind::Custom(event.kind), &event.content)
        .tag(Tag::identifier(&event.d_tag))
        .tag(Tag::custom("title", vec![event.title.clone()]))
        .tag(Tag::custom("start", vec![event.start.as_tag_value()]))
        .tag(Tag::custom("status", vec!["cancelled".to_string()]));
    if let Some(end) = &event.end {
        builder = builder.tag(Tag::custom("end", vec![end.as_tag_value()]));
    }
    if let Some(tz) = &event.start_tzid {
        builder = builder.tag(Tag::custom("start_tzid", vec![tz.clone()]));
    }
    if let Some(tz) = &event.end_tzid {
        builder = builder.tag(Tag::custom("end_tzid", vec![tz.clone()]));
    }
    let summary_text = if !reason.trim().is_empty() {
        Some(format!("Cancelled: {}", reason.trim()))
    } else {
        event.summary.clone()
    };
    if let Some(s) = summary_text {
        builder = builder.tag(Tag::custom("summary", vec![s]));
    }
    if let Some(img) = &event.image {
        builder = builder.tag(Tag::custom("image", vec![img.clone()]));
    }
    if let Some(g) = &event.geohash {
        builder = builder.tag(Tag::custom("g", vec![g.clone()]));
    }
    for loc in &event.locations {
        builder = builder.tag(Tag::custom("location", vec![loc.clone()]));
    }
    for t in &event.hashtags {
        builder = builder.tag(Tag::hashtag(t));
    }
    for r in &event.references {
        builder = builder.tag(Tag::custom("r", vec![r.clone()]));
    }
    for p in &event.participants {
        builder = builder.tag(Tag::custom(
            "p",
            vec![
                p.pubkey.clone(),
                p.relay_hint.clone().unwrap_or_default(),
                p.role.clone().unwrap_or_default(),
            ],
        ));
    }
    builder = builder.tag(Tag::custom(
        "alt",
        vec![format!("Cancelled calendar event: {}", event.title)],
    ));
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to cancel event: {}", e))?;
    if let Ok(parsed) = parse_calendar_event(&signed) {
        cache_event(parsed);
    }
    if notify_attendees {
        let notice = if reason.trim().is_empty() {
            format!("Event cancelled: {}", event.title)
        } else {
            format!("Event cancelled ({}): {}", event.title, reason.trim())
        };
        let _ = publish_organizer_update(&event.coordinate, &notice, attendee_pubkeys).await;
    }
    Ok(signed.id.to_hex())
}

/// Publish an availability template (kind 31926 — Bookable Hours) and return
/// its NIP-19 `naddr1...` booking link.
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
    if title.trim().is_empty() {
        return Err("Template title is required".to_string());
    }
    if duration_minutes == 0 {
        return Err("Slot duration must be > 0 minutes".to_string());
    }
    if schedule.is_empty() {
        return Err("Select at least one available day".to_string());
    }
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let d_tag = format!(
        "avail-{}-{}",
        crate::platform::timestamp::now_millis(),
        rand::random::<u32>()
    );
    let mut builder = EventBuilder::new(Kind::Custom(KIND_AVAILABILITY_TEMPLATE), "")
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom("title", vec![title.trim().to_string()]))
        .tag(Tag::custom("duration", vec![format!("PT{}M", duration_minutes)]))
        .tag(Tag::custom(
            "alt",
            vec![format!("Bookable hours: {}", title.trim())],
        ));
    if let Some(interval) = interval_minutes.filter(|&m| m > 0) {
        builder = builder.tag(Tag::custom("interval", vec![format!("PT{}M", interval)]));
    }
    if let Some(before) = buffer_before.filter(|&m| m > 0) {
        builder = builder.tag(Tag::custom("buffer_before", vec![format!("PT{}M", before)]));
    }
    if let Some(after) = buffer_after.filter(|&m| m > 0) {
        builder = builder.tag(Tag::custom("buffer_after", vec![format!("PT{}M", after)]));
    }
    if let Some(tz) = timezone.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("tzid", vec![tz.to_string()]));
    }
    if let Some(notice) = min_notice_days {
        builder = builder.tag(Tag::custom("min_notice", vec![format!("P{}D", notice)]));
    }
    if let Some(advance) = max_advance_days.filter(|&d| d > 0) {
        builder = builder.tag(Tag::custom("max_advance", vec![format!("P{}D", advance)]));
    }
    if let Some(amount) = amount_sats.filter(|&a| a > 0) {
        builder = builder.tag(Tag::custom("amount", vec![amount.to_string()]));
    }
    for (day, start, end) in schedule {
        let Some(wd) = nostrblue_protocol::ics_rrule::parse_rfc5545_weekday(day) else {
            return Err(format!("Invalid day name: {}", day));
        };
        let canonical = nostrblue_protocol::ics_rrule::weekday_to_rfc5545(wd);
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
        builder = builder.tag(Tag::custom(
            "sch",
            vec![canonical.to_string(), start.clone(), end.clone()],
        ));
    }
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish availability template: {}", e))?;
    if let Ok(parsed) = parse_availability_template(&signed) {
        cache_availability_template(parsed);
    }
    Ok(encode_naddr(KIND_AVAILABILITY_TEMPLATE, &pubkey, &d_tag))
}

/// Permanently delete an availability template (Kind `31926`) via NIP-09 `kind:5`.
pub async fn delete_availability_template(
    template: &AvailabilityTemplate,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let ev_id = EventId::from_hex(&template.event_id).map_err(|e| e.to_string())?;
    let builder = EventBuilder::new(Kind::EventDeletion, "Deleted availability template")
        .tag(Tag::event(ev_id))
        .tag(Tag::custom("a", vec![template.coordinate.clone()]))
        .tag(Tag::custom(
            "k",
            vec![KIND_AVAILABILITY_TEMPLATE.to_string()],
        ));
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to delete availability template: {}", e))?;
    remove_availability_template(&template.coordinate);
    Ok(signed.id.to_hex())
}

/// Publish an availability block (kind 31927 — Busy Block).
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
        rand::random::<u32>()
    );
    let mut builder = EventBuilder::new(Kind::Custom(KIND_AVAILABILITY_BLOCK), "")
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom("start", vec![start.to_string()]))
        .tag(Tag::custom("end", vec![end.to_string()]))
        .tag(Tag::custom(
            "alt",
            vec![format!(
                "Busy block: {}",
                title.unwrap_or("Unavailable")
            )],
        ));
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("title", vec![t.to_string()]));
    }
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish availability block: {}", e))?;
    if let Ok(parsed) = parse_availability_block(&signed) {
        cache_availability_block(parsed);
    }
    Ok(signed.id.to_hex())
}

/// Permanently delete an availability block (Kind `31927`) via NIP-09 `kind:5`.
pub async fn delete_availability_block(block: &AvailabilityBlock) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    let ev_id = EventId::from_hex(&block.event_id).map_err(|e| e.to_string())?;
    let builder = EventBuilder::new(Kind::EventDeletion, "Deleted busy block")
        .tag(Tag::event(ev_id))
        .tag(Tag::custom("a", vec![block.coordinate.clone()]))
        .tag(Tag::custom("k", vec![KIND_AVAILABILITY_BLOCK.to_string()]));
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to delete busy block: {}", e))?;
    remove_availability_block(&block.coordinate);
    Ok(signed.id.to_hex())
}

/// Send a booking request to the host of a Kind `31926` availability template
/// over standard encrypted NIP-17 DM (`stores::social::dms::send_dm`).
pub async fn send_booking_request_dm(
    host_pubkey: &str,
    template: &AvailabilityTemplate,
    slot: &AvailableSlot,
    guest_note: &str,
) -> StdResult<String, String> {
    let tz_label = template.timezone.as_deref().unwrap_or("UTC");
    let host_slot_str = calendar_time::timestamp_to_wall_clock(slot.start, Some(tz_label))
        .and_then(|(sd, st)| {
            calendar_time::timestamp_to_wall_clock(slot.end, Some(tz_label))
                .map(|(_, et)| format!("{sd} {st}–{et} ({tz_label})"))
        })
        .unwrap_or_else(|| format!("{}–{}", slot.start, slot.end));
    let mut body = format!(
        "📅 Booking Request: {}\nSlot: {} ({} min)\nRef: nostr:{}",
        if template.title.trim().is_empty() {
            "Meeting"
        } else {
            template.title.trim()
        },
        host_slot_str,
        template.duration_minutes,
        template.naddr
    );
    if let Some(sats) = template.amount_sats.filter(|&a| a > 0) {
        body.push_str(&format!("\nSuggested fee: {sats} sats"));
    }
    if !guest_note.trim().is_empty() {
        body.push_str(&format!("\n\nNote: {}", guest_note.trim()));
    }
    let res = crate::stores::social::dms::send_dm(host_pubkey.to_string(), body).await?;
    Ok(res.event_id)
}

/// Publish or update a Kind-31924 calendar collection.
pub async fn publish_calendar(
    title: &str,
    description: &str,
    event_coordinates: &[String],
) -> StdResult<String, String> {
    publish_calendar_full(title, description, None, event_coordinates, None).await
}

/// Publish or update a Kind-31924 calendar collection with optional banner
/// image and existing `d_tag` (for editing).
pub async fn publish_calendar_full(
    title: &str,
    description: &str,
    image: Option<&str>,
    event_coordinates: &[String],
    existing_d_tag: Option<&str>,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    let d_tag = existing_d_tag.map(String::from).unwrap_or_else(|| {
        format!(
            "calendar-{}-{}",
            crate::platform::timestamp::now_millis(),
            rand::random::<u32>()
        )
    });
    let mut builder = EventBuilder::new(Kind::Custom(KIND_CALENDAR), description)
        .tag(Tag::identifier(&d_tag))
        .tag(Tag::custom("title", vec![title.to_string()]))
        .tag(Tag::custom("alt", vec![format!("Calendar: {title}")]));
    if let Some(img) = image.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.tag(Tag::custom("image", vec![img.to_string()]));
    }
    for coord in event_coordinates {
        Coordinate::parse(coord).map_err(|_| format!("Invalid event coordinate: {}", coord))?;
        builder = builder.tag(Tag::custom("a", vec![coord.clone()]));
    }
    let pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let signed = enqueue_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to publish calendar: {}", e))?;
    if let Ok(parsed) = parse_calendar(&signed) {
        cache_calendar(parsed);
    }
    Ok(encode_naddr(KIND_CALENDAR, &pubkey, &d_tag))
}

/// Safely add or remove an event coordinate from one of the user's Kind-31924
/// calendars using `publish_verified_replaceable` (preserves all other tags).
pub async fn update_calendar_membership(
    calendar_d_tag: &str,
    event_coordinate: &str,
    add: bool,
) -> StdResult<(), String> {
    use nostr::nips::nip01::Coordinate;
    Coordinate::parse(event_coordinate)
        .map_err(|_| format!("Invalid event coordinate: {}", event_coordinate))?;
    let coord_owned = event_coordinate.to_string();
    let mutation = if add {
        let target = coord_owned.clone();
        ListMutation::add_tag_unless(
            Tag::custom("a", vec![coord_owned]),
            move |t| t.kind() == "a" && t.content() == Some(target.as_str()),
        )
    } else {
        ListMutation::remove_where(move |t| {
            t.kind() == "a" && t.content() == Some(coord_owned.as_str())
        })
    };
    let published = publish_verified_replaceable(
        Kind::Custom(KIND_CALENDAR),
        Some(calendar_d_tag.to_string()),
        mutation,
        QueueEventType::Calendar,
    )
    .await
    .map_err(|e| e.to_string())?;
    if let Some(pk) = crate::stores::auth_store::get_pubkey() {
        let cal_coord = format!("{}:{}:{}", KIND_CALENDAR, pk, calendar_d_tag);
        if let Some(mut existing) = get_cached_calendar(&cal_coord) {
            existing.event_refs = published
                .tags
                .iter()
                .filter(|t| t.kind() == "a")
                .filter_map(|t| t.content().map(str::to_string))
                .collect();
            existing.event_id = published.event_id.to_hex();
            existing.created_at = crate::platform::timestamp::now_secs();
            cache_calendar(existing);
        }
    }
    Ok(())
}

/// Permanently delete a calendar event, live activity, or calendar collection
/// by publishing a NIP-09 deletion request (`a` + optional `e` + `k` tag) and
/// removing it from all local registries & `EVENTS_BY_DATE`.
pub async fn delete_calendar_event(coordinate: &str) -> StdResult<String, String> {
    delete_calendar_event_with_reason(coordinate, None, "").await
}

pub async fn delete_calendar_event_with_reason(
    coordinate: &str,
    event_id_hex: Option<&str>,
    reason: &str,
) -> StdResult<String, String> {
    let _client = crate::stores::nostr_client::get_client().ok_or("Client not initialized")?;
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip09::EventDeletionRequest;
    let coord = Coordinate::parse(coordinate)
        .map_err(|e| format!("Invalid coordinate '{}': {}", coordinate, e))?;
    let mut deletion_request = EventDeletionRequest::new().coordinate(coord);
    if let Some(eid_hex) = event_id_hex.filter(|s| !s.is_empty())
        && let Ok(eid) = EventId::from_hex(eid_hex)
    {
        deletion_request = deletion_request.id(eid);
    }
    if !reason.trim().is_empty() {
        deletion_request = deletion_request.reason(reason.trim());
    }
    let builder = deletion_request.into_event_builder();
    let event = crate::stores::publish_queue::enqueue_builder(builder, QueueEventType::Calendar)
        .await
        .map_err(|e| format!("Failed to sign deletion: {}", e))?;
    remove_cached_event(coordinate);
    if dioxus_core::Runtime::try_current().is_some() {
        CALENDAR_COLLECTION_REGISTRY
            .resolve()
            .remove_entry(coordinate);
    }
    Ok(event.id.to_hex())
}

// ============================================================================
// Marmot MLS E2EE Group Calendar Helpers (strictly inside MLS — NEVER public)
// ============================================================================

/// Publish an encrypted NIP-52 calendar event (`31922` or `31923`) inside a
/// Marmot MLS group via `marmot_store::send_app_event`. Never touches public relays.
#[allow(clippy::too_many_arguments)]
pub async fn publish_marmot_calendar_event(
    mls_group_id_hex: &str,
    kind: u16,
    existing_d_tag: Option<&str>,
    title: &str,
    start_value: &str,
    end_value: Option<&str>,
    start_tzid: Option<&str>,
    location: Option<&str>,
    description: &str,
) -> StdResult<String, String> {
    if !matches!(kind, KIND_DATE_CALENDAR_EVENT | KIND_TIME_CALENDAR_EVENT) {
        return Err(format!("Expected kind 31922 or 31923, got {kind}"));
    }
    let d_tag = existing_d_tag.map(String::from).unwrap_or_else(|| {
        format!(
            "mls-ev-{}-{}",
            crate::platform::timestamp::now_millis(),
            rand::random::<u32>()
        )
    });
    let mut tags = vec![
        vec!["d".to_string(), d_tag],
        vec!["title".to_string(), title.trim().to_string()],
        vec!["start".to_string(), start_value.trim().to_string()],
    ];
    if let Some(end) = end_value.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(vec!["end".to_string(), end.to_string()]);
    }
    if let Some(tz) = start_tzid.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(vec!["start_tzid".to_string(), tz.to_string()]);
    }
    if let Some(loc) = location.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(vec!["location".to_string(), loc.to_string()]);
    }
    let msg = crate::stores::social::marmot_store::send_app_event(
        mls_group_id_hex,
        kind,
        description.trim(),
        tags,
    )
    .await?;
    bump_data_version();
    Ok(msg.event_id)
}

/// Publish an encrypted NIP-52 RSVP (`31925`) inside a Marmot MLS group.
pub async fn publish_marmot_rsvp(
    mls_group_id_hex: &str,
    event_coordinate: &str,
    event_id_ref: Option<&str>,
    status: RsvpStatus,
    note: &str,
) -> StdResult<String, String> {
    let mut tags = vec![
        vec!["d".to_string(), format!("rsvp-{event_coordinate}")],
        vec!["a".to_string(), event_coordinate.to_string()],
        vec!["status".to_string(), status.as_str().to_string()],
        vec![
            "fb".to_string(),
            FreeBusy::from_rsvp_status(status).as_str().to_string(),
        ],
    ];
    if let Some(eid) = event_id_ref.filter(|s| !s.is_empty()) {
        tags.push(vec!["e".to_string(), eid.to_string()]);
    }
    let msg = crate::stores::social::marmot_store::send_app_event(
        mls_group_id_hex,
        KIND_CALENDAR_RSVP,
        note.trim(),
        tags,
    )
    .await?;
    bump_data_version();
    Ok(msg.event_id)
}

/// Cancel an encrypted Marmot MLS calendar event by publishing an author-signed
/// inner `kind 5` deletion inside the same MLS group.
pub async fn cancel_marmot_calendar_event(
    mls_group_id_hex: &str,
    event_id: &str,
    event_coordinate: &str,
) -> StdResult<String, String> {
    let tags = vec![
        vec!["e".to_string(), event_id.to_string()],
        vec!["a".to_string(), event_coordinate.to_string()],
    ];
    let msg = crate::stores::social::marmot_store::send_app_event(
        mls_group_id_hex,
        nostrblue_marmot::marmot::KIND_INNER_DELETE,
        "",
        tags,
    )
    .await?;
    bump_data_version();
    Ok(msg.event_id)
}
